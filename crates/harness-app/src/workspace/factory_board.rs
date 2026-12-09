//! The Factory view's model: every factory run grouped by state, the one
//! line and one action of each row, and each stage's mark and outcome. Pure:
//! nothing here touches gpui, the clock or the disk beyond `load_board` and
//! `brief_files` (both run with the board's background read). The one state
//! kept is `chip_order`'s thread-local memo of each workflow's chip order,
//! keyed by the whole workflow, so it never changes a result.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ::factory::{Blueprint, OpenQuestion, Run, RunState, Stage, StageAttempt, StageResult};

use super::factory::{ITEM_MARK_DONE_NOTE, STALL_AFTER, one_line, run_stage};
use super::factory_load::Memo;

/// One run on the board with the task it belongs to.
#[derive(Debug, Clone)]
pub(crate) struct BoardEntry {
    pub run: Run,
    pub task_id: String,
    pub task_name: String,
    pub task_slug: String,
    /// The repo (project) of the task's one member.
    pub repo: String,
    /// The task's newest run (for a split idea, the item it is on): the
    /// only one that offers an action.
    pub newest: bool,
    /// The task is archived: its runs are history. The actions one offers
    /// are **Mark as done** on a failed run from its row's menu
    /// ([`row_mark_done`]) and **Dismiss** on a held run ([`RowAction::Dismiss`]).
    pub archived: bool,
    /// The workflow the run follows, as far as the board could read it.
    pub workflow: EntryWorkflow,
    /// The run's attempts (by index) whose prompt was kept, looked for when
    /// the board is read.
    pub kept_prompts: HashSet<usize>,
    /// While the run awaits approval, the values of its current attempt's
    /// outputs (trimmed) that name a file in its worktree, with that file's
    /// worktree-relative path ([`brief_files`]), looked for when the board
    /// is read: the files its review brief offers to open.
    pub brief_files: HashMap<String, String>,
    /// The run's [`verify_words`] (`risk low`, `proof ✓`), read from its
    /// own workflow when the board is read, for its row, header and task
    /// tile; none for a run with no verify outcome, or no workflow of its
    /// own (one from before runs kept theirs has no verify stage).
    pub verify_words: Vec<&'static str>,
}

/// A board run's own workflow: its saved snapshot, if it has one that reads.
#[derive(Debug, Clone)]
pub(crate) enum EntryWorkflow {
    Own(Arc<Blueprint>),
    /// It has none (it started before runs kept their workflow).
    Missing,
    /// Its saved snapshot could not be read.
    Unreadable,
}

/// The snapshots [`load_board`] has read, by `(task slug, run id)`. A
/// snapshot never changes once written, so each is parsed once.
pub(crate) type SnapshotCache = HashMap<(String, String), Arc<Blueprint>>;

/// Archived tasks' board entries, by task slug, read once. The app never
/// loads or moves on an archived task's runs, but for writing a failed one
/// marked done from its row ([`row_mark_done`]) or clearing a held run's
/// hold ([`RowAction::Dismiss`]), so they do not change
/// otherwise while it stays archived; [`load_board`] drops a task's
/// entries once it is unarchived or gone, and a save of one of its runs
/// (that mark or dismiss included) drops them too.
pub(crate) type ArchivedCache = HashMap<String, Vec<BoardEntry>>;

/// Every run of every single-member task, archived ones included (their
/// runs are kept as history), each with its saved workflow (read once into
/// `snapshots`). An archived task's runs are read once into `archived`, so
/// a reload reads only live tasks' runs. Sorts nothing.
pub(crate) fn load_board(
    tasks_root: &Path,
    tasks: &[worktrees::Task],
    snapshots: &mut SnapshotCache,
    archived: &mut ArchivedCache,
) -> Vec<BoardEntry> {
    load_board_with(tasks_root, tasks, snapshots, archived, ::factory::load_runs)
}

/// [`load_board`], reading a task's runs from its runs folder with
/// `load_runs`.
fn load_board_with(
    tasks_root: &Path,
    tasks: &[worktrees::Task],
    snapshots: &mut SnapshotCache,
    archived: &mut ArchivedCache,
    mut load_runs: impl FnMut(&Path) -> Vec<Run>,
) -> Vec<BoardEntry> {
    // A task unarchived or gone no longer keeps its read.
    archived.retain(|slug, _| tasks.iter().any(|t| t.archived && on_board(t) && t.slug == *slug));
    let mut entries = Vec::new();
    for task in tasks.iter().filter(|t| on_board(t)) {
        if !task.archived {
            entries.extend(task_entries(tasks_root, task, snapshots, &mut load_runs));
            continue;
        }
        let kept = archived
            .entry(task.slug.clone())
            .or_insert_with(|| task_entries(tasks_root, task, snapshots, &mut load_runs));
        // Named as the task is now (a rename reloads the board).
        entries.extend(kept.iter().cloned().map(|e| BoardEntry {
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            ..e
        }));
    }
    entries
}

/// Board task `task`'s runs, read with `load_runs`, each with its saved
/// workflow (read once into `snapshots`).
fn task_entries(
    tasks_root: &Path,
    task: &worktrees::Task,
    snapshots: &mut SnapshotCache,
    load_runs: &mut impl FnMut(&Path) -> Vec<Run>,
) -> Vec<BoardEntry> {
    let runs_dir = ::factory::runs_dir(tasks_root, &task.slug);
    let runs = load_runs(&runs_dir);
    let newest_id = acting_run(&runs.iter().collect::<Vec<_>>());
    let mut entries = Vec::with_capacity(runs.len());
    for run in runs {
        let newest = newest_id.as_deref() == Some(run.id.as_str());
        let key = (task.slug.clone(), run.id.clone());
        let workflow = match snapshots.get(&key) {
            Some(bp) => EntryWorkflow::Own(bp.clone()),
            None => match ::factory::load_blueprint_snapshot(&runs_dir, &run.id) {
                Ok(Some(bp)) => {
                    let bp = Arc::new(bp);
                    snapshots.insert(key, bp.clone());
                    EntryWorkflow::Own(bp)
                }
                Ok(None) => EntryWorkflow::Missing,
                Err(_) => EntryWorkflow::Unreadable,
            },
        };
        let kept_prompts = run
            .attempts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                ::factory::kept_prompt_path(&runs_dir, &run.id, &a.stage, a.attempt).is_file()
            })
            .map(|(i, _)| i)
            .collect();
        let verify_words = match &workflow {
            EntryWorkflow::Own(bp) => verify_words(Some(bp), &run),
            _ => Vec::new(),
        };
        entries.push(BoardEntry {
            verify_words,
            run,
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            task_slug: task.slug.clone(),
            repo: task.members[0].repo.clone(),
            newest,
            archived: task.archived,
            workflow,
            kept_prompts,
            brief_files: HashMap::new(),
        });
    }
    entries
}

/// Whether `task`'s runs are on the board: it has one member. An archived
/// task's stay, as history that offers no action.
pub(crate) fn on_board(task: &worktrees::Task) -> bool {
    task.members.len() == 1
}

/// After a reload of `board`, whether the chosen run, last seen as `last`,
/// stays chosen. A run missing from the board while its task is still on
/// it (its `run.json` briefly unreadable mid-replace, say) keeps its last
/// known entry, put back on the board (`true`), marked archived when its
/// task is now; one whose task is gone is not (`false`: choose another).
pub(crate) fn keep_chosen(
    board: &mut Vec<BoardEntry>,
    last: BoardEntry,
    tasks: &[worktrees::Task],
) -> bool {
    if board.iter().any(|e| e.run.id == last.run.id) {
        return true;
    }
    let Some(task) = tasks.iter().find(|t| t.id == last.task_id && on_board(t)) else {
        return false;
    };
    let archived = task.archived;
    board.push(BoardEntry { archived, ..last });
    // The task's newest run is worked out again with this one back.
    let task_id = board.last().map(|e| e.task_id.clone()).unwrap_or_default();
    let runs: Vec<&Run> = board
        .iter()
        .filter(|e| e.task_id == task_id)
        .map(|e| &e.run)
        .collect();
    let newest = acting_run(&runs);
    for e in board.iter_mut().filter(|e| e.task_id == task_id) {
        e.newest = newest.as_deref() == Some(e.run.id.as_str());
    }
    true
}

/// The id of the run among a task's `runs` that offers the task's actions:
/// the newest by [`age_key`], or for a split idea the item it is on
/// ([`chain_current`]), so Retry and Stop reach the item that needs them.
fn acting_run(runs: &[&Run]) -> Option<String> {
    let newest = runs.iter().copied().max_by(|a, b| age_key(a).cmp(&age_key(b)))?;
    Some(super::factory::chain_current(runs, newest).id.clone())
}

/// Task `task_id`'s runs on `board`, newest first, for its Factory tab's
/// run picker: the run that acts for the task first (its `newest`, the rule
/// of `factory_newest_run_id`: the newest, or the item a split idea is on),
/// then the others from the newest ([`age_key`]).
pub(crate) fn task_runs<'a>(board: &'a [BoardEntry], task_id: &str) -> Vec<&'a BoardEntry> {
    let mut runs: Vec<&BoardEntry> = board.iter().filter(|e| e.task_id == task_id).collect();
    runs.sort_by(|a, b| {
        b.newest
            .cmp(&a.newest)
            .then_with(|| age_key(&b.run).cmp(&age_key(&a.run)))
    });
    runs
}

/// `(created_at, id)`, the stamp compared as a number when it is one.
fn age_key(run: &Run) -> (u64, &str, &str) {
    let n = run.created_at.parse().unwrap_or(0);
    (n, run.created_at.as_str(), run.id.as_str())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    NeedsYou,
    Running,
    /// Waiting out an agent's usage limit: neither running nor waiting on
    /// you.
    Limited,
    Queued,
    Failed,
    Done,
}

/// A group's header in the run list: `Needs you (2)`.
pub(crate) fn group_header(group: Group, rows: usize) -> String {
    let name = match group {
        Group::NeedsYou => "Needs you",
        Group::Running => "Running",
        Group::Limited => "Waiting on limit",
        Group::Queued => "Queued",
        Group::Failed => "Failed",
        Group::Done => "Done",
    };
    format!("{name} ({rows})")
}

pub(crate) fn group_of(run: &Run) -> Group {
    match run.state {
        RunState::AwaitingApproval { .. } | RunState::NeedsYou { .. } => Group::NeedsYou,
        // Held at its handoff: completed, but waiting on you.
        RunState::Completed if run.held.is_some() => Group::NeedsYou,
        // An idea and its held items are shown under the item they wait on
        // ([`grouped`]).
        RunState::Running { .. } | RunState::Split { .. } | RunState::Held { .. } => {
            Group::Running
        }
        RunState::Limited { .. } => Group::Limited,
        RunState::Queued { .. } => Group::Queued,
        RunState::Failed { .. } => Group::Failed,
        RunState::Completed => Group::Done,
    }
}

/// A row of the run list: a run, and for an idea split into items, those
/// items in plan order, shown under it rather than as rows of their own.
#[derive(Debug, Clone)]
pub(crate) struct ListRow<'a> {
    pub entry: &'a BoardEntry,
    /// The idea's items, in plan order; empty for any other run.
    pub items: Vec<&'a BoardEntry>,
    /// The run the row's group follows: an idea's first item that has not
    /// completed (as [`super::factory::chain_current`] picks it), else the
    /// run itself.
    pub current: &'a BoardEntry,
}

/// The items of idea `idea` among `entries`, in plan order: none unless it
/// was split ([`super::factory::idea_was_split`]) or is built. Items of a
/// split whose save never finished are left over, not the idea's.
pub(crate) fn idea_items<'a>(entries: &'a [BoardEntry], idea: &BoardEntry) -> Vec<&'a BoardEntry> {
    let split = super::factory::idea_was_split(&idea.run) || idea.run.state == RunState::Completed;
    if idea.run.parent.is_some() || !split {
        return Vec::new();
    }
    let mut items: Vec<&BoardEntry> = entries
        .iter()
        .filter(|e| e.task_slug == idea.task_slug && e.run.parent.as_deref() == Some(idea.run.id.as_str()))
        .collect();
    items.sort_by_key(|e| e.run.item);
    items
}

/// The run list's rows, unsorted: every run but an item whose idea is on
/// the board (it is under its idea's row, or left over and not listed).
/// An idea's row follows the run [`super::factory::chain_current`] picks.
fn list_rows(entries: &[BoardEntry]) -> Vec<ListRow<'_>> {
    entries
        .iter()
        .filter(|e| {
            !e.run.parent.as_deref().is_some_and(|idea| {
                entries
                    .iter()
                    .any(|i| i.task_slug == e.task_slug && i.run.id == idea)
            })
        })
        .map(|e| {
            let items = idea_items(entries, e);
            let current = if items.is_empty() {
                e
            } else {
                let runs: Vec<&Run> = entries
                    .iter()
                    .filter(|i| i.task_slug == e.task_slug)
                    .map(|i| &i.run)
                    .collect();
                let current = super::factory::chain_current(&runs, &e.run);
                items
                    .iter()
                    .copied()
                    .find(|i| std::ptr::eq(&i.run, current))
                    .unwrap_or(e)
            };
            ListRow { entry: e, items, current }
        })
        .collect()
}

/// The group a list row is in: that of the run it follows
/// ([`ListRow::current`]), but Needs you while an item of its idea is held
/// at its handoff (the chain goes on past a held item, so the row follows
/// a later one, or the built idea).
pub(crate) fn row_group(row: &ListRow) -> Group {
    if row.items.iter().any(|i| group_of(&i.run) == Group::NeedsYou && i.run.held.is_some()) {
        return Group::NeedsYou;
    }
    group_of(&row.current.run)
}

/// The non-empty groups in display order, each row in its [`row_group`]:
/// newest first within each, but the queued in line ([`queue_places`]).
pub(crate) fn grouped(entries: &[BoardEntry]) -> Vec<(Group, Vec<ListRow<'_>>)> {
    let places = queue_places(entries);
    let rows = list_rows(entries);
    [
        Group::NeedsYou,
        Group::Running,
        Group::Limited,
        Group::Queued,
        Group::Failed,
        Group::Done,
    ]
    .into_iter()
    .filter_map(|group| {
            let mut rows: Vec<ListRow> = rows
                .iter()
                .filter(|r| row_group(r) == group)
                .cloned()
                .collect();
            rows.sort_by(|a, b| age_key(&b.entry.run).cmp(&age_key(&a.entry.run)));
            if group == Group::Queued {
                // Stable: runs with no place (an archived task's) keep newest
                // first, after the rest.
                rows.sort_by_key(|r| places.get(&r.current.run.id).copied().unwrap_or(usize::MAX));
            }
            (!rows.is_empty()).then_some((group, rows))
        })
        .collect()
}

/// The newest run among `entries` that waits on you (an item too, not the
/// idea it is listed under), leaving out an archived task's, which is
/// history, not work.
pub(crate) fn newest_waiting(entries: &[BoardEntry]) -> Option<&BoardEntry> {
    entries
        .iter()
        .filter(|e| group_of(&e.run) == Group::NeedsYou && !e.archived)
        .max_by(|a, b| age_key(&a.run).cmp(&age_key(&b.run)))
}

/// Each queued run's place in line (from 1), by id, in the order the queue
/// starts them ([`super::factory_queue::queue_order`]). An archived task's
/// runs never start, so they have none.
pub(crate) fn queue_places(entries: &[BoardEntry]) -> HashMap<String, usize> {
    let runs: Vec<&Run> = entries.iter().filter(|e| !e.archived).map(|e| &e.run).collect();
    super::factory_queue::queue_order(&runs).into_iter().zip(1..).collect()
}

/// `1st in line`, `2nd in line`, `11th in line`.
pub(crate) fn place_text(place: usize) -> String {
    let suffix = match (place % 100, place % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{place}{suffix} in line")
}

/// A queued run's words: `queued, 2nd in line`, or `queued` without a
/// place.
pub(crate) fn queued_text(place: Option<usize>) -> String {
    match place {
        Some(place) => format!("queued, {}", place_text(place)),
        None => "queued".to_string(),
    }
}

/// An item's row under its idea: `<k> · <title> · <state>`, the title the
/// first line of its request, its state such as `PR #12 ready`, `running
/// implement`, `waits for 2` or `queued, 1st in line` (at `place`).
pub(crate) fn item_line(
    bp: Option<&Blueprint>,
    run: &Run,
    place: Option<usize>,
    words: &[&'static str],
) -> String {
    let title = run
        .request
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let state = match &run.state {
        RunState::Running { stage } => format!("running {stage}"),
        RunState::Queued { .. } => queued_text(place),
        RunState::NeedsYou { stage, .. } => format!("needs you at {stage}"),
        RunState::Failed { .. } if run.is_stopped() => "stopped".to_string(),
        RunState::Failed { stage, .. } => format!("{stage} failed"),
        RunState::Completed if pr_url(bp, run).is_none() => "done".to_string(),
        _ => with_verify_words(run, row_line(bp, run, 0), words),
    };
    format!("{} · {title} · {state}", run.item.unwrap_or_default())
}

/// An idea row's one line: [`idea_state_text`]'s (`split into 3 PRs, one
/// at a time`, `built in 3 PRs`), else [`row_line`]'s. Any other row's is
/// [`row_line`]'s.
pub(crate) fn idea_line(bp: Option<&Blueprint>, row: &ListRow, now_secs: u64) -> String {
    idea_state_text(&row.entry.run, row.items.len())
        .unwrap_or_else(|| row_line(bp, &row.entry.run, now_secs))
}

/// An idea's state in words, the same on its list row and in its header:
/// `split into 3 PRs, one at a time` while it builds, `built in 3 PRs`
/// once every item is (`items`: how many it has, [`idea_items`]). `None`
/// for any other run or state: a stopped idea keeps its Failed wording.
pub(crate) fn idea_state_text(run: &Run, items: usize) -> Option<String> {
    match &run.state {
        RunState::Split { items } => Some(split_text(*items)),
        RunState::Completed if items > 0 => Some(format!("built in {items} PRs")),
        _ => None,
    }
}

/// A split idea's words while it builds: `split into 3 PRs, one at a time`.
fn split_text(items: u32) -> String {
    format!("split into {items} PRs, one at a time")
}

/// Whether `run` is an idea waiting for approval of its plan (a split
/// stage of `bp`): it is reviewed on its card, where it is split or built
/// as one pull request, never approved from a row or the task bar.
pub(crate) fn awaits_plan_review(bp: Option<&Blueprint>, run: &Run) -> bool {
    bp.is_some_and(|bp| run.awaits_split_approval(bp))
}

/// The choice an idea waiting on its plan offers, in words after the stage:
/// `4 PRs or one`, or `one PR` for a plan of one item. `None` for any other
/// run, or a plan whose items do not read.
pub(crate) fn plan_choice_text(bp: Option<&Blueprint>, run: &Run) -> Option<String> {
    let items = run.awaiting_plan_items(bp?)?;
    Some(match items.len() {
        1 => "one PR".to_string(),
        n => format!("{n} PRs or one"),
    })
}

/// The `Why several: <reason>` line of an idea whose plan gave a
/// `split_reason` ([`Run::split_reason`]); `None` for any other run.
pub(crate) fn why_several(bp: Option<&Blueprint>, run: &Run) -> Option<String> {
    if run.parent.is_some() {
        return None;
    }
    run.split_reason(bp?).map(|reason| format!("Why several: {reason}"))
}

/// An idea's header duration (`items`: its items, [`idea_items`]): once
/// built, `took 1h 5m` from its creation to its last item's finish; else
/// [`run_duration`]'s, which runs to now while it builds (a split idea
/// is active). Any other run's is [`run_duration`]'s.
pub(crate) fn idea_duration(run: &Run, items: &[&Run], now_secs: u64) -> Option<String> {
    if run.state != RunState::Completed || items.is_empty() {
        return run_duration(run, now_secs);
    }
    let start = run.created_at.trim().parse::<u64>().ok()?;
    let end = items
        .iter()
        .flat_map(|item| &item.attempts)
        .filter_map(|a| a.finished_at.as_deref()?.trim().parse::<u64>().ok())
        .max()?;
    Some(format!("took {}", elapsed_text(end.saturating_sub(start))))
}

/// The draft PR's URL, which the handoff attempt records as `pr_url`. Only
/// a stage of the app's own (a foreman stage of `bp`) is believed, and only
/// for a web URL: an agent's outputs are its own text, and the URL is
/// handed to the system's opener. `None` without a workflow to tell the
/// app's stages by.
pub(crate) fn pr_url(bp: Option<&Blueprint>, run: &Run) -> Option<String> {
    let bp = bp?;
    run.attempts
        .iter()
        .rev()
        .filter(|a| bp.stage(&a.stage).is_some_and(|s| bp.is_foreman(s)))
        .find_map(|a| match &a.result {
            Some(StageResult::Done { outputs, .. }) => {
                let url = ::factory::value_text(outputs.get("pr_url")?);
                let url = url.trim();
                is_web_url(url).then(|| url.to_string())
            }
            _ => None,
        })
}

/// What the latest foreman (app) stage attempt that recorded a `pr` output
/// says of the PR: `ready` (marked ready), `merged` (merged by hand while
/// CI was watched) or `draft`. Runs from before the output existed read as
/// draft.
fn pr_state_word(bp: Option<&Blueprint>, run: &Run) -> &'static str {
    let Some(bp) = bp else { return "draft" };
    run.attempts
        .iter()
        .rev()
        .filter(|a| bp.stage(&a.stage).is_some_and(|s| bp.is_foreman(s)))
        .find_map(|a| match &a.result {
            Some(StageResult::Done { outputs, .. }) => outputs.get("pr").map(|v| {
                match ::factory::value_text(v).trim() {
                    "ready" => "ready",
                    "merged" => "merged",
                    _ => "draft",
                }
            }),
            _ => None,
        })
        .unwrap_or("draft")
}

/// Whether `url` is an `https://` or `http://` URL (the scheme in any
/// case, as [`link_opens`] takes it) with something after the scheme.
fn is_web_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, rest)| {
        !rest.is_empty()
            && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
    })
}

/// `n` for a URL ending in `/pull/<n>`.
pub(crate) fn pr_number(url: &str) -> Option<u64> {
    url.trim_end_matches('/')
        .rsplit_once("/pull/")?
        .1
        .parse()
        .ok()
}

/// `45s`, `4m`, `1h 5m`, `2d 3h`.
pub(crate) fn elapsed_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600),
    }
}

/// How long `run` has gone, for its header: `running for 7h 9m` from its
/// start to `now_secs` while it is active (`queued for 5m` from when it
/// was queued, while queued), `took 2h 3m` to its last attempt's finish
/// once it completed or failed. `None` when the stamps it needs do not
/// read.
pub(crate) fn run_duration(run: &Run, now_secs: u64) -> Option<String> {
    if let RunState::Queued { since } = &run.state {
        let since = since.trim().parse::<u64>().ok()?;
        return Some(format!(
            "queued for {}",
            elapsed_text(now_secs.saturating_sub(since))
        ));
    }
    let start = run.created_at.trim().parse::<u64>().ok()?;
    if run.is_active() {
        return Some(format!(
            "running for {}",
            elapsed_text(now_secs.saturating_sub(start))
        ));
    }
    let end = run
        .attempts
        .iter()
        .rev()
        .find_map(|a| a.finished_at.as_deref()?.trim().parse::<u64>().ok())?;
    Some(format!("took {}", elapsed_text(end.saturating_sub(start))))
}

/// The run header's time chip: its start (`started`, a [`display_stamp`])
/// and its [`idea_duration`] without the words a chip has no room for:
/// `Dec 6, 4:52pm · 12h 15m` once it is over, `Dec 6, 4:52pm · running 7h
/// 9m` while it runs, `… · queued 6h 9m` while it waits for a slot. Just the
/// start when there is no duration.
pub(crate) fn time_chip(started: &str, duration: Option<&str>) -> String {
    let Some(duration) = duration else {
        return started.to_string();
    };
    let short = if let Some(took) = duration.strip_prefix("took ") {
        took.to_string()
    } else if let Some(running) = duration.strip_prefix("running for ") {
        format!("running {running}")
    } else if let Some(queued) = duration.strip_prefix("queued for ") {
        format!("queued {queued}")
    } else {
        duration.to_string()
    };
    format!("{started} · {short}")
}

/// Report file produced by a `write_report` foreman stage on a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunReport {
    pub(crate) path: String,
    pub(crate) file_name: String,
    pub(crate) content: Option<String>,
}

/// The latest report saved by a `write_report` stage of `run`, if any.
pub(crate) fn saved_report(bp: Option<&Blueprint>, run: &Run) -> Option<RunReport> {
    let is_write_report = |stage: &str| {
        bp.and_then(|bp| bp.stage(stage))
            .is_some_and(|s| s.does == Some(::factory::ForemanJob::WriteReport))
    };
    run.attempts.iter().rev().find_map(|a| {
        let Some(::factory::StageResult::Done { outputs, .. }) = &a.result else {
            return None;
        };
        if bp.is_some() && !is_write_report(&a.stage) {
            return None;
        }
        let path = outputs
            .get("report_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let file_name = outputs
            .get("file_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::path::Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| path.clone());
        let content = outputs
            .get("report")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Some(RunReport {
            path,
            file_name,
            content,
        })
    })
}

/// A workflow's name for people. Runs saved before the built-in workflow
/// was named carry `default`, which is that workflow.
pub(crate) fn workflow_display_name(name: &str) -> &str {
    if name == "default" { "Request to PR" } else { name }
}

/// The row's one line of text; `bp` is the run's workflow (see
/// [`pr_url`]).
pub(crate) fn row_line(bp: Option<&Blueprint>, run: &Run, now_secs: u64) -> String {
    match &run.state {
        RunState::AwaitingApproval { stage } => match plan_choice_text(bp, run) {
            Some(choice) => format!("{stage} ready: {choice}"),
            None => format!("{stage} ready for approval"),
        },
        RunState::NeedsYou { question, .. } => one_line(question),
        RunState::Running { stage } => {
            let started = run
                .current()
                .and_then(|a| a.started_at.parse::<u64>().ok());
            match started {
                Some(s) => format!("{stage} · {}", elapsed_text(now_secs.saturating_sub(s))),
                None => stage.clone(),
            }
        }
        RunState::Failed { stage, reason } => format!("{stage} failed: {}", one_line(reason)),
        RunState::Split { items } => split_text(*items),
        RunState::Queued { .. } => "queued".to_string(),
        RunState::Limited { until, .. } => until_text(until, now_secs, local_offset_secs()),
        RunState::Held { on } => format!("waits for {on}"),
        RunState::Completed if run.held.is_some() => run.held.clone().unwrap_or_default(),
        // Marked done by hand with no PR: not an answer.
        RunState::Completed if run.marked_done_at.is_some() && pr_url(bp, run).is_none() => {
            "marked done by you".to_string()
        }
        RunState::Completed => match pr_url(bp, run) {
            Some(url) => {
                let state = pr_state_word(bp, run);
                match pr_number(&url) {
                    Some(n) => format!("PR #{n} {state}"),
                    None => format!("PR {state}"),
                }
            }
            None => match saved_report(bp, run) {
                Some(report) => format!("report saved · {}", report.file_name),
                None => "answered, no change".to_string(),
            },
        },
    }
}

/// A completed run's row line (its PR state, or why it is held) followed
/// by its verify `words` ([`verify_words`], kept on its board entry), each
/// after a ` · `: `PR #212 draft · risk low · proof ✓`. Any other run's
/// line, and one with no verify outcome, is unchanged. The conductor's
/// waiting line leaves them out.
pub(crate) fn with_verify_words(run: &Run, line: String, words: &[&'static str]) -> String {
    let mut line = line;
    if run.state == RunState::Completed {
        for word in words {
            line.push_str(" · ");
            line.push_str(word);
        }
    }
    line
}

/// The run's [`risk_word`] and [`proof_word`], those it has, in that order:
/// what its row and its header show of its verify.
pub(crate) fn verify_words(bp: Option<&Blueprint>, run: &Run) -> Vec<&'static str> {
    [risk_word(run, bp), proof_word(run, bp)].into_iter().flatten().collect()
}

/// The merge-risk word of `run`'s latest verify (`risk low`, `risk medium`,
/// `risk high`); `None` without a workflow, a verify outcome, or a rating
/// it could read.
pub(crate) fn risk_word(run: &Run, bp: Option<&Blueprint>) -> Option<&'static str> {
    let outcome = super::factory::run_verify_outcome(run, bp?)?;
    Some(match outcome.risk? {
        ::factory::Risk::Low => "risk low",
        ::factory::Risk::Medium => "risk medium",
        ::factory::Risk::High => RISK_HIGH,
    })
}

/// [`risk_word`] for a high rating, which is shown in the warning colour.
pub(crate) const RISK_HIGH: &str = "risk high";

/// [`proof_word`] for proof that reached the PR, which the run header
/// shows in green.
pub(crate) const PROOF_DONE: &str = "proof ✓";

/// What `run`'s latest verify proved of its change: `no UI change`; for a
/// UI change, `proof ✓` when the app worked and proof reached the PR
/// ([`proof_reached_pr`]), else `no proof`. `None` without a workflow or a
/// verify outcome.
pub(crate) fn proof_word(run: &Run, bp: Option<&Blueprint>) -> Option<&'static str> {
    let bp = bp?;
    let outcome = super::factory::run_verify_outcome(run, bp)?;
    Some(if !outcome.ui_change {
        "no UI change"
    } else if outcome.works == ::factory::Works::Works && proof_reached_pr(bp, run) {
        PROOF_DONE
    } else {
        "no proof"
    })
}

/// Whether proof reached `run`'s PR: the latest Done app (foreman) attempt
/// that recorded an `attached` count (an `open_pr` stage, or Request to
/// PR's handoff that opened the PR) counts at least one, as a number or as
/// text holding one.
fn proof_reached_pr(bp: &Blueprint, run: &Run) -> bool {
    run.attempts
        .iter()
        .rev()
        .filter(|a| bp.stage(&a.stage).is_some_and(|s| bp.is_foreman(s)))
        .find_map(|a| match &a.result {
            Some(StageResult::Done { outputs, .. }) => outputs.get("attached").map(|v| {
                v.as_u64()
                    .or_else(|| ::factory::value_text(v).trim().parse().ok())
                    .unwrap_or(0)
            }),
            _ => None,
        })
        .is_some_and(|n| n > 0)
}

/// Where `line` (a row's, from [`row_line`]) has its [`RISK_HIGH`] word, to
/// draw it in the warning colour: the last ` · risk high`, past its
/// separator, so a held reason that names the risk is not taken for it.
pub(crate) fn risk_high_range(line: &str) -> Option<std::ops::Range<usize>> {
    let sep = " · ";
    let at = line.rfind(&format!("{sep}{RISK_HIGH}"))? + sep.len();
    let end = at + RISK_HIGH.len();
    // The word ends there: at the line's end or before the next ` · `.
    (line[end..].is_empty() || line[end..].starts_with(sep)).then_some(at..end)
}

/// What a task's tile shows beside its PR badge (PR number `pr`) of the
/// factory's verify: [`RISK_HIGH`] when the newest of the task's `runs`
/// (each with its workflow and its [`verify_words`]) that recorded that PR
/// was rated high, else nothing, so the tile stays quiet for a low or
/// medium risk.
pub(crate) fn tile_risk<'a>(
    runs: impl IntoIterator<Item = (&'a Run, Option<&'a Blueprint>, &'a [&'static str])>,
    pr: u64,
) -> Option<&'static str> {
    let (_, _, words) = runs
        .into_iter()
        .filter(|(run, bp, _)| pr_url(*bp, run).and_then(|u| pr_number(&u)) == Some(pr))
        .max_by(|(a, _, _), (b, _, _)| age_key(a).cmp(&age_key(b)))?;
    words.contains(&RISK_HIGH).then_some(RISK_HIGH)
}

/// Restack's tooltip while it cannot run.
pub(crate) const RESTACK_BUSY_TIP: &str = "A run of this task is running; Restack once it stops";

/// Restack's tooltip while something of the factory may still touch the
/// task's worktree though no run of it is running: a branch being prepared
/// or caught up with its base, or a stalled agent whose tab is still open.
pub(crate) const RESTACK_WORKTREE_TIP: &str =
    "The factory is still at work in this task's worktree; Restack once it is done";

/// Restack's tooltip while a run of the task is stopped because its
/// worktree's git config changed: that run's Retry comes first.
pub(crate) const RESTACK_CONFIG_TIP: &str =
    "A run of this task stopped because its worktree's git config changed. Check it, then Retry that run";

/// Why Restack cannot run on task `task_slug`'s worktree now: a run of the
/// task is in `Running` (an item's agent or the app working there), one is
/// stopped because the worktree's git config changed (its Retry comes
/// first), or
/// `worktree_busy` (an app job on the worktree has not returned, or a
/// stalled agent may start again at any moment). `None` when it may.
pub(crate) fn restack_blocked(
    entries: &[BoardEntry],
    task_slug: &str,
    worktree_busy: bool,
) -> Option<&'static str> {
    let task = || entries.iter().filter(|e| e.task_slug == task_slug);
    if task().any(|e| matches!(e.run.state, RunState::Running { .. })) {
        return Some(RESTACK_BUSY_TIP);
    }
    if task().any(|e| e.run.stopped_for_git_config()) {
        return Some(RESTACK_CONFIG_TIP);
    }
    worktree_busy.then_some(RESTACK_WORKTREE_TIP)
}

/// An item Restack is asked to restack: its place in the plan (from 1),
/// the PR its run opened, and the commit its branch was cut from or last
/// rebased onto (its run's `cut_from`, R29).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestackItem {
    pub k: u32,
    pub pr_url: Option<String>,
    pub cut_from: Option<String>,
}

/// An item of an idea as Restack sees it, read after its fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemBranch {
    /// Its place in the plan (from 1).
    pub k: u32,
    /// `<task branch>-<k>`.
    pub branch: String,
    /// The branch is in the worktree's repository: the item has started.
    pub exists: bool,
    /// Its PR merged.
    pub merged: bool,
    /// The PR its run opened.
    pub pr_url: Option<String>,
    /// Its branch's commit here before Restack moved anything, even the
    /// fast-forward of a branch only behind its remote (R23, R25): the
    /// commit the item above was built on.
    pub tip: Option<String>,
    /// Once its PR merged, the PR's head commit as it merged.
    pub merged_head: Option<String>,
    /// Its run's `cut_from` ([`RestackItem`]).
    pub cut_from: Option<String>,
}

/// What a Restack step rebases an item onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestackOnto {
    /// The branch of the item just below.
    Branch(String),
    /// The repository's default branch (as fetched): for item 1, and for
    /// an item whose PR below merged.
    Default,
}

/// One item Restack rebases, in order: `branch` (item `k`) onto `onto`,
/// replaying only its own commits, those past `cut_from` (R29); and when
/// the PR below it merged, its PR (`retarget`, the URL) pointed at `onto`
/// too. `merged_below`: the nearest merged PR anywhere below it, as its
/// head, then (should that not be here) that item's tip before Restack:
/// past it its remote-only commits are looked for (R17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestackStep {
    pub k: u32,
    pub branch: String,
    pub onto: RestackOnto,
    pub merged_below: Vec<String>,
    pub cut_from: Option<String>,
    pub retarget: Option<String>,
    /// The branch of the item just below (merged or not; none for item
    /// 1): its reflog may say where this item left it (R31).
    pub below: Option<String>,
    /// When the item just below merged, the head its PR merged at.
    pub merged_head: Option<String>,
}

/// Which items Restack rebases, onto what, in plan order: every item that
/// has a branch and has not merged, each onto the item just below it, or
/// the default branch for item 1 and once the PR below merged. An item
/// whose PR merged is left alone; the item just above it has its PR
/// pointed at the default branch too. The first item with no branch ends
/// the plan, as nothing above it has one.
pub(crate) fn restack_plan(items: &[ItemBranch]) -> Vec<RestackStep> {
    let mut items: Vec<&ItemBranch> = items.iter().collect();
    items.sort_by_key(|i| i.k);
    let mut steps = Vec::new();
    let mut onto = RestackOnto::Default;
    let mut merged_below = Vec::new();
    let mut below_merged = false;
    let mut below: Option<&ItemBranch> = None;
    for item in items {
        if item.merged {
            onto = RestackOnto::Default;
            merged_below = [item.merged_head.clone(), item.tip.clone()].into_iter().flatten().collect();
            below_merged = true;
            below = Some(item);
            continue;
        }
        if !item.exists {
            break;
        }
        steps.push(RestackStep {
            k: item.k,
            branch: item.branch.clone(),
            onto: onto.clone(),
            merged_below: merged_below.clone(),
            cut_from: item.cut_from.clone(),
            retarget: item.pr_url.clone().filter(|_| below_merged),
            below: below.map(|b| b.branch.clone()),
            merged_head: below.filter(|_| below_merged).and_then(|b| b.merged_head.clone()),
        });
        onto = RestackOnto::Branch(item.branch.clone());
        below_merged = false;
        below = Some(item);
    }
    steps
}

/// One declared output of the stage awaiting approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewItem {
    pub name: String,
    /// The blueprint's description of the output.
    pub description: String,
    /// What the stage returned; `None` when it gave nothing for this output.
    pub value: Option<String>,
    /// The value as markdown ([`value_markdown`]), while there is one.
    pub markdown: Option<String>,
    /// The value as a path relative to the worktree, when it names an
    /// existing regular file inside it.
    pub path: Option<String>,
    /// A plan's `coverage`, read ([`coverage_rows`]): shown as a table
    /// instead of its value.
    pub coverage: Option<Vec<CoverageRow>>,
}

/// One requirement of a plan's coverage table: the items that deliver it
/// (`1, 2`, or `none`), and whether any of them is an item of the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoverageRow {
    pub requirement: String,
    pub items: String,
    pub covered: bool,
}

/// A plan's `coverage` output as table rows, for a plan of `items` items:
/// a requirement is covered when an item of the plan delivers it, so one
/// listed with `[]`, or only with numbers past the plan, is not. `None`
/// when it does not read ([`::factory::parse_coverage`]).
pub(crate) fn coverage_rows(value: &serde_json::Value, items: usize) -> Option<Vec<CoverageRow>> {
    let rows = ::factory::parse_coverage(value)?
        .into_iter()
        .map(|(requirement, ks)| CoverageRow {
            covered: ks.iter().any(|&k| k as usize <= items),
            items: if ks.is_empty() {
                "none".to_string()
            } else {
                ks.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
            },
            requirement,
        })
        .collect();
    Some(rows)
}

/// A plan's items as a numbered list: each title, its goal and when it is
/// done, and its files when it names some.
fn plan_items_markdown(items: &[::factory::PlanItem]) -> String {
    items
        .iter()
        .zip(1..)
        .map(|(item, k)| {
            let mut text = format!(
                "{k}. **{}**\n   {}\n   Done when: {}",
                markdown_escape(&item.title),
                markdown_escape(&item.goal),
                markdown_escape(&item.done_when)
            );
            if !item.files.is_empty() {
                let files: Vec<String> =
                    item.files.iter().map(|f| format!("`{}`", f.replace('`', "'"))).collect();
                text.push_str(&format!("\n   Files: {}", files.join(", ")));
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What to look at before approving the stage a run is parked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewBrief {
    pub heading: String,
    pub actions: String,
    pub items: Vec<ReviewItem>,
    /// The stage's open questions, from its `open_questions` output when it
    /// parses (that output is then left out of `items`).
    pub questions: Option<Vec<OpenQuestion>>,
    /// When the blueprint moves the run on to the next stage.
    pub moves_on_when: Option<String>,
    /// For an idea's plan whose items read: split it or build it as one.
    pub plan: Option<PlanChoice>,
}

/// What an idea's plan card offers ([`ReviewBrief::plan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlanChoice {
    /// Several items: **Split into N PRs** or **Build as one PR**, under a
    /// summary box.
    Split(SplitSummary),
    /// One item: only **Build as one PR**; it is never split.
    One,
}

/// The summary box above a plan of several items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitSummary {
    /// How many pull requests the plan splits into.
    pub items: usize,
    /// `Builds as 4 pull requests, one after another`.
    pub title: String,
    /// `Why several: <reason>`, from the plan's `split_reason` when given.
    pub reason: Option<String>,
    /// What happens after a split, and the way to keep one pull request.
    pub note: String,
}

/// The output a plan hands its reason for several pull requests in.
const SPLIT_REASON: &str = "split_reason";

/// The output a stage hands its open questions in.
const OPEN_QUESTIONS: &str = "open_questions";

/// The open questions in `outputs`: its `open_questions` value, when
/// `stage` declares that output and the value parses. The one rule for
/// both the review brief and the Review action.
fn declared_open_questions(
    stage: &Stage,
    outputs: Option<&BTreeMap<String, serde_json::Value>>,
) -> Option<Vec<OpenQuestion>> {
    if !stage.outputs.iter().any(|f| f.name == OPEN_QUESTIONS) {
        return None;
    }
    outputs?
        .get(OPEN_QUESTIONS)
        .and_then(::factory::parse_open_questions)
}

/// Whether every `chosen` answer is given and is that question's
/// recommendation, so approving takes them all as they are.
pub(crate) fn answers_match(questions: &[OpenQuestion], chosen: &[Option<String>]) -> bool {
    questions.len() == chosen.len()
        && questions.iter().zip(chosen).all(|(q, c)| {
            matches!((c, &q.recommended), (Some(c), Some(r)) if c == r)
        })
}

/// The review brief of `run` while it awaits approval, else `None`. An
/// output whose value is in `files` (its run's [`brief_files`]) carries
/// that file's path.
pub(crate) fn review_brief(
    bp: &Blueprint,
    run: &Run,
    files: &HashMap<String, String>,
) -> Option<ReviewBrief> {
    let RunState::AwaitingApproval { stage: name } = &run.state else {
        return None;
    };
    let stage = bp.stage(name)?;
    let (next, outputs) = match run.current().and_then(|a| a.result.as_ref()) {
        Some(StageResult::Done { next, outputs }) => (next.clone(), Some(outputs)),
        _ => (None, None),
    };
    let approve = match &next {
        Some(next) => format!("Approve starts {next}"),
        None => "Approve finishes the run".to_string(),
    };
    let questions = declared_open_questions(stage, outputs);
    // A split stage's plan: its items as a numbered list, its coverage as
    // a table (each only when it reads).
    let plan = stage
        .split
        .is_some()
        .then(|| outputs?.get("items").and_then(::factory::parse_items))
        .flatten();
    // An idea's plan is split or built as one; its reason is in the box.
    let choice = run.awaiting_plan_items(bp).map(|items| match items.len() {
        1 => PlanChoice::One,
        n => PlanChoice::Split(SplitSummary {
            items: n,
            title: format!("Builds as {n} pull requests, one after another"),
            reason: why_several(Some(bp), run),
            note: "Each PR starts once the one before it is open. Prefer one PR? \
                   Build as one PR builds the whole plan in a single pull request."
                .to_string(),
        }),
    });
    let reason_in_box = matches!(choice, Some(PlanChoice::Split(_)));
    let items = stage
        .outputs
        .iter()
        .filter(|field| !(field.name == OPEN_QUESTIONS && questions.is_some()))
        .filter(|field| !(field.name == SPLIT_REASON && reason_in_box))
        .map(|field| {
            let raw = outputs.and_then(|o| o.get(&field.name)).filter(|v| !v.is_null());
            let value = raw
                .map(::factory::value_text)
                .filter(|v| !v.trim().is_empty());
            let markdown = match (&plan, field.name.as_str()) {
                (Some(items), "items") => Some(plan_items_markdown(items)),
                _ => raw.filter(|_| value.is_some()).map(value_markdown),
            };
            let path = value.as_deref().and_then(|v| files.get(v.trim()).cloned());
            let coverage = match (&plan, field.name.as_str(), raw) {
                (Some(items), "coverage", Some(v)) => coverage_rows(v, items.len()),
                _ => None,
            };
            ReviewItem {
                name: field.name.clone(),
                description: field.description.clone(),
                value,
                markdown,
                path,
                coverage,
            }
        })
        .collect();
    let moves_on_when = next.and_then(|next| {
        stage
            .to
            .iter()
            .find(|r| r.stage == next)
            .and_then(|r| r.when.clone())
    });
    let actions = match &choice {
        Some(PlanChoice::Split(summary)) => format!(
            "Review the plan below. Split into {n} PRs builds the items one after another; \
             Build as one PR builds the whole plan in one pull request; \
             Send feedback runs {name} again with your note.",
            n = summary.items
        ),
        Some(PlanChoice::One) => format!(
            "Review the plan below. Build as one PR builds the plan in one pull request; \
             Send feedback runs {name} again with your note."
        ),
        None => format!(
            "Review what it produced below. {approve}; Send feedback runs {name} again with your note."
        ),
    };
    Some(ReviewBrief {
        heading: format!("{name} is waiting for your approval"),
        actions,
        items,
        questions,
        moves_on_when,
        plan: choice,
    })
}

/// While `run` awaits approval, each value of its current attempt's outputs
/// (trimmed) that names a file in `worktree` ([`file_in_worktree`]), with
/// that file's worktree-relative path; else none. Reads the disk: done with
/// the board's read, never in render.
pub(crate) fn brief_files(run: &Run, worktree: &Path) -> HashMap<String, String> {
    if !matches!(run.state, RunState::AwaitingApproval { .. }) {
        return HashMap::new();
    }
    let Some(StageResult::Done { outputs, .. }) = run.current().and_then(|a| a.result.as_ref())
    else {
        return HashMap::new();
    };
    outputs
        .values()
        .filter(|v| !v.is_null())
        .filter_map(|v| {
            let text = ::factory::value_text(v).trim().to_string();
            let path = file_in_worktree(worktree, &text)?;
            Some((text, path))
        })
        .collect()
}

/// `value` when it is a relative path, without `..`, to an existing regular
/// file that stays inside `worktree` (symlinks resolved), written with `/`
/// on every platform: the worktree-relative form the editor opens.
fn file_in_worktree(worktree: &Path, value: &str) -> Option<String> {
    use std::path::Component;
    let mut parts = Vec::new();
    for c in Path::new(value).components() {
        match c {
            // A leading `./` is only a way of writing the same relative path.
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let rel = parts.join("/");
    let file = worktree.join(&rel).canonicalize().ok()?;
    (file.is_file() && file.starts_with(worktree.canonicalize().ok()?)).then_some(rel)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowAction {
    None,
    Approve,
    Retry,
    Answer,
    /// The stage awaits approval with open questions, or is an idea's
    /// plan: show its record, where they are answered or the plan is split
    /// or built as one.
    Review,
    /// The run completed held at its handoff: **Mark ready**, **Dismiss**
    /// and **Retry**.
    Held,
    /// The run completed held at its handoff on an archived task: only
    /// **Dismiss**, clearing the hold on disk without touching git or
    /// GitHub.
    Dismiss,
}

/// Whether `run`'s current attempt is done with a non-empty list of open
/// questions, by the review brief's rule (its stage in `bp` declares
/// `open_questions`), which the stage record answers before approval.
/// `false` without a workflow.
pub(crate) fn has_open_questions(bp: Option<&Blueprint>, run: &Run) -> bool {
    let Some(attempt) = run.current() else {
        return false;
    };
    let (Some(stage), Some(StageResult::Done { outputs, .. })) =
        (bp.and_then(|bp| bp.stage(&attempt.stage)), &attempt.result)
    else {
        return false;
    };
    declared_open_questions(stage, Some(outputs)).is_some_and(|q| !q.is_empty())
}

/// The row's one action; `bp` is the run's workflow; none for a run of an
/// `archived` task, except **Dismiss** on a held run (a failed one offers
/// only **Mark as done** from its row's menu, [`row_mark_done`]). `held`:
/// this instance holds the run's lease, or the run is not loaded here
/// (acting on it then goes through `factory_load_run` or disk lease, which
/// refuses when another instance holds it).
pub(crate) fn row_action(
    bp: Option<&Blueprint>,
    run: &Run,
    held: bool,
    newest: bool,
    archived: bool,
) -> RowAction {
    if !held {
        return RowAction::None;
    }
    // A held run stays the owner's to act on when it is not its task's
    // newest: a held item while a later item of its idea builds, or a run
    // a later run replaced (offered no Retry, [`held_retry_offered`]). On
    // an archived task its worktree is gone, so only **Dismiss** stays.
    if run.state == RunState::Completed && run.held.is_some() {
        return if archived { RowAction::Dismiss } else { RowAction::Held };
    }
    if archived || !newest {
        return RowAction::None;
    }
    match &run.state {
        RunState::AwaitingApproval { .. }
            if has_open_questions(bp, run) || awaits_plan_review(bp, run) =>
        {
            RowAction::Review
        }
        RunState::AwaitingApproval { .. } => RowAction::Approve,
        RunState::NeedsYou { .. } if run.is_asking() => RowAction::Answer,
        RunState::NeedsYou { .. } | RunState::Failed { .. } => RowAction::Retry,
        RunState::Running { .. }
        | RunState::Completed
        | RunState::Split { .. }
        | RunState::Queued { .. }
        | RunState::Limited { .. }
        | RunState::Held { .. } => RowAction::None,
    }
}

/// What a run's row offers in its right-click menu ([`row_mark_done`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowMarkDone {
    /// No menu on this row.
    None,
    /// **Mark as done**, through the run's own Mark as done
    /// (`factory_mark_done`): its tab, rebase, chain and queue as from the
    /// run header.
    Live,
    /// **Mark as done** on disk only (`factory_mark_done_history`): the run
    /// is history (its task is archived, or a later run replaced it), so
    /// nothing in a worktree, tab, chain or queue is touched.
    History,
    /// **Mark as done**, shown disabled with this reason.
    Refused(&'static str),
}

/// Why a row's **Mark as done** is refused for a run another openOrchestra
/// instance drives.
pub(crate) const ELSEWHERE_MARK_DONE_NOTE: &str = "Another openOrchestra instance is running it";

/// What failed run `run`'s row offers in its right-click menu: only
/// **Mark as done**, only on a failed run (one stopped by you too). None
/// on a split idea (`items` items: they carry the work) or on an item of
/// an `archived` task (its idea's bookkeeping is not done there). Refused
/// while another instance drives it (`elsewhere`), and on an item out of
/// its turn (`item_in_turn`, [`super::factory::chain_allows_mark_done`]).
/// An archived task's run, or one a later run replaced (not `newest`, not
/// an item), is history; any other goes as from the run header.
pub(crate) fn row_mark_done(
    run: &Run,
    items: usize,
    item_in_turn: bool,
    newest: bool,
    archived: bool,
    elsewhere: bool,
) -> RowMarkDone {
    if !matches!(run.state, RunState::Failed { .. }) || items > 0 {
        return RowMarkDone::None;
    }
    let item = run.parent.is_some();
    if item && archived {
        return RowMarkDone::None;
    }
    if elsewhere {
        return RowMarkDone::Refused(ELSEWHERE_MARK_DONE_NOTE);
    }
    if archived {
        return RowMarkDone::History;
    }
    if item {
        return if item_in_turn {
            RowMarkDone::Live
        } else {
            RowMarkDone::Refused(ITEM_MARK_DONE_NOTE)
        };
    }
    if newest {
        RowMarkDone::Live
    } else {
        RowMarkDone::History
    }
}

/// Whether held run `e` offers **Retry**: it is its task's newest run, or
/// an item (whose chain decides, [`super::factory::held_retry_blocked`]).
/// A run a later run of its task replaced does not: its worktree is that
/// run's now.
pub(crate) fn held_retry_offered(e: &BoardEntry) -> bool {
    e.newest || e.run.parent.is_some()
}

/// A limited run's row line: when its limit resets (`until`, RFC 3339), as
/// [`display_stamp`] shows a time, `until 10:20am`; the stamp as written
/// when it cannot be read.
pub(crate) fn until_text(until: &str, now_secs: u64, offset_secs: i32) -> String {
    let when = chrono::DateTime::parse_from_rfc3339(until)
        .map(|t| display_stamp(&t.timestamp().to_string(), now_secs, offset_secs))
        .unwrap_or_else(|_| until.to_string());
    format!("until {when}")
}

/// What the factory did since the owner last had the Factory view open:
/// the morning summary line's counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Summary {
    /// Runs completed since (epoch seconds) the owner last looked.
    pub done: usize,
    /// Runs waiting on the owner now (an answer, an approval, a login or a
    /// permission to give), and runs that failed since: a failed run needs
    /// the owner's Retry, and the line has no count of its own for it.
    pub needs_you: usize,
    /// Runs waiting out a usage limit now.
    pub limited: usize,
    /// The earliest of their resets (RFC 3339), if any is waiting.
    pub limited_until: Option<String>,
    /// Runs working now.
    pub running: usize,
}

impl Summary {
    /// Nothing to say: no run is done, waiting or running.
    pub(crate) fn is_empty(&self) -> bool {
        self.done + self.needs_you + self.limited + self.running == 0
    }
}

/// When `run` finished, in epoch seconds: its last attempt's end, else its
/// start.
fn finished_secs(run: &Run) -> u64 {
    run.attempts
        .iter()
        .rev()
        .find_map(|a| a.finished_at.as_deref()?.trim().parse::<u64>().ok())
        .or_else(|| run.created_at.trim().parse().ok())
        .unwrap_or(0)
}

/// The board's runs the morning summary counts: those of tasks not
/// archived, which this instance drives. `held(id)`: whether this instance
/// holds the lease on run `id` it has loaded; `None` for a run it has not
/// loaded, which counts only once finished (a run completed before a
/// restart is not loaded again, and an unfinished one of a listed task is
/// always loaded, so it is another instance's).
pub(crate) fn summary_runs<'a>(
    entries: &'a [BoardEntry],
    held: impl Fn(&str) -> Option<bool> + 'a,
) -> impl Iterator<Item = &'a Run> + 'a {
    entries
        .iter()
        .filter(move |e| {
            !e.archived
                && held(&e.run.id).unwrap_or(matches!(
                    e.run.state,
                    RunState::Completed | RunState::Failed { .. }
                ))
        })
        .map(|e| &e.run)
}

/// The items of idea `idea` among `runs` held at their handoff (none for
/// a run that is not an idea).
fn held_items<'a>(runs: &[&'a Run], idea: &Run) -> Vec<&'a Run> {
    if idea.parent.is_some() {
        return Vec::new();
    }
    runs.iter()
        .copied()
        .filter(|r| r.parent.as_deref() == Some(idea.id.as_str()) && group_of(r) == Group::NeedsYou && r.held.is_some())
        .collect()
}

/// Whether `run` is a held item whose idea is among `runs`: the summaries
/// count it through its idea ([`held_items`]), as the list does
/// ([`row_group`]).
fn held_via_idea(runs: &[&Run], run: &Run) -> bool {
    run.held.is_some()
        && group_of(run) == Group::NeedsYou
        && run
            .parent
            .as_deref()
            .is_some_and(|idea| runs.iter().any(|r| r.id == idea))
}

/// The morning summary of `runs` since `since` (epoch seconds): the runs
/// that completed after it, and those needing the owner, waiting on a limit
/// or running now (the states are today's, whenever they began).
pub(crate) fn morning_summary<'a>(runs: impl IntoIterator<Item = &'a Run>, since: u64) -> Summary {
    let mut summary = Summary::default();
    let mut until: Option<(i64, &str)> = None;
    let runs: Vec<&Run> = runs.into_iter().collect();
    for &run in &runs {
        let held = held_items(&runs, run);
        match &run.state {
            // A held item is counted through its idea, as its row is.
            _ if held_via_idea(&runs, run) => {}
            // An idea with a held item waits on you, not done.
            _ if !held.is_empty() => {
                if held.iter().any(|i| finished_secs(i) >= since) {
                    summary.needs_you += 1;
                }
            }
            // Held: it waits on you.
            RunState::Completed if run.held.is_some() => {
                if finished_secs(run) >= since {
                    summary.needs_you += 1;
                }
            }
            // An item's run is part of its idea, which is counted instead.
            RunState::Completed if run.parent.is_none() && finished_secs(run) >= since => summary.done += 1,
            RunState::Failed { .. } if finished_secs(run) >= since => summary.needs_you += 1,
            RunState::NeedsYou { .. } | RunState::AwaitingApproval { .. } => summary.needs_you += 1,
            RunState::Running { .. } => summary.running += 1,
            RunState::Limited { until: at, .. } => {
                summary.limited += 1;
                // An unreadable stamp sorts last, so a readable one wins.
                let key = chrono::DateTime::parse_from_rfc3339(at)
                    .map(|t| t.timestamp())
                    .unwrap_or(i64::MAX);
                if until.is_none_or(|(best, _)| key < best) {
                    until = Some((key, at));
                }
            }
            _ => {}
        }
    }
    summary.limited_until = until.map(|(_, at)| at.to_string());
    summary
}

/// The summary line as its parts: `Since 11:02pm:`, then each count with
/// the group it links to (`4 done`, `1 needs you`, `1 waiting on limit
/// (until 10:20am)`, `2 running`). `None` when every count is 0. `since`
/// and `now_secs` are epoch seconds.
pub(crate) fn summary_parts(
    summary: &Summary,
    since: u64,
    now_secs: u64,
    offset_secs: i32,
) -> Option<(String, [(Group, String); 4])> {
    if summary.is_empty() {
        return None;
    }
    let since = display_stamp(&since.to_string(), now_secs, offset_secs);
    let limit = match &summary.limited_until {
        Some(until) => format!(" ({})", until_text(until, now_secs, offset_secs)),
        None => String::new(),
    };
    Some((
        format!("Since {since}:"),
        [
            (Group::Done, format!("{} done", summary.done)),
            (Group::NeedsYou, format!("{} needs you", summary.needs_you)),
            (Group::Limited, format!("{} waiting on limit{limit}", summary.limited)),
            (Group::Running, format!("{} running", summary.running)),
        ],
    ))
}

/// The summary line whole, `Since 11:02pm: 4 done · 1 needs you · 1 waiting
/// on limit (until 10:20am) · 2 running`; `None` when every count is 0.
pub(crate) fn summary_line(summary: &Summary, since: u64, now_secs: u64, offset_secs: i32) -> Option<String> {
    let (since, parts) = summary_parts(summary, since, now_secs, offset_secs)?;
    let counts: Vec<String> = parts.into_iter().map(|(_, text)| text).collect();
    Some(format!("{since} {}", counts.join(" · ")))
}

/// A workflow's permission level for people.
pub(crate) fn permissions_label(permissions: ::factory::Permissions) -> &'static str {
    match permissions {
        ::factory::Permissions::Guarded => "Guarded",
        ::factory::Permissions::Unattended => "Unattended",
    }
}

/// `stamp` (epoch seconds) as local 12-hour time, `4:55am`; with the date
/// in front when it is not the same local day as `now_secs`,
/// `Nov 26, 9:46pm`, and the year too when it is not the same year,
/// `Nov 26 2025, 9:46pm`. An unparsable stamp comes back unchanged.
pub(crate) fn display_stamp(stamp: &str, now_secs: u64, offset_secs: i32) -> String {
    use chrono::Datelike;
    let (Some(then), Some(now)) = (
        local_time(stamp, offset_secs),
        local_time(&now_secs.to_string(), offset_secs),
    ) else {
        return stamp.to_string();
    };
    let format = if then.date() == now.date() {
        "%-I:%M%P"
    } else if then.year() == now.year() {
        "%b %-d, %-I:%M%P"
    } else {
        "%b %-d %Y, %-I:%M%P"
    };
    then.format(format).to_string()
}

/// `stamp` (epoch seconds) as local wall-clock time; `None` when it is not
/// a stamp.
fn local_time(stamp: &str, offset_secs: i32) -> Option<chrono::NaiveDateTime> {
    let secs = stamp.trim().parse::<i64>().ok()?;
    chrono::DateTime::from_timestamp(secs.checked_add(i64::from(offset_secs))?, 0)
        .map(|d| d.naive_utc())
}

/// The Factories figures: how many runs need you and how many are at work
/// (the rail's badge), and a one-line summary such as
/// `1 running · 4 done today`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FactorySummary {
    pub needs_you: usize,
    /// Runs in `RunState::Running`, not held through an idea and not on an
    /// archived task. Waiting out a limit, queued or failed runs are not.
    pub running: usize,
    /// A part that is 0 is left out; `""` when both are.
    pub line: String,
}

/// The Factories figures ([`FactorySummary`]). "Today" is the local day of
/// `now_secs`, as [`display_stamp`] reckons it, against the finish of a
/// completed run's last attempt. An archived task's runs count only as done.
pub(crate) fn factory_summary(
    entries: &[BoardEntry],
    now_secs: u64,
    offset_secs: i32,
) -> FactorySummary {
    let today = local_time(&now_secs.to_string(), offset_secs).map(|t| t.date());
    let (mut need_you, mut running, mut done_today) = (0, 0, 0);
    let runs: Vec<&Run> = entries.iter().map(|e| &e.run).collect();
    for e in entries {
        let run = &e.run;
        // A held item is counted through its idea, which waits on you.
        let group = if held_items(&runs, run).is_empty() {
            group_of(run)
        } else {
            Group::NeedsYou
        };
        match group {
            _ if held_via_idea(&runs, run) => {}
            // An archived task's runs are never moved on again: one left
            // waiting or running when it was archived is history, not work.
            Group::NeedsYou | Group::Running | Group::Limited | Group::Queued if e.archived => {}
            Group::NeedsYou => need_you += 1,
            // Only a run at work counts, as in the list's Running group: an
            // item does, its split idea and the items held on it or queued
            // do not.
            Group::Running | Group::Queued => {
                if matches!(run.state, RunState::Running { .. }) {
                    running += 1;
                }
            }
            // Waiting out a limit is neither running nor waiting on you.
            Group::Limited | Group::Failed => {}
            Group::Done => {
                let finished = run
                    .current()
                    .and_then(|a| a.finished_at.as_deref())
                    .and_then(|at| local_time(at, offset_secs))
                    .map(|t| t.date());
                if finished.is_some() && finished == today {
                    done_today += 1;
                }
            }
        }
    }
    let parts: Vec<String> = [(running, "running"), (done_today, "done today")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    FactorySummary {
        needs_you: need_you,
        running,
        line: parts.join(" · "),
    }
}

/// This machine's current UTC offset, from the C library via chrono (the
/// `time` crate cannot read it reliably in a multithreaded process).
pub(crate) fn local_offset_secs() -> i32 {
    chrono::Local::now().offset().local_minus_utc()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CurrentTone {
    Running,
    Waiting,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageMark {
    NotReached,
    Visited,
    Current(CurrentTone),
}

/// What `stage` does, for people: the run's own text, else, for a stage of
/// the built-in workflow in a run saved before `about` existed, the built-in
/// text; else nothing.
pub(crate) fn stage_about(bp: &Blueprint, stage: &str) -> Option<String> {
    static BUILTIN: std::sync::OnceLock<Blueprint> = std::sync::OnceLock::new();
    if let Some(own) = bp.stage(stage).and_then(|s| s.about.clone()) {
        return Some(own);
    }
    BUILTIN
        .get_or_init(Blueprint::builtin)
        .stage(stage)
        .and_then(|s| s.about.clone())
}

pub(crate) fn stage_mark(run: &Run, stage: &str) -> StageMark {
    let tone = match &run.state {
        RunState::Running { .. } => Some(CurrentTone::Running),
        RunState::AwaitingApproval { .. }
        | RunState::NeedsYou { .. }
        | RunState::Limited { .. } => Some(CurrentTone::Waiting),
        RunState::Failed { .. } => Some(CurrentTone::Failed),
        RunState::Completed
        | RunState::Split { .. }
        | RunState::Queued { .. }
        | RunState::Held { .. } => None,
    };
    if let Some(tone) = tone
        && run_stage(run) == stage
    {
        return StageMark::Current(tone);
    }
    if run.attempts.iter().any(|a| a.stage == stage) || done_in_idea(run, stage) {
        StageMark::Visited
    } else {
        StageMark::NotReached
    }
}

/// Whether item run `run` has `stage` done in its idea, not by itself: a
/// stage before its split target, whose outputs it inherited, that it
/// never ran.
fn done_in_idea(run: &Run, stage: &str) -> bool {
    run.item.is_some()
        && run.inherited.contains_key(stage)
        && !run.attempts.iter().any(|a| a.stage == stage)
}

/// Whether `run`'s attempt `index` is finished as far as its tab goes: the
/// tab is ticked and no longer holds the task's waiting pill. It is once the
/// attempt has a result other than an `Ask` (an asking agent waits on you),
/// a later attempt began, or the run is no longer active.
pub(crate) fn attempt_tab_finished(run: &Run, index: usize) -> bool {
    let Some(attempt) = run.attempts.get(index) else {
        return false;
    };
    index + 1 < run.attempts.len()
        || !run.is_active()
        || matches!(
            attempt.result,
            Some(StageResult::Done { .. } | StageResult::Fail { .. })
        )
}

/// The chips a task row shows for `run`: every stage of `bp`, agent and
/// foreman alike, in the layout's column order (then row), each with its
/// mark.
pub(crate) fn chip_marks(bp: &Blueprint, run: &Run) -> Vec<(String, StageMark)> {
    chip_order(bp)
        .iter()
        .map(|stage| (stage.clone(), stage_mark(run, stage)))
        .collect()
}

/// Where a run is, in one glance (a task row's `5/13`): the current stage's
/// place among the chips, 1-based (the stages visited, when none is
/// current), how many chips there are, and the current stage with its tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChipProgress {
    pub at: usize,
    pub of: usize,
    pub current: Option<(String, CurrentTone)>,
}

/// [`ChipProgress`] of `chips` ([`chip_marks`]); `None` when there are none.
pub(crate) fn chip_progress(chips: &[(String, StageMark)]) -> Option<ChipProgress> {
    if chips.is_empty() {
        return None;
    }
    let current = chips.iter().enumerate().find_map(|(i, (stage, mark))| match mark {
        StageMark::Current(tone) => Some((i, stage.clone(), *tone)),
        _ => None,
    });
    let at = match &current {
        Some((i, _, _)) => i + 1,
        None => chips.iter().filter(|(_, m)| *m == StageMark::Visited).count(),
    };
    Some(ChipProgress {
        at,
        of: chips.len(),
        current: current.map(|(_, stage, tone)| (stage, tone)),
    })
}

/// Every stage of `bp` in the layout's column order (then row): the
/// chips' order. Drawn every frame for each listed run and task row, so it
/// is laid out once per workflow (kept by its whole value, on the UI
/// thread).
fn chip_order(bp: &Blueprint) -> Rc<[String]> {
    thread_local! {
        static ORDERS: RefCell<Memo<Blueprint, Rc<[String]>>> = RefCell::new(Memo::new(8));
    }
    ORDERS.with(|memo| chip_order_in(&mut memo.borrow_mut(), bp))
}

/// [`chip_order`], kept in `memo`.
fn chip_order_in(memo: &mut Memo<Blueprint, Rc<[String]>>, bp: &Blueprint) -> Rc<[String]> {
    memo.get_or_insert(
        |kept| kept == bp,
        || bp.clone(),
        || {
            let mut nodes = ::factory::layout(bp, &[]).nodes;
            nodes.sort_by_key(|n| (n.column, n.row));
            nodes.into_iter().map(|n| n.stage).collect()
        },
    )
}

/// What an attempt the owner ended by marking its run done says it came
/// to ([`::factory::Run::ended_by_you`]): not a failure, though old builds,
/// which read it as a `Fail` of [`::factory::ENDED_REASON`], say failed.
pub(crate) const ENDED_BY_YOU: &str = "Ended by you";

/// What a stage says when its attempt moved off an agent at its usage
/// limit ([`::factory::Run::switch_agent`]): `switched to Claude Code: Codex
/// is at its usage limit`.
pub(crate) fn switch_text(switch: &::factory::AgentSwitch) -> String {
    let name = |kind: &str| super::agents::agent_display(&super::AgentKind::from(kind));
    format!("switched to {}: {} is at its usage limit", name(&switch.to), name(&switch.from))
}

/// What attempt `index` came to, in one line. One left without a result
/// for an attempt on another agent says it switched ([`switch_text`]); not
/// one whose next attempt only stayed on the agent it had moved to.
pub(crate) fn attempt_outcome(run: &Run, index: usize) -> String {
    let Some(attempt) = run.attempts.get(index) else {
        return String::new();
    };
    if attempt.result.is_none()
        && let Some(switch) = run
            .attempts
            .get(index + 1)
            .filter(|next| next.stage == attempt.stage)
            .and_then(|next| next.switch.as_ref())
            .filter(|next| attempt.switch.as_ref().is_none_or(|own| own.to == next.from))
    {
        return switch_text(switch);
    }
    match &attempt.result {
        Some(StageResult::Done { next, .. }) => {
            format!("done → {}", next.as_deref().unwrap_or("?"))
        }
        Some(StageResult::Ask { .. }) => "asked a question".to_string(),
        Some(StageResult::Fail { .. }) if run.ended_by_you(index) => ENDED_BY_YOU.to_string(),
        Some(StageResult::Fail { reason }) => format!("failed: {}", one_line(reason)),
        None => match &run.state {
            RunState::NeedsYou { question, .. }
                if run.is_stalled() && index + 1 == run.attempts.len() =>
            {
                format!("stalled: {}", one_line(question))
            }
            RunState::Running { .. } if index + 1 == run.attempts.len() => "running".to_string(),
            _ => "stopped".to_string(),
        },
    }
}

/// How many times the run attempted `stage`.
pub(crate) fn stage_attempts(run: &Run, stage: &str) -> usize {
    run.attempts.iter().filter(|a| a.stage == stage).count()
}

/// A graph box's status line for `stage`: a done stage's time (`55s`, `2h
/// 15m`; `Done` without one), `Running · 5h 24m` (the current attempt's
/// time so far, to `now_secs`), `Paused`, `Needs approval`, `Needs you`,
/// `Failed`, `Stopped` or `Done in the idea` (an item's stage its idea
/// ran). `None` for a stage not reached. How many times it ran is the box's
/// badge, not part of the line.
pub(crate) fn stage_status(run: &Run, stage: &str, now_secs: u64) -> Option<String> {
    Some(match stage_mark(run, stage) {
        StageMark::Current(CurrentTone::Running) if run.paused => "Paused".to_string(),
        StageMark::Current(CurrentTone::Running) => {
            let started = run
                .current()
                .and_then(|a| a.started_at.trim().parse::<u64>().ok());
            match started {
                Some(s) => format!("Running · {}", elapsed_text(now_secs.saturating_sub(s))),
                None => "Running".to_string(),
            }
        }
        StageMark::Current(CurrentTone::Waiting) => match run.state {
            RunState::AwaitingApproval { .. } => "Needs approval".to_string(),
            _ => "Needs you".to_string(),
        },
        StageMark::Current(CurrentTone::Failed) if run.is_stopped() => "Stopped".to_string(),
        StageMark::Current(CurrentTone::Failed) => "Failed".to_string(),
        StageMark::NotReached => return None,
        StageMark::Visited if done_in_idea(run, stage) => "Done in the idea".to_string(),
        StageMark::Visited => {
            let took = run
                .attempts
                .iter()
                .rev()
                .find(|a| a.stage == stage)
                .and_then(|a| {
                    let end = a.finished_at.as_deref()?.parse::<u64>().ok()?;
                    end.checked_sub(a.started_at.parse::<u64>().ok()?)
                });
            match took {
                Some(secs) => elapsed_text(secs),
                None => "Done".to_string(),
            }
        }
    })
}

/// An attempt's times for the stage record: `started 11:34pm · 5h 24m so
/// far` while it runs, `11:34pm → 4:58am · 5h 24m` once finished (the
/// duration is left off when a stamp does not read). A finished attempt
/// from another day names its date once when it ended on the local day it
/// started: `Nov 26, 7:12pm → 7:12pm · 21s`.
pub(crate) fn attempt_times(a: &StageAttempt, now_secs: u64, offset_secs: i32) -> String {
    let start = display_stamp(&a.started_at, now_secs, offset_secs);
    let started = a.started_at.trim().parse::<u64>().ok();
    match a.finished_at.as_deref() {
        None => match started {
            Some(s) => format!(
                "started {start} · {} so far",
                elapsed_text(now_secs.saturating_sub(s))
            ),
            None => format!("started {start}"),
        },
        Some(end) => {
            let end_secs = end.trim().parse::<u64>().ok();
            // An attempt that ended on the local day it started names that
            // day once, on its start.
            let same_day = local_time(&a.started_at, offset_secs)
                .zip(local_time(end, offset_secs))
                .is_some_and(|(s, e)| s.date() == e.date());
            let end_text = match local_time(end, offset_secs).filter(|_| same_day) {
                Some(t) => t.format("%-I:%M%P").to_string(),
                None => display_stamp(end, now_secs, offset_secs),
            };
            match started.zip(end_secs) {
                Some((s, e)) => format!("{start} → {end_text} · {}", elapsed_text(e.saturating_sub(s))),
                None => format!("{start} → {end_text}"),
            }
        }
    }
}

/// A count for the stage record: `("no corrections", false)` for none,
/// `("1 nudge", true)` or `("2 nudges", true)` otherwise; the bool says
/// whether to highlight it.
pub(crate) fn quiet_count(n: u32, what: &str) -> (String, bool) {
    match n {
        0 => (format!("no {what}s"), false),
        1 => (format!("1 {what}"), true),
        _ => (format!("{n} {what}s"), true),
    }
}

/// An attempt's counts for its line in the stage record, each only when it
/// is not 0: `1 correction`, `2 nudges`; none at all for an attempt no one
/// corrected or nudged.
pub(crate) fn attempt_counts(corrections: u32, nudges: u32) -> Vec<String> {
    [(corrections, "correction"), (nudges, "nudge")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| quiet_count(n, what).0)
        .collect()
}

/// What a running stage's agent is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    /// Its tab opened and the agent has not reported yet (it may sit at a
    /// folder-trust prompt).
    Starting,
    Working,
    /// Quiet for this many seconds, below [`STALL_AFTER`].
    Quiet(u64),
    /// Quiet for this many seconds, past [`STALL_AFTER`]: a nudge is due.
    Overdue(u64),
    Paused,
}

/// What this instance has seen of a running stage's agent, from its own
/// polling; see `HarnessWorkspace::factory_agent_watch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentWatch {
    /// Its tab opened and the agent has not reported yet.
    Starting,
    /// It reported and is not idle.
    Working,
    /// Idle with no result for this long.
    Quiet(Duration),
}

/// The agent's activity while `run` is running, from what this instance
/// has seen of it (`watch`); `None` otherwise. With nothing seen (`None`:
/// another instance drives the run, or the stage has no agent tab) only a
/// pause shows, as it is in the run's file.
pub(crate) fn activity(run: &Run, watch: Option<AgentWatch>) -> Option<Activity> {
    if !matches!(run.state, RunState::Running { .. }) {
        return None;
    }
    if run.paused {
        return Some(Activity::Paused);
    }
    Some(match watch? {
        AgentWatch::Starting => Activity::Starting,
        AgentWatch::Working => Activity::Working,
        AgentWatch::Quiet(d) if d >= STALL_AFTER => Activity::Overdue(d.as_secs()),
        AgentWatch::Quiet(d) => Activity::Quiet(d.as_secs()),
    })
}

/// [`Activity`] in words.
pub(crate) fn activity_text(a: Activity) -> String {
    match a {
        Activity::Starting => "Starting…".to_string(),
        Activity::Working => "Agent working".to_string(),
        Activity::Quiet(secs) => format!("Quiet for {}", elapsed_text(secs)),
        Activity::Overdue(secs) => format!("Quiet for {}: a nudge is due", elapsed_text(secs)),
        Activity::Paused => "Paused".to_string(),
    }
}

/// How far along `run` is: `implement · 4 of 5` (the current stage and its
/// column among the workflow's chips) while it is active, else empty.
pub(crate) fn progress_label(bp: &Blueprint, run: &Run) -> String {
    if !run.is_active() {
        return String::new();
    }
    let stage = run_stage(run);
    let chips = chip_order(bp);
    match chips.iter().position(|s| *s == stage) {
        Some(i) => format!("{stage} · {} of {}", i + 1, chips.len()),
        None => String::new(),
    }
}

/// An attempt's inputs for the stage record: each name, then its text.
pub(crate) fn inputs_text(attempt: &StageAttempt) -> String {
    if attempt.inputs.is_empty() {
        return "no inputs".to_string();
    }
    attempt
        .inputs
        .iter()
        .map(|(name, text)| format!("{name}:\n{}", text.trim_end()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What attempt `index` returned, for the stage record: its outputs as
/// `name: value` and the stage it proposed, the question, or the failure.
pub(crate) fn result_text(run: &Run, index: usize) -> String {
    let Some(attempt) = run.attempts.get(index) else {
        return String::new();
    };
    match &attempt.result {
        Some(StageResult::Done { next, outputs }) => {
            let mut lines: Vec<String> = outputs
                .iter()
                .map(|(name, v)| format!("{name}: {}", ::factory::value_text(v)))
                .collect();
            if let Some(next) = next {
                lines.push(format!("next: {next}"));
            }
            if lines.is_empty() {
                "done".to_string()
            } else {
                lines.join("\n")
            }
        }
        Some(StageResult::Ask { question }) => format!("question: {question}"),
        Some(StageResult::Fail { .. }) if run.ended_by_you(index) => ENDED_BY_YOU.to_string(),
        Some(StageResult::Fail { reason }) => format!("failed: {reason}"),
        None => no_result_text(run, index),
    }
}

/// What attempt `index` of `run` shows for a result it has not written: while
/// it runs, that one is coming; else why there is none (`no result
/// (stopped)`).
fn no_result_text(run: &Run, index: usize) -> String {
    match attempt_outcome(run, index).as_str() {
        "running" => "No result yet; it appears when the stage finishes.".to_string(),
        outcome => format!("no result ({outcome})"),
    }
}

/// `v` as markdown, for the stage record and the review brief: a string as
/// it is (it is usually markdown or prose), a list of strings as bullets,
/// any other list as a fenced JSON block, an object as one [`field_markdown`]
/// per key (in the order serde_json keeps them), anything else as its plain
/// text. An empty list or object is `none`.
pub(crate) fn value_markdown(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) if items.is_empty() => "none".to_string(),
        Value::Object(map) if map.is_empty() => "none".to_string(),
        Value::Array(items) => match items.iter().map(Value::as_str).collect::<Option<Vec<_>>>() {
            Some(items) => items
                .iter()
                .map(|item| format!("- {item}"))
                .collect::<Vec<_>>()
                .join("\n"),
            None => json_block(v),
        },
        Value::Object(map) => map
            .iter()
            .map(|(name, v)| field_markdown(name, v))
            .collect::<Vec<_>>()
            .join("\n\n"),
        other => other.to_string(),
    }
}

/// `v` pretty-printed in a fenced JSON block.
fn json_block(v: &serde_json::Value) -> String {
    format!("```json\n{}\n```", serde_json::to_string_pretty(v).unwrap_or_default())
}

/// One named value as markdown: `**name**: value` for a one-line string, a
/// number, a bool, null or an empty list or object; `**name**` over a
/// string of several lines; `**name**:` over a list's [`value_markdown`] or
/// an object's fenced JSON.
fn field_markdown(name: &str, v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::String(s) if s.contains('\n') => format!("**{name}**\n\n{s}"),
        Value::Array(items) if !items.is_empty() => {
            format!("**{name}**:\n{}", value_markdown(v))
        }
        Value::Object(map) if !map.is_empty() => format!("**{name}**:\n{}", json_block(v)),
        _ => format!("**{name}**: {}", value_markdown(v)),
    }
}

/// Attempt `index`'s inputs for the stage record, as markdown: each name in
/// bold over its text. An input that is an earlier attempt's outputs, as the
/// factory handed them on ([`::factory::outputs_lines`]), is formatted from
/// those outputs as the Result tab formats them: in [`result_order`], an
/// [`output_markdown`] per output (a review's findings and a watch's checks
/// as their rows).
pub(crate) fn inputs_markdown(run: &Run, index: usize) -> String {
    let Some(attempt) = run.attempts.get(index) else {
        return String::new();
    };
    if attempt.inputs.is_empty() {
        return "no inputs".to_string();
    }
    let earlier = &run.attempts[..index];
    attempt
        .inputs
        .iter()
        .map(|(name, text)| {
            let text = text.trim_end();
            let body = match handed_on_outputs(earlier, text) {
                Some(outputs) => result_order(outputs)
                    .map(|(name, v)| output_markdown(name, v))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                None => text.to_string(),
            };
            format!("**{name}**\n\n{body}")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The outputs of the newest Done attempt in `earlier` that the factory
/// handed on as `text`, so they can be formatted from their values rather
/// than from the flattened lines.
fn handed_on_outputs<'a>(
    earlier: &'a [StageAttempt],
    text: &str,
) -> Option<&'a BTreeMap<String, serde_json::Value>> {
    earlier.iter().rev().find_map(|a| match &a.result {
        Some(StageResult::Done { outputs, .. })
            if !outputs.is_empty() && ::factory::outputs_lines(outputs).trim_end() == text =>
        {
            Some(outputs)
        }
        _ => None,
    })
}

/// Whether a link clicked in the record's formatted text may open: only a
/// web page. The text is agent-written, and the system would open any other
/// scheme (a `file:` script, an app's own scheme) as it is.
pub(crate) fn link_opens(url: &str) -> bool {
    !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && url.split_once("://").is_some_and(|(scheme, rest)| {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            !host.is_empty()
                && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        })
}

/// What attempt `index` returned, for the stage record, as markdown: each
/// output's [`field_markdown`] and the stage it proposed, the question, or
/// the failure. A split stage's plan (its stage in `bp`, the run's
/// workflow, has a split) shows its `items` as a numbered list and its
/// `coverage` as a table, as the approval card does, each when it reads.
/// What Copy and the reader give; a Done result's outputs are those of
/// [`result_fields`], in [`result_order`].
pub(crate) fn result_markdown(bp: Option<&Blueprint>, run: &Run, index: usize) -> String {
    let Some(attempt) = run.attempts.get(index) else {
        return String::new();
    };
    let field = |name: &str, text: &str| field_markdown(name, &serde_json::json!(text));
    match &attempt.result {
        Some(StageResult::Done { next, .. }) => {
            let mut fields: Vec<String> = done_fields(bp, run, index)
                .unwrap_or_default()
                .into_iter()
                .map(|f| format!("**{}**{}{}", f.name, f.sep, f.value))
                .collect();
            if let Some(next) = next {
                fields.push(field("next", next));
            }
            if fields.is_empty() {
                "done".to_string()
            } else {
                fields.join("\n\n")
            }
        }
        Some(StageResult::Ask { question }) => field("question", question),
        Some(StageResult::Fail { .. }) if run.ended_by_you(index) => ENDED_BY_YOU.to_string(),
        Some(StageResult::Fail { reason }) => field("failed", reason),
        None => no_result_text(run, index),
    }
}

/// The Result grid's rows for attempt `index` of `run` (`bp`: its
/// workflow): each output's name and its value as markdown, without the
/// name, as [`result_markdown`] formats it. In [`RESULT_LEAD`]'s order,
/// then `summary`, then the rest by name, a watch's `failures` last. The
/// stage it proposed (`next`) is left out: the attempt's line says where
/// the run went. `None` for a result that is not Done or no such attempt;
/// empty for a Done result with no outputs.
pub(crate) fn result_fields(bp: Option<&Blueprint>, run: &Run, index: usize) -> Option<Vec<(String, String)>> {
    let mut fields = done_fields(bp, run, index)?;
    let rank = |name: &str| match RESULT_LEAD.iter().position(|lead| *lead == name) {
        Some(i) => i,
        None if name == RESULT_SUMMARY => RESULT_LEAD.len(),
        None if name == RESULT_LAST => RESULT_LEAD.len() + 2,
        None => RESULT_LEAD.len() + 1,
    };
    // Stable: names of one rank keep the map's order, by name.
    fields.sort_by_key(|f| rank(&f.name));
    Some(fields.into_iter().map(|f| (f.name, f.value)).collect())
}

/// The output the Result grid shows right after [`RESULT_LEAD`].
const RESULT_SUMMARY: &str = "summary";

/// One output of a Done result as [`result_markdown`] gives it: `**name**`,
/// then `sep`, then `value`, the output's markdown without its name.
struct DoneField {
    name: String,
    sep: &'static str,
    value: String,
}

/// The outputs of attempt `index` of `run`, when its result is Done, in
/// [`result_order`]: each output's [`output_markdown`] split into its name
/// and its value, and a split stage's plan's `items` and `coverage` as a
/// numbered list and a table, each when it reads.
fn done_fields(bp: Option<&Blueprint>, run: &Run, index: usize) -> Option<Vec<DoneField>> {
    let attempt = run.attempts.get(index)?;
    let Some(StageResult::Done { outputs, .. }) = &attempt.result else {
        return None;
    };
    let split = bp
        .and_then(|bp| bp.stage(&attempt.stage))
        .is_some_and(|s| s.split.is_some());
    let plan = split
        .then(|| outputs.get("items").and_then(::factory::parse_items))
        .flatten();
    let fields = result_order(outputs)
        .map(|(name, v)| {
            let (sep, value) = match (&plan, name.as_str()) {
                (Some(items), "items") => (":\n", plan_items_markdown(items)),
                (Some(items), "coverage") => match coverage_rows(v, items.len()) {
                    Some(rows) => (":\n\n", coverage_markdown(&rows)),
                    None => split_field(name, &output_markdown(name, v)),
                },
                _ => split_field(name, &output_markdown(name, v)),
            };
            DoneField {
                name: name.clone(),
                sep,
                value,
            }
        })
        .collect();
    Some(fields)
}

/// `markdown`, one output's [`output_markdown`] (`**name**` then a
/// separator then its value), as the separator and the value.
fn split_field(name: &str, markdown: &str) -> (&'static str, String) {
    let rest = markdown.strip_prefix(&format!("**{name}**")).unwrap_or(markdown);
    for sep in [":\n\n", ":\n", ": ", "\n\n"] {
        if let Some(value) = rest.strip_prefix(sep) {
            return (sep, value.to_string());
        }
    }
    ("", rest.to_string())
}

/// A plan's coverage rows as a markdown table, a requirement no item of
/// the plan delivers flagged `⚠ not covered` (the approval card's table
/// shows it in the warning colour).
fn coverage_markdown(rows: &[CoverageRow]) -> String {
    let mut table = "| Requirement | Items |\n| --- | --- |".to_string();
    for row in rows {
        let mut items = markdown_escape(&one_line(&row.items));
        if !row.covered {
            items.push_str(" · ⚠ not covered");
        }
        table.push_str(&format!("\n| {} | {items} |", markdown_escape(&one_line(&row.requirement))));
    }
    table
}

/// The outputs a Result leads with (a watch's outcome, a review's verdict,
/// then a watch's note and commit), in this order; the rest follow by name,
/// and a watch's `failures`, hundreds of log lines, come last.
const RESULT_LEAD: [&str; 4] = ["outcome", "verdict", "note", "commit"];
const RESULT_LAST: &str = "failures";

/// `outputs` in the order the Result shows them: [`RESULT_LEAD`], the
/// others by name, then [`RESULT_LAST`].
fn result_order(
    outputs: &BTreeMap<String, serde_json::Value>,
) -> impl Iterator<Item = (&String, &serde_json::Value)> {
    let rank = |name: &str| match RESULT_LEAD.iter().position(|lead| *lead == name) {
        Some(i) => i,
        None if name == RESULT_LAST => RESULT_LEAD.len() + 1,
        None => RESULT_LEAD.len(),
    };
    let mut ordered: Vec<(&String, &serde_json::Value)> = outputs.iter().collect();
    // Stable: names of one rank keep the map's order.
    ordered.sort_by_key(|(name, _)| rank(name));
    ordered.into_iter()
}

/// One output of a Result as markdown: a review's `findings` as a bullet
/// per finding ([`finding_rows`]) and a watch's `checks` as a line per
/// check ([`check_line`]), when they read as such; anything else, and
/// either one when it does not, as its [`field_markdown`].
fn output_markdown(name: &str, v: &serde_json::Value) -> String {
    let rows = match name {
        "findings" => ::factory::review::parse_findings(v).map(|findings| {
            findings
                .iter()
                .map(|f| {
                    let (head, detail) = finding_rows(f);
                    format!("- **{}**\n  {}", markdown_escape(&head), markdown_escape(&detail))
                })
                .collect::<Vec<_>>()
        }),
        "checks" => v
            .as_array()
            .and_then(|checks| checks.iter().map(check_line).collect::<Option<Vec<_>>>()),
        _ => None,
    };
    match rows {
        Some(rows) if rows.is_empty() => format!("**{name}**: none"),
        Some(rows) => format!("**{name}**:\n{}", rows.join("\n")),
        None => field_markdown(name, v),
    }
}

/// A review finding's two rows for the record: its severity and where
/// (`file:line`, or the file alone), then the problem and its fix, each
/// kept to one line so it stays in its bullet.
pub(crate) fn finding_rows(f: &::factory::review::Finding) -> (String, String) {
    let text = |s: &str| one_line(s.trim());
    let mut head = text(&f.severity);
    match (f.file.as_deref().map(str::trim).filter(|s| !s.is_empty()), f.line) {
        (Some(file), Some(line)) => head.push_str(&format!(" · {}:{line}", text(file))),
        (Some(file), None) => head.push_str(&format!(" · {}", text(file))),
        (None, _) => {}
    }
    let mut detail = text(&f.problem);
    if let Some(fix) = f.fix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        detail.push_str(&format!(" Fix: {}", text(fix)));
    }
    (head, detail)
}

/// A watch check's line for the record, `- name · status`, its name a link
/// when its `url` is a web page ([`check_link`]); `None` when the check is
/// not an object with a `name`.
fn check_line(check: &serde_json::Value) -> Option<String> {
    let name = markdown_escape(&one_line(check.get("name")?.as_str()?.trim()));
    let status = check
        .get("status")
        .map(::factory::value_text)
        .map(|s| one_line(s.trim()))
        .unwrap_or_default();
    let name = match check.get("url").and_then(check_link) {
        Some(url) => format!("[{name}](<{url}>)"),
        None => name,
    };
    Some(if status.is_empty() {
        format!("- {name}")
    } else {
        format!("- {name} · {}", markdown_escape(&status))
    })
}

/// A check's link, when `url` is a web page, as the PR link is
/// ([`is_web_url`]), with nothing in it that would end a markdown link
/// early (a space or an angle bracket); the system opens it as it is.
pub(crate) fn check_link(url: &serde_json::Value) -> Option<String> {
    let url = url.as_str()?.trim();
    let plain = !url.chars().any(|c| c.is_whitespace() || c == '<' || c == '>');
    (plain && is_web_url(url)).then(|| url.to_string())
}

/// `text` with the characters markdown would read as formatting escaped.
fn markdown_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The label on route `e` of `bp`'s graph: a rerun loop's `feedback` or
/// `retry`, and on a route back up the graph out of a stage with a cap, the
/// cap the run stops at (`max_rounds`, plus any rounds a Retry granted
/// `run`): `fixes · max 2`. `None` for any other route.
pub(crate) fn edge_label(bp: &Blueprint, run: Option<&Run>, e: &::factory::Edge) -> Option<String> {
    if let Some(rerun) = e.rerun {
        return Some(
            match rerun {
                ::factory::Rerun::Feedback => "feedback",
                ::factory::Rerun::Retry => "retry",
            }
            .to_string(),
        );
    }
    if e.kind != ::factory::EdgeKind::Back {
        return None;
    }
    Some(format!("fixes · max {}", fix_cap(bp, run, &e.from)?))
}

/// The cap on the rounds out of fix stage `stage` of `bp`: its
/// `max_rounds`, plus any rounds a Retry granted `run`. `None` when it has
/// no cap.
pub(crate) fn fix_cap(bp: &Blueprint, run: Option<&Run>, stage: &str) -> Option<u32> {
    let cap = bp.stage(stage)?.max_rounds?;
    let granted = run.and_then(|r| r.extra_rounds.get(stage)).copied().unwrap_or(0);
    Some(cap + granted)
}

/// The label on route `e` of a run's graph, whose fix stages are tucked
/// under their parents (`tucked`, as `Layout::tucked`): a fix loop's route
/// back says only its cap, `max 2`, on a pill beside it
/// ([`fix_rounds_tip`]); any other route as [`edge_label`].
pub(crate) fn run_edge_label(
    bp: &Blueprint,
    run: Option<&Run>,
    tucked: &[(String, String)],
    e: &::factory::Edge,
) -> Option<String> {
    let fix_loop = e.rerun.is_none() && tucked.iter().any(|(s, p)| *s == e.from && *p == e.to);
    if fix_loop {
        return fix_cap(bp, run, &e.from).map(|n| format!("max {n}"));
    }
    edge_label(bp, run, e)
}

/// The tooltip of a fix loop's cap pill: `Fix rounds: up to 2`, then the
/// route's `when` on a line of its own.
pub(crate) fn fix_rounds_tip(cap: u32, when: Option<&str>) -> String {
    match when {
        Some(when) => format!("Fix rounds: up to {cap}\n{when}"),
        None => format!("Fix rounds: up to {cap}"),
    }
}

/// A factory stage tab's title: `<label> · <stage>`, where `label` is the
/// name an ordinary tab of that agent shows (`agent_short_name`), so
/// `Claude · triage`; `✓ Claude · triage` once the attempt has finished.
pub(crate) fn stage_tab_title(label: &str, stage: &str, finished: bool) -> String {
    let mark = if finished { "✓ " } else { "" };
    format!("{mark}{label} · {stage}")
}

/// Whether `title` is a [`stage_tab_title`] for agent label `label`: the tab
/// strip shows such a title in place of the bare agent name.
pub(crate) fn is_stage_tab_title(title: &str, label: &str) -> bool {
    title
        .strip_prefix("✓ ")
        .unwrap_or(title)
        .strip_prefix(label)
        .and_then(|rest| rest.strip_prefix(" · "))
        .is_some_and(|stage| !stage.is_empty())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use ::factory::{Blueprint, StageAttempt};
    use std::collections::BTreeMap;

    /// A [`FactorySummary`] to compare against.
    fn fsum(needs_you: usize, running: usize, line: &str) -> FactorySummary {
        FactorySummary {
            needs_you,
            running,
            line: line.into(),
        }
    }

    #[test]
    fn stage_about_falls_back_to_the_builtin_for_old_snapshots() {
        let mut bp = Blueprint::builtin();
        for s in bp.stages.values_mut() {
            s.about = None;
        }
        let builtin = Blueprint::builtin();
        assert_eq!(
            stage_about(&bp, "spec"),
            builtin.stage("spec").unwrap().about.clone()
        );
        assert!(stage_about(&bp, "spec").unwrap().starts_with("Writes a short spec"));
        bp.stages.get_mut("spec").unwrap().about = Some("Mine.".into());
        assert_eq!(stage_about(&bp, "spec").as_deref(), Some("Mine."));
        let mut custom = bp.stages.get("implement").unwrap().clone();
        custom.name = "build".into();
        custom.about = None;
        bp.stages.insert("build".into(), custom);
        assert_eq!(stage_about(&bp, "build"), None);
    }

    pub(crate) fn run(id: &str, created: &str, state: RunState) -> Run {
        Run {
            id: id.into(),
            task_id: "t".into(),
            request: "r".into(),
            blueprint: "b".into(),
            created_at: created.into(),
            state,
            attempts: Vec::new(),
            pending_note: None,
            approvals: BTreeMap::new(),
            snapshot_late: false,
            paused: false,
            extra_rounds: Default::default(),
            attempts_at_retry: 0,
            parent: None,
            item: None,
            inherited: Default::default(),
            idea_request: None,
            base: None,
            cut_from: None,
            limit_streak: 0,
            limit_continued_at: None,
            parked_on: None,
            held: None,
            skill_review: None,
            linear_posted: Vec::new(),
            marked_done_at: None,
            git_config: None,
            git_config_refused_at: None,
        }
    }

    pub(crate) fn attempt(stage: &str, started: &str, result: Option<StageResult>) -> StageAttempt {
        StageAttempt {
            stage: stage.into(),
            attempt: 1,
            started_at: started.into(),
            finished_at: None,
            inputs: BTreeMap::new(),
            result,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: Vec::new(),
            review_answers: Vec::new(),
            verified_change: None,
            switch: None,
        }
    }

    pub(crate) fn done(next: &str, outputs: &[(&str, &str)]) -> Option<StageResult> {
        Some(StageResult::Done {
            next: Some(next.into()),
            outputs: outputs
                .iter()
                .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
                .collect(),
        })
    }

    fn running(stage: &str) -> RunState {
        RunState::Running { stage: stage.into() }
    }

    #[test]
    fn the_summary_counts_only_this_instances_listed_runs() {
        let on = |id: &str, state: RunState, archived: bool| BoardEntry {
            archived,
            ..entry(run(id, "1795900000", state), true)
        };
        let board = [
            on("mine", running("implement"), false),
            on("theirs", running("implement"), false),
            on("archived", running("implement"), false),
            on("history", RunState::Completed, true),
            on("done", RunState::Completed, false),
            on("their-failure", RunState::Failed { stage: "s".into(), reason: "r".into() }, false),
        ];
        // Loaded here: with this instance's lease (`Some(true)`) or
        // another's (`Some(false)`); `None`: not loaded, as a run that
        // completed before a restart.
        let held = |id: &str| match id {
            "mine" => Some(true),
            "theirs" | "their-failure" => Some(false),
            // An archived task's run, as it was loaded before the archive.
            "archived" => Some(true),
            _ => None,
        };
        let mut board = board;
        board[2].archived = true;
        let ids: Vec<&str> = summary_runs(&board, held).map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["mine", "done"]);
        let summary = morning_summary(summary_runs(&board, held), 0);
        assert_eq!((summary.running, summary.done, summary.needs_you), (1, 1, 0));
    }

    #[test]
    fn held_runs_show_under_needs_you_and_in_the_summary() {
        let held_at = |id: &str, at: &str| {
            let mut r = run(id, "1795900000", RunState::Completed);
            let mut a = attempt("handoff", "1795900000", None);
            a.finished_at = Some(at.to_string());
            r.attempts.push(a);
            r.held = Some(::factory::HOLD_RISK_HIGH.into());
            r
        };
        let held = held_at("held", "1795960000");
        assert_eq!(group_of(&held), Group::NeedsYou);
        assert_eq!(row_line(None, &held, 0), "Merge risk high");
        // Dismissed or marked ready: done again.
        let mut released = held.clone();
        released.held = None;
        assert_eq!(group_of(&released), Group::Done);
        let entries = [entry(held.clone(), true), entry(released.clone(), true)];
        let groups: Vec<Group> = grouped(&entries).iter().map(|(g, _)| *g).collect();
        assert_eq!(groups, [Group::NeedsYou, Group::Done]);
        assert_eq!(newest_waiting(&entries).map(|e| e.run.id.as_str()), Some("held"));
        // A held item of a split idea: the chain went on past it, but the
        // idea's row waits on you, with item 2 running or every item built.
        let idea = run("idea", "1795900000", RunState::Split { items: 2 });
        let mut one = held_at("one", "1795960000");
        (one.parent, one.item) = (Some("idea".into()), Some(1));
        let mut two = run("two", "1795900000", running("implement"));
        (two.parent, two.item) = (Some("idea".into()), Some(2));
        let chain = [entry(idea.clone(), true), entry(one.clone(), false), entry(two.clone(), false)];
        let g = grouped(&chain);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].0, g[0].1[0].entry.run.id.as_str()), (Group::NeedsYou, "idea"));
        two.state = RunState::Completed;
        let mut built = idea.clone();
        built.state = RunState::Completed;
        let chain = [entry(built, true), entry(one, false), entry(two, false)];
        assert_eq!(grouped(&chain)[0].0, Group::NeedsYou);
        // The summary counts it as needing you once it finished since you
        // last looked, an item too; not as done.
        let mut item = held_at("item", "1795960001");
        item.parent = Some("idea".into());
        let earlier = held_at("earlier", "1795950000");
        let since = 1_795_955_000;
        let summary = morning_summary(&[held, item, earlier, released], since);
        assert_eq!((summary.needs_you, summary.done), (2, 1));
    }

    #[test]
    fn an_idea_with_a_held_item_counts_once_as_needing_you() {
        let at = "1795960000";
        let done = |id: &str, state: RunState| {
            let mut r = run(id, "1795900000", state);
            let mut a = attempt("handoff", "1795900000", None);
            a.finished_at = Some(at.to_string());
            r.attempts.push(a);
            r
        };
        let item = |id: &str, k: u32, state: RunState| {
            let mut r = done(id, state);
            (r.parent, r.item) = (Some("idea".into()), Some(k));
            r
        };
        let mut one = item("one", 1, RunState::Completed);
        one.held = Some(::factory::HOLD_NO_PROOF.into());
        // Built, item 1 held: one "needs you", through the idea, and the
        // idea is not done.
        let built = [
            done("idea", RunState::Completed),
            one.clone(),
            item("two", 2, RunState::Completed),
        ];
        let summary = morning_summary(&built, 1_795_955_000);
        assert_eq!((summary.needs_you, summary.done), (1, 0));
        let entries: Vec<BoardEntry> = built.iter().cloned().map(|r| entry(r, true)).collect();
        let summary = factory_summary(&entries, 1_795_960_100, 0);
        assert_eq!((summary.needs_you, summary.running), (1, 0));
        assert_eq!(summary.line, "1 done today", "item 2 only, not the idea");
        // Still building on item 2: needs you once, one running.
        let building = [
            done("idea", RunState::Split { items: 2 }),
            one,
            item("two", 2, running("implement")),
        ];
        let summary = morning_summary(&building, 1_795_955_000);
        assert_eq!((summary.needs_you, summary.running, summary.done), (1, 1, 0));
        let entries: Vec<BoardEntry> = building.iter().cloned().map(|r| entry(r, true)).collect();
        assert_eq!(factory_summary(&entries, 1_795_960_100, 0), fsum(1, 1, "1 running"));
    }

    #[test]
    fn morning_summary_counts_since_last_seen() {
        let finished = |id: &str, at: &str| {
            let mut r = run(id, "1795900000", RunState::Completed);
            let mut a = attempt("handoff", "1795900000", None);
            a.finished_at = Some(at.to_string());
            r.attempts.push(a);
            r
        };
        let limited = |id: &str, until: &str| {
            run(id, "1795900000", RunState::Limited {
                stage: "implement".into(),
                agent: "codex".into(),
                until: until.into(),
            })
        };
        let runs = [
            finished("before", "1795950000"),
            finished("after", "1795960000"),
            finished("after-too", "1795960001"),
            run("asks", "1795900000", RunState::NeedsYou { stage: "s".into(), question: "q".into() }),
            run("approve", "1795900000", RunState::AwaitingApproval { stage: "s".into() }),
            limited("late", "2026-11-29T16:00:00Z"),
            limited("soon", "2026-11-29T15:20:00Z"),
            run("going", "1795900000", running("implement")),
            run("waits", "1795900000", RunState::Queued { since: "1".into() }),
            // Failed before `since`: not news. Failed after it: needs you.
            run("broke", "1795900000", RunState::Failed { stage: "s".into(), reason: "r".into() }),
            {
                let mut r = run("broke-now", "1795900000", RunState::Failed { stage: "s".into(), reason: "r".into() });
                let mut a = attempt("implement", "1795900000", None);
                a.finished_at = Some("1795960002".into());
                r.attempts.push(a);
                r
            },
            // An item is its idea's, counted once with it.
            {
                let mut r = finished("item", "1795960003");
                r.parent = Some("after".into());
                r
            },
        ];
        let since = 1_795_955_000;
        let summary = morning_summary(&runs, since);
        assert_eq!(
            summary,
            Summary {
                done: 2,
                needs_you: 3,
                limited: 2,
                limited_until: Some("2026-11-29T15:20:00Z".into()),
                running: 1,
            }
        );
        // From before them all, the earlier completion counts too.
        assert_eq!(morning_summary(&runs, 0).done, 3);
        assert_eq!(morning_summary(&runs, 0).needs_you, 4);
        // 14:00Z, 9:00am at UTC−5; since 7:23am.
        let (now, offset) = (1_795_960_800, -5 * 3600);
        assert_eq!(
            summary_line(&summary, since, now, offset).unwrap(),
            "Since 7:23am: 2 done · 3 needs you · 2 waiting on limit (until 10:20am) · 1 running"
        );
        // Without a limit the count stands alone; with nothing at all the line is hidden.
        let none = morning_summary(&[run("going", "1", running("implement"))], since);
        assert_eq!(
            summary_line(&none, since, now, offset).unwrap(),
            "Since 7:23am: 0 done · 0 needs you · 0 waiting on limit · 1 running"
        );
        assert_eq!(summary_line(&morning_summary([], since), since, now, offset), None);
        let queued_only = morning_summary(&[run("q", "1", RunState::Queued { since: "1".into() })], since);
        assert_eq!(summary_line(&queued_only, since, now, offset), None);
    }

    #[test]
    fn waiting_on_limit_group_shows_until() {
        // 14:00Z, 9:00am at UTC−5.
        let (now, offset) = (1_795_960_800, -5 * 3600);
        let limited = run(
            "limited",
            "1795950000",
            RunState::Limited {
                stage: "implement".into(),
                agent: "codex".into(),
                until: "2026-11-29T15:20:00Z".into(),
            },
        );
        let going = run("going", "1795950001", RunState::Running { stage: "spec".into() });
        let asking = run(
            "asking",
            "1795950002",
            RunState::NeedsYou {
                stage: "spec".into(),
                question: "q".into(),
            },
        );
        let entries = [
            entry(limited.clone(), true),
            entry(going, true),
            entry(asking, true),
        ];
        let g = grouped(&entries);
        let order: Vec<Group> = g.iter().map(|(g, _)| *g).collect();
        // Its own group, after Running: it neither runs nor needs you.
        assert_eq!(order, [Group::NeedsYou, Group::Running, Group::Limited]);
        assert_eq!(row_ids(&g[2].1), ["limited"]);
        assert_eq!(group_header(Group::Limited, 1), "Waiting on limit (1)");
        // Each row says until when, in local time.
        assert_eq!(until_text("2026-11-29T15:20:00Z", now, offset), "until 10:20am");
        assert_eq!(
            until_text("2026-11-30T15:20:00Z", now, offset),
            "until Nov 30, 10:20am"
        );
        assert_eq!(until_text("soon", now, offset), "until soon");
        assert_eq!(
            row_line(None, &limited, now),
            until_text("2026-11-29T15:20:00Z", now, local_offset_secs())
        );
        // Not "needs you", and not running, in the sidebar's figures.
        assert_eq!(factory_summary(&entries[..1], now, offset), fsum(0, 0, ""));
        // The task's run bar names the agent for people.
        use crate::workspace::factory::{FactoryBarAction, factory_bar_text};
        assert_eq!(
            factory_bar_text(None, &limited, true),
            Some((
                "Factory: implement is waiting for Codex's usage limit".to_string(),
                FactoryBarAction::None
            ))
        );
    }

    fn entry(r: Run, newest: bool) -> BoardEntry {
        BoardEntry {
            run: r,
            task_id: "t".into(),
            task_name: "T".into(),
            task_slug: "t".into(),
            repo: "r".into(),
            newest,
            archived: false,
            workflow: EntryWorkflow::Missing,
            kept_prompts: HashSet::new(),
            brief_files: HashMap::new(),
            verify_words: Vec::new(),
        }
    }

    #[test]
    fn task_runs_newest_first_for_the_task_only() {
        let of = |task: &str, r: Run, newest: bool| BoardEntry {
            task_id: task.into(),
            task_slug: task.into(),
            ..entry(r, newest)
        };
        // Task `t` ran three times; `u`'s run is newer than all of them.
        let board = vec![
            of("t", run("first", "100", RunState::Completed), false),
            of("u", run("other", "900", running("implement")), true),
            of("t", run("third", "300", running("implement")), true),
            of("t", run("second", "200", RunState::Completed), false),
        ];
        let ids = |task: &str| -> Vec<String> {
            task_runs(&board, task).iter().map(|e| e.run.id.clone()).collect()
        };
        assert_eq!(ids("t"), ["third", "second", "first"]);
        assert_eq!(ids("u"), ["other"]);
        assert!(ids("gone").is_empty());

        // A split idea: the item it is on acts for the task, so it comes
        // first, though a later item is newer.
        let idea = run("idea", "100", RunState::Split { items: 2 });
        let item = |id: &str, created: &str, state: RunState, k: u32| {
            let mut r = run(id, created, state);
            r.parent = Some("idea".into());
            r.item = Some(k);
            r
        };
        let board = vec![
            of("t", idea, false),
            of("t", item("item-1", "110", running("implement"), 1), true),
            of("t", item("item-2", "120", RunState::Queued { since: "120".into() }, 2), false),
        ];
        let ids: Vec<&str> = task_runs(&board, "t").iter().map(|e| e.run.id.as_str()).collect();
        assert_eq!(ids, ["item-1", "item-2", "idea"]);
    }

    pub(crate) fn task(slug: &str, members: usize, archived: bool) -> worktrees::Task {
        worktrees::Task {
            archived_at: None,
            id: slug.into(),
            name: format!("Task {slug}"),
            slug: slug.into(),
            home_repo: "r".into(),
            members: (0..members)
                .map(|i| worktrees::TaskMember {
                    repo: format!("r{i}"),
                    worktree_id: String::new(),
                    path: std::path::PathBuf::new(),
                    branch: String::new(),
                })
                .collect(),
            agent_kind: Default::default(),
            created_at: "1".into(),
            archived,
        }
    }

    pub(crate) fn write_run(root: &Path, slug: &str, r: &Run) {
        ::factory::save_run(&::factory::runs_dir(root, slug), r).unwrap();
    }

    #[test]
    fn groups_in_order_and_newest_first() {
        let entries = vec![
            entry(run("d", "10", RunState::Completed), true),
            entry(run("r1", "20", running("spec")), true),
            entry(run("r2", "30", running("spec")), false),
            entry(
                run("n", "5", RunState::AwaitingApproval { stage: "spec".into() }),
                true,
            ),
        ];
        let g = grouped(&entries);
        let order: Vec<Group> = g.iter().map(|(g, _)| *g).collect();
        assert_eq!(order, [Group::NeedsYou, Group::Running, Group::Done]);
        let running_ids: Vec<&str> = g[1].1.iter().map(|r| r.entry.run.id.as_str()).collect();
        assert_eq!(running_ids, ["r2", "r1"]);
    }

    /// Item `k` of idea `idea`, titled `Item <k> title`.
    fn item_run(idea: &str, k: u32, state: RunState) -> Run {
        let mut r = run(&format!("{idea}-item-{k:02}"), "50", state);
        r.parent = Some(idea.into());
        r.item = Some(k);
        r.request = format!("Item {k} title\n\nGoal: g\nDone when: d");
        r
    }

    fn row_ids<'a>(rows: &[ListRow<'a>]) -> Vec<&'a str> {
        rows.iter().map(|r| r.entry.run.id.as_str()).collect()
    }

    #[test]
    fn idea_rows_list_items_in_order() {
        let bp = Blueprint::builtin();
        let mut first = item_run("idea", 1, RunState::Completed);
        first.attempts.push(attempt(
            "handoff",
            "1",
            done("end", &[("pr_url", "https://github.com/o/r/pull/12"), ("pr", "ready")]),
        ));
        let entries = vec![
            entry(item_run("idea", 3, RunState::Held { on: 2 }), false),
            entry(run("idea", "40", RunState::Split { items: 3 }), false),
            entry(first, false),
            entry(item_run("idea", 2, running("implement")), true),
            entry(run("other", "30", RunState::Completed), true),
        ];
        let g = grouped(&entries);
        // The idea is one row, in its current item's group, with its items
        // under it in plan order: none is a row of its own.
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].0, Group::Running);
        assert_eq!(row_ids(&g[0].1), ["idea"]);
        let idea = &g[0].1[0];
        assert_eq!(idea.current.run.id, "idea-item-02");
        let lines: Vec<String> = idea
            .items
            .iter()
            .map(|e| item_line(Some(&bp), &e.run, None, &[]))
            .collect();
        assert_eq!(
            lines,
            [
                "1 · Item 1 title · PR #12 ready",
                "2 · Item 2 title · running implement",
                "3 · Item 3 title · waits for 2",
            ]
        );
        assert_eq!(idea_line(Some(&bp), idea, 0), "split into 3 PRs, one at a time");
        assert_eq!((g[1].0, row_ids(&g[1].1)), (Group::Done, vec!["other"]));

        // An idea whose item waits on you is under Needs you; once every
        // item is built, under Done, and says so.
        let mut entries = entries;
        entries[3].run.state = RunState::AwaitingApproval { stage: "implement".into() };
        assert_eq!(grouped(&entries)[0].0, Group::NeedsYou);
        for e in entries.iter_mut().filter(|e| e.run.parent.is_some()) {
            e.run.state = RunState::Completed;
        }
        entries[1].run.state = RunState::Completed;
        let g = grouped(&entries);
        assert_eq!((g[0].0, row_ids(&g[0].1)), (Group::Done, vec!["idea", "other"]));
        assert_eq!(idea_line(Some(&bp), &g[0].1[0], 0), "built in 3 PRs");

        // Items left over from a split that never finished are no rows.
        let leftover = vec![
            entry(run("idea", "40", RunState::AwaitingApproval { stage: "plan".into() }), true),
            entry(item_run("idea", 1, RunState::Queued { since: "1".into() }), false),
        ];
        let g = grouped(&leftover);
        assert_eq!(g.len(), 1);
        assert_eq!(row_ids(&g[0].1), ["idea"]);
        assert!(g[0].1[0].items.is_empty());
    }

    #[test]
    fn queued_group_shows_place_in_line() {
        let bp = Blueprint::builtin();
        let queued = |since: &str| RunState::Queued { since: since.into() };
        let mut entries = vec![
            entry(run("late", "3", queued("300")), true),
            entry(run("early", "2", queued("100")), true),
            entry(run("go", "1", running("spec")), true),
            // An idea whose current item waits for a slot is in line at
            // that item's place.
            entry(run("idea", "4", RunState::Split { items: 2 }), false),
            entry(item_run("idea", 1, queued("200")), true),
            entry(item_run("idea", 2, RunState::Held { on: 1 }), false),
        ];
        // An archived task's queued run never starts: it has no place.
        let mut gone = entry(run("gone", "0", queued("50")), true);
        gone.archived = true;
        entries.push(gone);
        let places = queue_places(&entries);
        assert_eq!(places.get("early"), Some(&1));
        assert_eq!(places.get("idea-item-01"), Some(&2));
        assert_eq!(places.get("late"), Some(&3));
        assert_eq!(places.get("gone"), None);
        let g = grouped(&entries);
        let order: Vec<Group> = g.iter().map(|(g, _)| *g).collect();
        assert_eq!(order, [Group::Running, Group::Queued]);
        // In line order, not newest first.
        assert_eq!(row_ids(&g[1].1), ["early", "idea", "late", "gone"]);
        assert_eq!(group_header(Group::Queued, 4), "Queued (4)");
        assert_eq!(queued_text(places.get("early").copied()), "queued, 1st in line");
        assert_eq!(queued_text(places.get("late").copied()), "queued, 3rd in line");
        assert_eq!(queued_text(None), "queued");
        let item = &entries[4].run;
        assert_eq!(
            item_line(Some(&bp), item, places.get(&item.id).copied(), &[]),
            "1 · Item 1 title · queued, 2nd in line"
        );
        let ordinals: Vec<String> = [1, 2, 3, 4, 11, 12, 13, 21, 22, 101, 111].map(place_text).into();
        assert_eq!(
            ordinals,
            [
                "1st in line", "2nd in line", "3rd in line", "4th in line", "11th in line",
                "12th in line", "13th in line", "21st in line", "22nd in line", "101st in line",
                "111th in line",
            ]
        );
    }

    #[test]
    fn coverage_rows_flag_uncovered() {
        let coverage = serde_json::json!([
            {"requirement": "Export CSV", "items": [1, 2]},
            {"requirement": "Docs", "items": []},
            {"requirement": "Undo", "items": ["3"]},
            {"requirement": "Sync", "items": [9]},
        ]);
        let row = |requirement: &str, items: &str, covered: bool| CoverageRow {
            requirement: requirement.into(),
            items: items.into(),
            covered,
        };
        // Item 9 of a three-item plan delivers nothing.
        assert_eq!(
            coverage_rows(&coverage, 3),
            Some(vec![
                row("Export CSV", "1, 2", true),
                row("Docs", "none", false),
                row("Undo", "3", true),
                row("Sync", "9", false),
            ])
        );
        assert_eq!(coverage_rows(&serde_json::json!("not a list"), 3), None);

        // The plan's approval card: the items as a numbered list and the
        // coverage as its rows; any other stage's outputs stay as they are.
        let items = r#"[{"title":"Model","goal":"Add the model","done_when":"tests pass","files":["a.rs"]},{"title":"UI","goal":"Show it","done_when":"it shows"}]"#;
        let coverage = r#"[{"requirement":"Export","items":[1,2]},{"requirement":"Docs","items":[]}]"#;
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "plan".into() });
        r.attempts.push(attempt(
            "plan",
            "1",
            done("implement", &[("items", items), ("coverage", coverage), ("plan_path", "docs/plan.md")]),
        ));
        let brief = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        let by_name = |n: &str| brief.items.iter().find(|i| i.name == n).unwrap();
        assert_eq!(
            by_name("items").markdown.as_deref(),
            Some("1. **Model**\n   Add the model\n   Done when: tests pass\n   Files: `a.rs`\n2. **UI**\n   Show it\n   Done when: it shows")
        );
        assert_eq!(by_name("items").coverage, None);
        assert_eq!(
            by_name("coverage").coverage,
            Some(vec![row("Export", "1, 2", true), row("Docs", "none", false)])
        );
        assert_eq!(by_name("plan_path").coverage, None);
        // A spec's outputs keep their own look.
        let spec = waiting_spec(&[("spec_path", "s.md")]);
        let brief = review_brief(&Blueprint::builtin(), &spec, &HashMap::new()).unwrap();
        assert!(brief.items.iter().all(|i| i.coverage.is_none()));
    }

    /// An idea of Request to PR waiting on a plan of `n` items, with
    /// `reason` as its `split_reason` when given.
    fn waiting_plan(n: usize, reason: Option<&str>) -> Run {
        let items: Vec<serde_json::Value> = (1..=n)
            .map(|k| serde_json::json!({"title": format!("Part {k}"), "goal": "g", "done_when": "d"}))
            .collect();
        let items = serde_json::Value::Array(items).to_string();
        let mut outputs = vec![("items", items.as_str()), ("coverage", "[]"), ("plan_path", "docs/plan.md")];
        outputs.extend(reason.map(|r| ("split_reason", r)));
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "plan".into() });
        r.attempts.push(attempt("plan", "1", done("implement", &outputs)));
        r
    }

    #[test]
    fn a_plan_of_several_items_offers_a_split_or_one_pr() {
        let bp = Blueprint::builtin();
        let r = waiting_plan(4, Some("The launch must land first."));
        let brief = review_brief(&bp, &r, &HashMap::new()).unwrap();
        assert_eq!(brief.heading, "plan is waiting for your approval");
        assert_eq!(
            brief.actions,
            "Review the plan below. Split into 4 PRs builds the items one after another; \
             Build as one PR builds the whole plan in one pull request; \
             Send feedback runs plan again with your note."
        );
        assert_eq!(
            brief.plan,
            Some(PlanChoice::Split(SplitSummary {
                items: 4,
                title: "Builds as 4 pull requests, one after another".into(),
                reason: Some("Why several: The launch must land first.".into()),
                note: "Each PR starts once the one before it is open. Prefer one PR? \
                       Build as one PR builds the whole plan in a single pull request."
                    .into(),
            }))
        );
        // The reason is in the box, not an output row.
        let names: Vec<_> = brief.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["items", "coverage", "plan_path"]);
        // The row and the task bar send you to the card.
        assert!(awaits_plan_review(Some(&bp), &r));
        assert_eq!(row_action(Some(&bp), &r, true, true, false), RowAction::Review);
        assert_eq!(row_line(Some(&bp), &r, 0), "plan ready: 4 PRs or one");
        assert_eq!(why_several(Some(&bp), &r).as_deref(), Some("Why several: The launch must land first."));
    }

    #[test]
    fn a_plan_with_no_reason_still_offers_both() {
        // A run from before split_reason, or a blank one: no Why line.
        let bp = Blueprint::builtin();
        for r in [waiting_plan(2, None), waiting_plan(2, Some("  "))] {
            let brief = review_brief(&bp, &r, &HashMap::new()).unwrap();
            let Some(PlanChoice::Split(summary)) = &brief.plan else {
                panic!("{:?}", brief.plan);
            };
            assert_eq!(summary.items, 2);
            assert_eq!(summary.reason, None);
            assert!(brief.actions.starts_with("Review the plan below. Split into 2 PRs"));
            assert_eq!(why_several(Some(&bp), &r), None);
        }
    }

    #[test]
    fn a_plan_of_one_item_is_built_as_one_pr() {
        let bp = Blueprint::builtin();
        let r = waiting_plan(1, Some("It fits one pull request."));
        let brief = review_brief(&bp, &r, &HashMap::new()).unwrap();
        assert_eq!(brief.plan, Some(PlanChoice::One));
        assert_eq!(
            brief.actions,
            "Review the plan below. Build as one PR builds the plan in one pull request; \
             Send feedback runs plan again with your note."
        );
        // With no box, the reason stays an output row.
        assert!(brief.items.iter().any(|i| i.name == "split_reason"));
        assert_eq!(row_line(Some(&bp), &r, 0), "plan ready: one PR");
        assert_eq!(row_action(Some(&bp), &r, true, true, false), RowAction::Review);
    }

    #[test]
    fn only_an_ideas_plan_offers_the_choice() {
        let bp = Blueprint::builtin();
        // An item never waits on a plan's choice.
        let mut item = waiting_plan(3, Some("r"));
        item.parent = Some("idea".into());
        item.item = Some(1);
        assert!(!awaits_plan_review(Some(&bp), &item));
        assert_eq!(review_brief(&bp, &item, &HashMap::new()).unwrap().plan, None);
        assert_eq!(row_line(Some(&bp), &item, 0), "plan ready for approval");
        assert_eq!(why_several(Some(&bp), &item), None);
        // Without its workflow, the row says what it can.
        let idea = waiting_plan(3, None);
        assert!(!awaits_plan_review(None, &idea));
        assert_eq!(row_line(None, &idea, 0), "plan ready for approval");
        // A spec waiting for approval is approved from the row as before.
        let spec = waiting_spec(&[("spec_path", "s.md")]);
        assert_eq!(review_brief(&bp, &spec, &HashMap::new()).unwrap().plan, None);
        assert_eq!(row_action(Some(&bp), &spec, true, true, false), RowAction::Approve);
    }

    #[test]
    fn a_plans_result_shows_its_items_and_coverage() {
        let items = r#"[{"title":"Model","goal":"Add the model","done_when":"tests pass","files":["a.rs"]},{"title":"UI","goal":"Show it","done_when":"it shows"}]"#;
        let coverage = r#"[{"requirement":"Export | CSV","items":[1,2]},{"requirement":"Docs","items":[]},{"requirement":"Sync","items":[9]}]"#;
        let mut r = run("r", "1", RunState::Split { items: 2 });
        r.attempts.push(attempt(
            "plan",
            "1",
            done("implement", &[("items", items), ("coverage", coverage), ("plan_path", "docs/plan.md")]),
        ));
        let bp = Blueprint::builtin();
        assert_eq!(
            result_markdown(Some(&bp), &r, 0),
            "**coverage**:\n\n\
             | Requirement | Items |\n\
             | --- | --- |\n\
             | Export \\| CSV | 1, 2 |\n\
             | Docs | none · ⚠ not covered |\n\
             | Sync | 9 · ⚠ not covered |\n\n\
             **items**:\n\
             1. **Model**\n   Add the model\n   Done when: tests pass\n   Files: `a.rs`\n\
             2. **UI**\n   Show it\n   Done when: it shows\n\n\
             **plan_path**: docs/plan.md\n\n\
             **next**: implement"
        );
        // Outputs that do not read keep their own look; so does the same
        // stage of a workflow with no split, and a run with no workflow.
        r.attempts[0].result = done("implement", &[("items", "not a list"), ("coverage", coverage)]);
        assert!(result_markdown(Some(&bp), &r, 0).contains("**items**: not a list"));
        r.attempts[0].result = done("implement", &[("items", items), ("coverage", coverage)]);
        assert!(!result_markdown(None, &r, 0).contains("| Requirement |"));
        let mut plain = bp.clone();
        plain.stages.get_mut("plan").unwrap().split = None;
        assert!(!result_markdown(Some(&plain), &r, 0).contains("1. **Model**"));
    }

    #[test]
    fn restack_plan_orders_and_retargets_merged() {
        let item = |k: u32, merged: bool| ItemBranch {
            k,
            branch: format!("feat/big-{k}"),
            exists: true,
            merged,
            pr_url: Some(format!("https://github.com/o/r/pull/{k}")),
            tip: Some(format!("tip{k}")),
            merged_head: merged.then(|| format!("head{k}")),
            cut_from: Some(format!("cut{k}")),
        };
        // Each item replays from its own cut point, with the branch below
        // named.
        let step = |k: u32, onto: RestackOnto, retarget: bool| RestackStep {
            k,
            branch: format!("feat/big-{k}"),
            onto,
            merged_below: Vec::new(),
            cut_from: Some(format!("cut{k}")),
            retarget: retarget.then(|| format!("https://github.com/o/r/pull/{k}")),
            below: (k > 1).then(|| format!("feat/big-{}", k - 1)),
            merged_head: None,
        };
        // Above merged item `m`: its head, then its tip; just above it, its
        // merged head too.
        let above = |mut s: RestackStep, m: u32| {
            s.merged_below = vec![format!("head{m}"), format!("tip{m}")];
            if s.k == m + 1 {
                s.merged_head = Some(format!("head{m}"));
            }
            s
        };
        let below = |k: u32| RestackOnto::Branch(format!("feat/big-{k}"));
        let default = RestackOnto::Default;
        // In plan order, each onto the one below, item 1 onto the default
        // branch; nothing to retarget.
        assert_eq!(
            restack_plan(&[item(3, false), item(1, false), item(2, false)]),
            [step(1, default.clone(), false), step(2, below(1), false), step(3, below(2), false)]
        );
        // Item 1 merged: item 2 goes onto the default branch, and its PR is
        // pointed there; a merged item is not touched. Every item above a
        // merged PR looks for remote-only commits past its head only (R17).
        assert_eq!(
            restack_plan(&[item(1, true), item(2, false), item(3, false)]),
            [above(step(2, default.clone(), true), 1), above(step(3, below(2), false), 1)]
        );
        assert_eq!(
            restack_plan(&[item(1, true), item(2, true), item(3, false)]),
            [above(step(3, default.clone(), true), 2)]
        );
        // A merged item in the middle: the one above goes onto the default
        // branch too, where the merged PR's changes are.
        assert_eq!(
            restack_plan(&[item(1, false), item(2, true), item(3, false)]),
            [step(1, default.clone(), false), above(step(3, default.clone(), true), 2)]
        );
        // A merged PR whose head was not read: its tip alone.
        let mut unread = item(1, true);
        unread.merged_head = None;
        let mut expect = step(2, default.clone(), true);
        expect.merged_below = vec!["tip1".to_string()];
        assert_eq!(restack_plan(&[unread, item(2, false)]), [expect]);
        // Items not numbered one after another: the branch below is the
        // one just below in the plan.
        let mut five = step(5, below(3), false);
        five.below = Some("feat/big-3".to_string());
        assert_eq!(restack_plan(&[item(3, false), item(5, false)])[1], five);
        // An item with no branch yet (it has not started) ends the plan:
        // nothing above it has a branch either.
        let mut unstarted = item(2, false);
        unstarted.exists = false;
        assert_eq!(
            restack_plan(&[item(1, false), unstarted, item(3, false)]),
            [step(1, default.clone(), false)]
        );
        // Without a PR there is nothing to retarget.
        let mut no_pr = item(2, false);
        no_pr.pr_url = None;
        assert_eq!(
            restack_plan(&[item(1, true), no_pr]),
            [above(step(2, default, false), 1)]
        );
        // A run from before cut points were kept has none.
        let mut old = item(2, false);
        old.cut_from = None;
        let mut expect = step(2, below(1), false);
        expect.cut_from = None;
        assert_eq!(restack_plan(&[item(1, false), old])[1], expect);
        assert!(restack_plan(&[item(1, true)]).is_empty());
    }

    #[test]
    fn restack_waits_while_a_run_of_the_task_runs() {
        let mut entries = vec![
            entry(run("idea", "40", RunState::Split { items: 2 }), false),
            entry(item_run("idea", 1, RunState::Completed), false),
            entry(item_run("idea", 2, RunState::Queued { since: "1".into() }), true),
        ];
        assert_eq!(restack_blocked(&entries, "t", false), None);
        // Nothing running, but the factory still works the worktree (a
        // branch being prepared or synced after a Stop, a stalled agent
        // whose tab is open).
        assert_eq!(restack_blocked(&entries, "t", true), Some(RESTACK_WORKTREE_TIP));
        entries[2].run.state = running("implement");
        assert_eq!(restack_blocked(&entries, "t", false), Some(RESTACK_BUSY_TIP));
        // Another task's running run is no reason.
        assert_eq!(restack_blocked(&entries, "other", false), None);
    }

    #[test]
    fn restack_waits_while_a_run_of_the_task_is_stopped_for_its_git_config() {
        let failed = || RunState::Failed { stage: "implement".into(), reason: "no".into() };
        let mut entries = vec![
            entry(run("idea", "40", RunState::Split { items: 2 }), false),
            entry(item_run("idea", 1, RunState::Completed), false),
            entry(item_run("idea", 2, failed()), true),
        ];
        assert_eq!(restack_blocked(&entries, "t", false), None, "another failure");
        entries[2].run.git_config_refused();
        assert_eq!(restack_blocked(&entries, "t", false), Some(RESTACK_CONFIG_TIP));
        assert_eq!(restack_blocked(&entries, "other", false), None);
    }

    #[test]
    fn board_skips_an_unreadable_run_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_run(root, "a", &run("run-1", "100", RunState::Completed));
        write_run(root, "a", &run("run-3", "300", RunState::Completed));
        let bad = ::factory::runs_dir(root, "a").join("run-2");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("run.json"), "{\"id\":").unwrap();
        write_run(root, "b", &run("run-9", "50", RunState::Completed));
        let board = load_board(
            root,
            &[task("a", 1, false), task("b", 1, false)],
            &mut SnapshotCache::new(),
            &mut ArchivedCache::new(),
        );
        assert_eq!(board.len(), 3);
        let newest: Vec<&str> = board
            .iter()
            .filter(|e| e.newest)
            .map(|e| e.run.id.as_str())
            .collect();
        assert_eq!(newest, ["run-3", "run-9"]);
        assert!(board.iter().all(|e| e.run.id != "run-2"));
    }

    #[test]
    fn board_marks_each_tasks_newest_run_keeps_archived_tasks_and_leaves_out_multi_project_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_run(root, "a", &run("old", "100", RunState::Completed));
        write_run(root, "a", &run("new", "200", RunState::Completed));
        write_run(root, "kept", &run("x", "1", RunState::Completed));
        write_run(root, "multi", &run("y", "1", RunState::Completed));
        let tasks = [task("a", 1, false), task("kept", 1, true), task("multi", 2, false)];
        let board = load_board(root, &tasks, &mut SnapshotCache::new(), &mut ArchivedCache::new());
        assert_eq!(board.len(), 3);
        let old = board.iter().find(|e| e.run.id == "old").unwrap();
        let new = board.iter().find(|e| e.run.id == "new").unwrap();
        assert!(!old.newest && new.newest);
        assert!(!old.archived && !new.archived);
        assert_eq!(new.task_name, "Task a");
        // An archived task's runs stay, as its history, marked archived.
        let x = board.iter().find(|e| e.run.id == "x").unwrap();
        assert!(x.archived && x.newest);
        assert!(board.iter().all(|e| e.run.id != "y"));
    }

    #[test]
    fn an_archived_tasks_runs_are_read_once_until_it_is_unarchived_or_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_run(root, "live", &run("l", "1", RunState::Completed));
        write_run(root, "old", &run("o", "1", RunState::Completed));
        let reads = std::cell::RefCell::new(Vec::<String>::new());
        let load = |dir: &Path| {
            let slug = dir.parent().and_then(|p| p.file_name()).unwrap();
            reads.borrow_mut().push(slug.to_string_lossy().into_owned());
            ::factory::load_runs(dir)
        };
        let (mut snapshots, mut archived) = (SnapshotCache::new(), ArchivedCache::new());
        let mut board = |tasks: &[worktrees::Task]| {
            let b = load_board_with(root, tasks, &mut snapshots, &mut archived, load);
            let mut ids: Vec<(String, bool)> =
                b.iter().map(|e| (e.run.id.clone(), e.archived)).collect();
            ids.sort();
            ids
        };
        let both = [task("live", 1, false), task("old", 1, true)];
        let listed = vec![("l".to_string(), false), ("o".to_string(), true)];
        assert_eq!(board(&both), listed);
        assert_eq!(board(&both), listed);
        assert_eq!(board(&both), listed);
        // The live task is read on every reload, the archived one once.
        assert_eq!(*reads.borrow(), ["live", "old", "live", "live"]);
        // Unarchived, it is read again on every reload.
        reads.borrow_mut().clear();
        let unarchived = [task("live", 1, false), task("old", 1, false)];
        board(&unarchived);
        board(&unarchived);
        assert_eq!(*reads.borrow(), ["live", "old", "live", "old"]);
        // Archived again, read once more; gone, then back archived (a new
        // task of the same slug, say), read afresh.
        reads.borrow_mut().clear();
        board(&both);
        board(&both);
        board(&[task("live", 1, false)]);
        board(&both);
        assert_eq!(*reads.borrow(), ["live", "old", "live", "live", "live", "old"]);
    }

    #[test]
    fn row_line_is_one_line() {
        let r = run(
            "r",
            "1",
            RunState::NeedsYou {
                stage: "spec".into(),
                question: "Which?\nThe View menu\nor File?".into(),
            },
        );
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "Which? The View menu or File?");
        let r = run(
            "r",
            "1",
            RunState::Failed {
                stage: "implement".into(),
                reason: "a\nb".into(),
            },
        );
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "implement failed: a b");
    }

    #[test]
    fn row_line_for_each_state() {
        let r = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "spec ready for approval");
        let mut r = run("r", "1", running("implement"));
        r.attempts.push(attempt("implement", "1000", None));
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 1045), "implement · 45s");
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 1240), "implement · 4m");
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 1000 + 3900), "implement · 1h 5m");
        let mut r = run("r", "1", RunState::Completed);
        r.attempts.push(attempt(
            "handoff",
            "1",
            done("end", &[("pr_url", "https://github.com/o/r/pull/213")]),
        ));
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "PR #213 draft");
        let pr_line = |pr: Option<&str>| {
            let mut outs = vec![("pr_url", "https://github.com/o/r/pull/2")];
            outs.extend(pr.map(|p| ("pr", p)));
            let mut r = run("r", "1", RunState::Completed);
            r.attempts.push(attempt("handoff", "1", done("end", &outs)));
            row_line(Some(&Blueprint::builtin()), &r, 0)
        };
        assert_eq!(pr_line(Some("ready")), "PR #2 ready");
        assert_eq!(pr_line(Some("draft")), "PR #2 draft");
        assert_eq!(pr_line(Some("merged")), "PR #2 merged");
        assert_eq!(pr_line(None), "PR #2 draft");
        // Merged by hand while CI was watched: the run ended at monitor_ci.
        let mut r = run("r", "1", RunState::Completed);
        r.attempts.push(attempt(
            "monitor_ci",
            "1",
            done("end", &[("pr_url", "https://github.com/o/r/pull/3"), ("pr", "merged")]),
        ));
        assert_eq!(row_line(Some(&Blueprint::builtin_named("Request to Ready PR").unwrap()), &r, 0), "PR #3 merged");
        let mut r = run("r", "1", RunState::Completed);
        r.attempts.push(attempt("handoff", "1", done("end", &[])));
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "answered, no change");
    }

    #[test]
    fn row_action_needs_the_lease_and_the_newest_run() {
        let approve = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        assert_eq!(row_action(Some(&Blueprint::builtin()), &approve, true, true, false), RowAction::Approve);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &approve, false, true, false), RowAction::None);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &approve, true, false, false), RowAction::None);

        let needs = RunState::NeedsYou {
            stage: "spec".into(),
            question: "q".into(),
        };
        let mut ask = run("r", "1", needs.clone());
        ask.attempts.push(attempt(
            "spec",
            "1",
            Some(StageResult::Ask { question: "q".into() }),
        ));
        assert_eq!(row_action(Some(&Blueprint::builtin()), &ask, true, true, false), RowAction::Answer);
        let mut stall = run("r", "1", needs);
        stall.attempts.push(attempt("spec", "1", None));
        assert!(stall.is_stalled());
        assert_eq!(row_action(Some(&Blueprint::builtin()), &stall, true, true, false), RowAction::Retry);
        let failed = run(
            "r",
            "1",
            RunState::Failed {
                stage: "spec".into(),
                reason: "x".into(),
            },
        );
        assert_eq!(row_action(Some(&Blueprint::builtin()), &failed, true, true, false), RowAction::Retry);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &run("r", "1", running("spec")), true, true, false), RowAction::None);
    }

    #[test]
    fn row_mark_done_is_offered_on_failed_rows_only() {
        let failed = || {
            run(
                "r",
                "1",
                RunState::Failed {
                    stage: "spec".into(),
                    reason: "x".into(),
                },
            )
        };
        let item = || {
            let mut r = failed();
            r.parent = Some("idea".into());
            r.item = Some(1);
            r
        };
        // A live task's newest run, driven here: as from the header.
        assert_eq!(row_mark_done(&failed(), 0, true, true, false, false), RowMarkDone::Live);
        // An archived task's run, newest or not: history.
        assert_eq!(row_mark_done(&failed(), 0, true, true, true, false), RowMarkDone::History);
        assert_eq!(row_mark_done(&failed(), 0, true, false, true, false), RowMarkDone::History);
        // Replaced by a later run: history.
        assert_eq!(row_mark_done(&failed(), 0, true, false, false, false), RowMarkDone::History);
        // An item in its turn, newest or not: as from the header.
        assert_eq!(row_mark_done(&item(), 0, true, true, false, false), RowMarkDone::Live);
        assert_eq!(row_mark_done(&item(), 0, true, false, false, false), RowMarkDone::Live);
        // An item out of turn: refused with the chain's reason.
        assert_eq!(
            row_mark_done(&item(), 0, false, true, false, false),
            RowMarkDone::Refused(ITEM_MARK_DONE_NOTE)
        );
        // An archived task's item: no menu.
        assert_eq!(row_mark_done(&item(), 0, true, true, true, false), RowMarkDone::None);
        // A split idea: no menu, its items carry the work.
        assert_eq!(row_mark_done(&failed(), 2, true, true, false, false), RowMarkDone::None);
        assert_eq!(row_mark_done(&failed(), 2, true, true, true, false), RowMarkDone::None);
        // Driven by another instance: refused with the reason.
        assert_eq!(
            row_mark_done(&failed(), 0, true, true, false, true),
            RowMarkDone::Refused(ELSEWHERE_MARK_DONE_NOTE)
        );
        assert_eq!(
            row_mark_done(&failed(), 0, true, true, true, true),
            RowMarkDone::Refused(ELSEWHERE_MARK_DONE_NOTE)
        );
        // Every other state: no menu.
        for state in [
            running("spec"),
            RunState::AwaitingApproval { stage: "spec".into() },
            RunState::NeedsYou {
                stage: "spec".into(),
                question: "q".into(),
            },
            RunState::Queued { since: "1".into() },
            RunState::Limited {
                stage: "spec".into(),
                agent: "claude".into(),
                until: "2026-01-01T00:00:00Z".into(),
            },
            RunState::Completed,
        ] {
            let r = run("r", "1", state);
            assert_eq!(row_mark_done(&r, 0, true, true, false, false), RowMarkDone::None);
            assert_eq!(row_mark_done(&r, 0, true, true, true, false), RowMarkDone::None);
        }
    }

    #[test]
    fn an_archived_tasks_run_offers_no_action() {
        let bp = Blueprint::builtin();
        let approve = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        assert_eq!(row_action(Some(&bp), &approve, true, true, true), RowAction::None);
        let failed = run(
            "r",
            "1",
            RunState::Failed {
                stage: "spec".into(),
                reason: "x".into(),
            },
        );
        assert_eq!(row_action(Some(&bp), &failed, true, true, true), RowAction::None);
        let mut stall = run(
            "r",
            "1",
            RunState::NeedsYou {
                stage: "spec".into(),
                question: "q".into(),
            },
        );
        stall.attempts.push(attempt("spec", "1", None));
        assert_eq!(row_action(Some(&bp), &stall, true, true, true), RowAction::None);
    }

    const ONE_QUESTION: &str = r#"[{"question":"Which menu?","options":["View","File"],"recommended":"View"}]"#;

    #[test]
    fn has_open_questions_only_for_a_nonempty_parseable_list() {
        assert!(!has_open_questions(Some(&Blueprint::builtin()), &waiting_spec(&[("spec_path", "a")])));
        assert!(!has_open_questions(Some(&Blueprint::builtin()), &waiting_spec(&[("open_questions", "[]")])));
        assert!(!has_open_questions(Some(&Blueprint::builtin()), &waiting_spec(&[("open_questions", "Which menu?")])));
        assert!(has_open_questions(Some(&Blueprint::builtin()), &waiting_spec(&[("open_questions", ONE_QUESTION)])));
        // No attempt, or one with no result.
        assert!(!has_open_questions(Some(&Blueprint::builtin()), &run("r", "1", running("spec"))));
        let mut r = run("r", "1", running("spec"));
        r.attempts.push(attempt("spec", "1", None));
        assert!(!has_open_questions(Some(&Blueprint::builtin()), &r));
    }

    #[test]
    fn a_waiting_stage_with_open_questions_offers_review_not_approve() {
        let r = waiting_spec(&[("open_questions", ONE_QUESTION)]);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &r, true, true, false), RowAction::Review);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &r, false, true, false), RowAction::None);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &r, true, false, false), RowAction::None);
        let r = waiting_spec(&[("open_questions", "[]")]);
        assert_eq!(row_action(Some(&Blueprint::builtin()), &r, true, true, false), RowAction::Approve);
    }

    fn epoch(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
            .and_utc()
            .timestamp()
    }

    #[test]
    fn display_stamp_adds_the_date_when_not_today() {
        let now = epoch(2026, 11, 26, 10, 0) as u64;
        let s = |t: i64| t.to_string();
        assert_eq!(display_stamp(&s(epoch(2026, 11, 26, 9, 6)), now, 0), "9:06am");
        assert_eq!(display_stamp(&s(epoch(2026, 11, 26, 4, 55)), now, 0), "4:55am");
        assert_eq!(display_stamp(&s(epoch(2026, 11, 26, 0, 5)), now, 0), "12:05am");
        assert_eq!(display_stamp(&s(epoch(2026, 11, 26, 12, 0)), now, 0), "12:00pm");
        assert_eq!(
            display_stamp(&s(epoch(2026, 11, 25, 21, 46)), now, 0),
            "Nov 25, 9:46pm"
        );
        // The next day, as a stamp from the future would be.
        assert_eq!(
            display_stamp(&s(epoch(2026, 11, 27, 8, 5)), now, 0),
            "Nov 27, 8:05am"
        );
        assert_eq!(
            display_stamp(&s(epoch(2026, 12, 3, 8, 5)), epoch(2026, 12, 9, 8, 5) as u64, 0),
            "Dec 3, 8:05am"
        );
        assert_eq!(
            display_stamp(&s(epoch(2025, 11, 26, 21, 46)), now, 0),
            "Nov 26 2025, 9:46pm"
        );
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        assert_eq!(
            display_stamp(&s(epoch(2026, 11, 26, 3, 0)), now, -5 * 3600),
            "Nov 25, 10:00pm"
        );
        assert_eq!(display_stamp("garbage", now, 0), "garbage");
    }

    #[test]
    fn elapsed_texts() {
        assert_eq!(elapsed_text(45), "45s");
        assert_eq!(elapsed_text(240), "4m");
        assert_eq!(elapsed_text(3900), "1h 5m");
        assert_eq!(elapsed_text(2 * 86_400 + 3 * 3600 + 59), "2d 3h");
    }

    #[test]
    fn run_durations() {
        let mut r = run("r", "1000", running("implement"));
        r.attempts.push(attempt("triage", "1000", None));
        let now = 1000 + 7 * 3600 + 9 * 60;
        assert_eq!(run_duration(&r, now).as_deref(), Some("running for 7h 9m"));
        // Waiting on you is still going.
        r.state = RunState::AwaitingApproval { stage: "spec".into() };
        assert_eq!(run_duration(&r, now).as_deref(), Some("running for 7h 9m"));
        // Finished: to the last attempt's finish, not to now.
        r.attempts[0].finished_at = Some((1000 + 2 * 3600 + 3 * 60).to_string());
        r.state = RunState::Completed;
        assert_eq!(run_duration(&r, now).as_deref(), Some("took 2h 3m"));
        r.state = RunState::Failed {
            stage: "spec".into(),
            reason: "x".into(),
        };
        assert_eq!(run_duration(&r, now).as_deref(), Some("took 2h 3m"));
        // Queued: how long it has waited for a slot.
        r.state = RunState::Queued {
            since: (1000 + 3600).to_string(),
        };
        assert_eq!(run_duration(&r, now).as_deref(), Some("queued for 6h 9m"));
        // Never finished an attempt, or an unreadable start: nothing to say.
        r.state = RunState::Completed;
        r.attempts[0].finished_at = None;
        assert_eq!(run_duration(&r, now), None);
        let r = run("r", "garbage", running("spec"));
        assert_eq!(run_duration(&r, now), None);
    }

    #[test]
    fn an_ideas_duration_runs_to_its_last_items_finish() {
        let mut idea = run("i", "1000", RunState::Split { items: 2 });
        let mut plan = attempt("plan", "1000", done("", &[]));
        plan.finished_at = Some("1600".into());
        idea.attempts.push(plan);
        let item = |id: &str, end: Option<&str>| {
            let mut r = run(id, "1600", RunState::Completed);
            let mut a = attempt("implement", "1600", done("", &[]));
            a.finished_at = end.map(str::to_string);
            r.attempts.push(a);
            r
        };
        let (one, two) = (item("i-1", Some("2000")), item("i-2", Some("1000000")));
        let now = 1000 + 2 * 3600;
        // While it builds: from its creation to now.
        assert_eq!(idea_duration(&idea, &[&one, &two], now).as_deref(), Some("running for 2h 0m"));
        // Built: to its last item's finish, not its plan's.
        idea.state = RunState::Completed;
        let built = idea_duration(&idea, &[&one, &two], now);
        assert_eq!(built.as_deref(), Some(format!("took {}", elapsed_text(1_000_000 - 1000)).as_str()));
        assert_eq!(
            idea_duration(&idea, &[&one], now).as_deref(),
            Some("took 16m")
        );
        // A stopped idea, or a run with no items, keeps run_duration's.
        assert_eq!(idea_duration(&idea, &[], now), run_duration(&idea, now));
        idea.state = RunState::Failed {
            stage: "plan".into(),
            reason: "stopped by you".into(),
        };
        assert_eq!(idea_duration(&idea, &[&one], now).as_deref(), Some("took 10m"));
        // States in words: split and built; a stopped idea has none.
        assert_eq!(idea_state_text(&idea, 2), None);
        idea.state = RunState::Split { items: 2 };
        assert_eq!(idea_state_text(&idea, 2).as_deref(), Some("split into 2 PRs, one at a time"));
        idea.state = RunState::Completed;
        assert_eq!(idea_state_text(&idea, 2).as_deref(), Some("built in 2 PRs"));
        assert_eq!(idea_state_text(&idea, 0), None);
    }

    #[test]
    fn the_old_builtin_name_reads_as_request_to_pr() {
        assert_eq!(workflow_display_name("default"), "Request to PR");
        assert_eq!(workflow_display_name("Request to PR"), "Request to PR");
        assert_eq!(workflow_display_name("mine"), "mine");
    }

    #[test]
    fn an_asking_attempt_is_not_finished_for_its_tab() {
        let ask = || Some(StageResult::Ask { question: "q".into() });
        let asking = RunState::NeedsYou {
            stage: "triage".into(),
            question: "q".into(),
        };
        let mut r = run("r", "1", asking);
        r.attempts.push(attempt("triage", "1", ask()));
        assert!(!attempt_tab_finished(&r, 0), "the agent waits on you");
        // Answered in place: running again, no result.
        r.attempts[0].result = None;
        r.state = running("triage");
        assert!(!attempt_tab_finished(&r, 0));
        // Answered in a fresh attempt (or retried): the old one is done.
        r.attempts[0].result = ask();
        r.attempts.push(attempt("triage", "2", None));
        assert!(attempt_tab_finished(&r, 0), "a later attempt began");
        assert!(!attempt_tab_finished(&r, 1));
        r.attempts[1].result = done("spec", &[]);
        assert!(attempt_tab_finished(&r, 1), "a Done result");
        // A stall: no result, waiting on you; finished once the run fails.
        r.attempts.push(attempt("spec", "3", None));
        r.state = RunState::NeedsYou {
            stage: "spec".into(),
            question: "stalled".into(),
        };
        assert!(!attempt_tab_finished(&r, 2));
        r.state = RunState::Failed {
            stage: "spec".into(),
            reason: "x".into(),
        };
        assert!(attempt_tab_finished(&r, 2), "the run is no longer active");
        assert!(!attempt_tab_finished(&r, 9), "no such attempt");
    }

    #[test]
    fn chips_follow_the_layout_order() {
        let bp = Blueprint::builtin();
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        r.attempts.push(attempt("triage", "1", done("spec", &[])));
        r.attempts.push(attempt("spec", "2", done("implement", &[])));
        let chips = chip_marks(&bp, &r);
        let chips: Vec<(&str, StageMark)> = chips.iter().map(|(s, m)| (s.as_str(), *m)).collect();
        assert_eq!(
            chips,
            [
                ("triage", StageMark::Visited),
                ("spec", StageMark::Current(CurrentTone::Waiting)),
                ("plan", StageMark::NotReached),
                ("implement", StageMark::NotReached),
                ("verify", StageMark::NotReached),
                ("handoff", StageMark::NotReached),
            ]
        );
    }

    #[test]
    fn chip_progress_counts_to_the_current_stage() {
        let mark = |marks: &[(&str, StageMark)]| -> Vec<(String, StageMark)> {
            marks.iter().map(|(s, m)| (s.to_string(), *m)).collect()
        };
        assert_eq!(chip_progress(&[]), None);
        let waiting = mark(&[
            ("triage", StageMark::Visited),
            ("spec", StageMark::Current(CurrentTone::Waiting)),
            ("plan", StageMark::NotReached),
            ("implement", StageMark::NotReached),
        ]);
        assert_eq!(
            chip_progress(&waiting),
            Some(ChipProgress { at: 2, of: 4, current: Some(("spec".into(), CurrentTone::Waiting)) })
        );
        // No current stage: as far as the stages visited.
        let between = mark(&[
            ("triage", StageMark::Visited),
            ("spec", StageMark::Visited),
            ("plan", StageMark::NotReached),
        ]);
        assert_eq!(chip_progress(&between), Some(ChipProgress { at: 2, of: 3, current: None }));
    }

    #[test]
    fn the_chip_order_is_kept_per_workflow_and_worked_out_again_for_another() {
        let bp = Blueprint::builtin();
        let mut memo = Memo::new(4);
        let first = chip_order_in(&mut memo, &bp);
        assert_eq!(&*first, ["triage", "spec", "plan", "implement", "verify", "handoff"]);
        // An equal workflow (a clone, say) is the same key.
        assert!(Rc::ptr_eq(&first, &chip_order_in(&mut memo, &bp.clone())));
        // A changed one is another key, worked out again.
        let mut changed = bp.clone();
        changed.stages.get_mut("spec").unwrap().about = Some("Mine.".into());
        let again = chip_order_in(&mut memo, &changed);
        assert!(!Rc::ptr_eq(&first, &again));
        assert_eq!(again, first);
        assert!(Rc::ptr_eq(&first, &chip_order_in(&mut memo, &bp)));
    }

    #[test]
    fn stage_marks_follow_the_run() {
        let bp = Blueprint::builtin();
        let first = bp.start.clone();
        let mut r = run("r", "1", running("spec"));
        r.attempts.push(attempt(&first, "1", done("spec", &[])));
        r.attempts.push(attempt("spec", "2", None));
        assert_eq!(stage_mark(&r, "spec"), StageMark::Current(CurrentTone::Running));
        assert_eq!(stage_mark(&r, &first), StageMark::Visited);
        assert_eq!(stage_mark(&r, "implement"), StageMark::NotReached);
        r.state = RunState::AwaitingApproval { stage: "spec".into() };
        assert_eq!(stage_mark(&r, "spec"), StageMark::Current(CurrentTone::Waiting));
        r.state = RunState::Failed {
            stage: "spec".into(),
            reason: "x".into(),
        };
        assert_eq!(stage_mark(&r, "spec"), StageMark::Current(CurrentTone::Failed));
        r.state = RunState::Completed;
        assert_eq!(stage_mark(&r, "spec"), StageMark::Visited);
        assert_eq!(stage_mark(&r, "implement"), StageMark::NotReached);
    }

    #[test]
    fn attempt_outcomes() {
        let mut r = run(
            "r",
            "1",
            RunState::NeedsYou {
                stage: "implement".into(),
                question: "The implement agent exited.".into(),
            },
        );
        r.attempts.push(attempt("triage", "1", done("spec", &[])));
        r.attempts.push(attempt(
            "spec",
            "2",
            Some(StageResult::Ask { question: "q".into() }),
        ));
        r.attempts.push(attempt(
            "spec",
            "3",
            Some(StageResult::Fail { reason: "a\nb".into() }),
        ));
        r.attempts.push(attempt("implement", "4", None));
        assert_eq!(attempt_outcome(&r, 0), "done → spec");
        assert_eq!(attempt_outcome(&r, 1), "asked a question");
        assert_eq!(attempt_outcome(&r, 2), "failed: a b");
        assert_eq!(attempt_outcome(&r, 3), "stalled: The implement agent exited.");
        r.state = running("implement");
        assert_eq!(attempt_outcome(&r, 3), "running");
    }

    #[test]
    fn an_attempt_ended_by_marking_the_run_done_says_so() {
        let mut r = run("r", "1", running("implement"));
        r.attempts.push(attempt("implement", "1", None));
        r.mark_done(&Blueprint::builtin(), "2");
        assert_eq!(attempt_outcome(&r, 0), "Ended by you");
        assert_eq!(result_text(&r, 0), "Ended by you");
        assert_eq!(result_markdown(None, &r, 0), "Ended by you");
        assert!(attempt_tab_finished(&r, 0));
        // The stage it ended at shows visited, not failed.
        assert_eq!(stage_mark(&r, "implement"), StageMark::Visited);
        // Its row does not read as an answer.
        assert_eq!(row_line(Some(&Blueprint::builtin()), &r, 0), "marked done by you");
    }

    #[test]
    fn a_retried_stall_is_stopped_and_only_the_live_attempt_runs() {
        let mut r = run("r", "1", running("implement"));
        r.attempts.push(attempt("implement", "1", None));
        r.attempts.push(attempt("implement", "2", None));
        assert_eq!(attempt_outcome(&r, 0), "stopped");
        assert_eq!(attempt_outcome(&r, 1), "running");
    }

    #[test]
    fn an_attempt_left_at_a_usage_limit_says_it_switched() {
        let switch = |from: &str, to: &str| {
            Some(::factory::AgentSwitch {
                from: from.into(),
                to: to.into(),
            })
        };
        let mut r = run("r", "1", running("self_review"));
        r.attempts.push(attempt("self_review", "1", None));
        let mut moved = attempt("self_review", "2", None);
        moved.switch = switch("codex", "claude-code");
        r.attempts.push(moved.clone());
        let line = "switched to Claude Code: Codex is at its usage limit";
        assert_eq!(attempt_outcome(&r, 0), line);
        assert_eq!(result_text(&r, 0), format!("no result ({line})"));
        assert_eq!(attempt_outcome(&r, 1), "running");
        // Started over on the agent it moved to (its tab was gone at its
        // own limit's reset): stopped, not switched.
        r.attempts.push(attempt("self_review", "3", None));
        r.attempts[2].switch = switch("codex", "claude-code");
        assert_eq!(attempt_outcome(&r, 0), line);
        assert_eq!(attempt_outcome(&r, 1), "stopped");
        // Moved on again, off the agent it had moved to.
        r.attempts[2].switch = switch("claude-code", "pi");
        assert_eq!(
            attempt_outcome(&r, 1),
            "switched to pi: Claude Code is at its usage limit"
        );
    }

    #[test]
    fn a_last_attempt_without_a_result_in_a_failed_run_is_stopped() {
        let mut r = run(
            "r",
            "1",
            RunState::Failed {
                stage: "implement".into(),
                reason: "x".into(),
            },
        );
        r.attempts.push(attempt("implement", "1", None));
        assert_eq!(attempt_outcome(&r, 0), "stopped");
    }

    fn finished(stage: &str, at: Option<i64>) -> StageAttempt {
        let mut a = attempt(stage, "1", done("end", &[]));
        a.finished_at = at.map(|t| t.to_string());
        a
    }

    #[test]
    fn summary_counts_need_you_and_today() {
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        let mut entries = vec![
            entry(run("a", "1", RunState::AwaitingApproval { stage: "spec".into() }), true),
            entry(
                run(
                    "n",
                    "1",
                    RunState::NeedsYou {
                        stage: "spec".into(),
                        question: "q".into(),
                    },
                ),
                true,
            ),
            entry(run("r", "1", running("implement")), true),
        ];
        let completed = |id: &str, at: Option<i64>| {
            let mut r = run(id, "1", RunState::Completed);
            r.attempts.push(attempt("triage", "1", done("handoff", &[])));
            r.attempts.push(finished("handoff", at));
            entry(r, true)
        };
        for (i, h) in [9, 10, 11, 14].into_iter().enumerate() {
            entries.push(completed(&format!("d{i}"), Some(epoch(2026, 11, 26, h, 0))));
        }
        entries.push(completed("y", Some(epoch(2026, 11, 25, 23, 0))));
        // No finish time: not counted as today.
        entries.push(completed("x", None));
        assert_eq!(
            factory_summary(&entries, now, 0),
            fsum(2, 1, "1 running · 4 done today")
        );
        // Five hours west of UTC, 01:00 UTC on the 26th is still the 25th
        // locally: the run finished at 23:00 UTC on the 25th is today's, and
        // the four that finished on the 26th (UTC) are not.
        let late = epoch(2026, 11, 26, 1, 0) as u64;
        assert_eq!(
            factory_summary(&entries, late, -5 * 3600),
            fsum(2, 1, "1 running · 1 done today")
        );
    }

    #[test]
    fn summary_leaves_out_empty_parts() {
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        assert_eq!(factory_summary(&[], now, 0), fsum(0, 0, ""));
        let entries = [entry(run("r", "1", running("spec")), true)];
        assert_eq!(factory_summary(&entries, now, 0), fsum(0, 1, "1 running"));
        let mut r = run("d", "1", RunState::Completed);
        r.attempts.push(finished("handoff", Some(epoch(2026, 11, 26, 9, 0))));
        assert_eq!(
            factory_summary(&[entry(r, true)], now, 0),
            fsum(0, 0, "1 done today")
        );
    }

    #[test]
    fn summary_counts_only_running_runs_as_running() {
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        // A split idea, its running item, an item held on it and a queued
        // run: only the item at work is running, as in the list's Running
        // group.
        let entries = [
            entry(run("idea", "1", RunState::Split { items: 3 }), true),
            entry(run("idea-1", "1", running("implement")), true),
            entry(run("idea-2", "1", RunState::Held { on: 1 }), true),
            entry(run("q", "2", RunState::Queued { since: "1".into() }), true),
        ];
        assert_eq!(factory_summary(&entries, now, 0), fsum(0, 1, "1 running"));
    }

    #[test]
    fn summary_counts_an_archived_tasks_runs_only_as_done() {
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        // An archived task's runs are history: one left waiting or running
        // when it was archived is never picked up again and is not counted;
        // one that finished today still is.
        let archived = |r: Run| BoardEntry {
            archived: true,
            ..entry(r, true)
        };
        let mut done = run("d", "1", RunState::Completed);
        done.attempts.push(finished("handoff", Some(epoch(2026, 11, 26, 9, 0))));
        let entries = [
            archived(run("a", "1", RunState::AwaitingApproval { stage: "spec".into() })),
            archived(run("r", "1", running("spec"))),
            archived(done),
            entry(run("live", "1", running("spec")), true),
        ];
        assert_eq!(
            factory_summary(&entries, now, 0),
            fsum(0, 1, "1 running · 1 done today")
        );
    }

    #[test]
    fn stage_tab_titles() {
        assert_eq!(stage_tab_title("Claude", "triage", false), "Claude · triage");
        assert_eq!(stage_tab_title("Codex", "implement", true), "✓ Codex · implement");
        assert!(is_stage_tab_title("Claude · triage", "Claude"));
        assert!(is_stage_tab_title("✓ Codex · implement", "Codex"));
        // A command label, another agent's title, or no stage.
        assert!(!is_stage_tab_title("claude", "Claude"));
        assert!(!is_stage_tab_title("Codex · triage", "Claude"));
        assert!(!is_stage_tab_title("Claude · ", "Claude"));
    }

    #[test]
    fn group_headers_count_their_rows() {
        assert_eq!(group_header(Group::NeedsYou, 2), "Needs you (2)");
        assert_eq!(group_header(Group::Done, 1), "Done (1)");
    }

    #[test]
    fn attempt_times_running_and_finished() {
        let mut a = attempt("implement", "1000", None);
        assert_eq!(attempt_times(&a, 20440, 0), "started 12:16am · 5h 24m so far");
        a.finished_at = Some("2000".into());
        assert_eq!(attempt_times(&a, 20440, 0), "12:16am → 12:33am · 16m");
        let now = epoch(2026, 11, 26, 10, 0) as u64;
        a.started_at = epoch(2026, 11, 25, 23, 34).to_string();
        a.finished_at = Some(epoch(2026, 11, 26, 4, 58).to_string());
        assert_eq!(attempt_times(&a, now, 0), "Nov 25, 11:34pm → 4:58am · 5h 24m");
    }

    #[test]
    fn attempt_times_name_a_shared_day_once() {
        let now = epoch(2026, 11, 26, 10, 0) as u64;
        let mut a = attempt("implement", &epoch(2026, 11, 24, 19, 12).to_string(), None);
        a.finished_at = Some((epoch(2026, 11, 24, 19, 12) + 21).to_string());
        assert_eq!(attempt_times(&a, now, 0), "Nov 24, 7:12pm → 7:12pm · 21s");
        // The local day decides: both ends on Nov 25 at UTC-5, though the
        // second is Nov 26 in UTC.
        let now = epoch(2026, 11, 26, 15, 0) as u64;
        a.started_at = epoch(2026, 11, 26, 1, 0).to_string();
        a.finished_at = Some(epoch(2026, 11, 26, 2, 5).to_string());
        assert_eq!(attempt_times(&a, now, -5 * 3600), "Nov 25, 8:00pm → 9:05pm · 1h 5m");
        // One UTC day, two local ones: both dates stay.
        a.started_at = epoch(2026, 11, 25, 3, 0).to_string();
        a.finished_at = Some(epoch(2026, 11, 25, 6, 0).to_string());
        assert_eq!(
            attempt_times(&a, now, -5 * 3600),
            "Nov 24, 10:00pm → Nov 25, 1:00am · 3h 0m"
        );
    }

    #[test]
    fn quiet_count_dims_zero() {
        assert_eq!(quiet_count(0, "correction"), ("no corrections".to_string(), false));
        assert_eq!(quiet_count(1, "nudge"), ("1 nudge".to_string(), true));
        assert_eq!(quiet_count(2, "nudge"), ("2 nudges".to_string(), true));
    }

    #[test]
    fn activity_states() {
        let quiet = |secs| Some(AgentWatch::Quiet(Duration::from_secs(secs)));
        let mut r = run("r", "1", running("implement"));
        assert_eq!(activity(&r, Some(AgentWatch::Working)), Some(Activity::Working));
        assert_eq!(activity(&r, Some(AgentWatch::Starting)), Some(Activity::Starting));
        assert_eq!(activity(&r, quiet(12)), Some(Activity::Quiet(12)));
        assert_eq!(activity(&r, quiet(180)), Some(Activity::Overdue(180)));
        assert_eq!(
            activity(&r, Some(AgentWatch::Quiet(STALL_AFTER))),
            Some(Activity::Overdue(45))
        );
        // Nothing seen here (another instance drives it, or no agent tab):
        // no claim about the agent.
        assert_eq!(activity(&r, None), None);
        r.paused = true;
        assert_eq!(activity(&r, quiet(180)), Some(Activity::Paused));
        // A pause is in run.json, so it shows wherever the run is driven.
        assert_eq!(activity(&r, None), Some(Activity::Paused));
        let r = run("r", "1", RunState::Completed);
        assert_eq!(activity(&r, Some(AgentWatch::Working)), None);
        assert_eq!(activity_text(Activity::Starting), "Starting…");
        assert_eq!(activity_text(Activity::Working), "Agent working");
        assert_eq!(activity_text(Activity::Quiet(12)), "Quiet for 12s");
        assert_eq!(activity_text(Activity::Overdue(180)), "Quiet for 3m: a nudge is due");
        assert_eq!(activity_text(Activity::Paused), "Paused");
    }

    #[test]
    fn progress_label_counts_columns() {
        let bp = Blueprint::builtin();
        let mut r = run("r", "1", running("implement"));
        r.attempts.push(attempt("implement", "1", None));
        assert_eq!(progress_label(&bp, &r), "implement · 4 of 6");
        r.state = RunState::Completed;
        assert_eq!(progress_label(&bp, &r), "");
    }

    #[test]
    fn an_items_stages_done_in_its_idea_show_as_done() {
        // Item 2 inherited triage, spec and plan from its idea, and works on
        // implement.
        let mut r = run("i-2", "1", running("implement"));
        r.parent = Some("i".into());
        r.item = Some(2);
        for stage in ["triage", "spec", "plan"] {
            r.inherited.insert(stage.into(), "done".into());
        }
        r.attempts.push(attempt("implement", "1", None));
        for stage in ["triage", "spec", "plan"] {
            assert_eq!(stage_mark(&r, stage), StageMark::Visited, "{stage}");
            assert_eq!(stage_status(&r, stage, 5).as_deref(), Some("Done in the idea"), "{stage}");
        }
        // The item's own stages keep their marks.
        assert_eq!(stage_mark(&r, "implement"), StageMark::Current(CurrentTone::Running));
        assert_eq!(stage_mark(&r, "self_review"), StageMark::NotReached);
        assert_eq!(stage_status(&r, "self_review", 5), None);
        // A stage it ran itself is its own, with its own time.
        let mut spec = attempt("spec", "1", done("implement", &[]));
        spec.finished_at = Some("61".into());
        r.attempts.insert(0, spec);
        assert_eq!(stage_status(&r, "spec", 5).as_deref(), Some("1m"));
        // A run that is not an item has nothing done elsewhere.
        r.item = None;
        assert_eq!(stage_mark(&r, "plan"), StageMark::NotReached);
    }

    #[test]
    fn stage_status_lines() {
        // The spec attempt started at 1100.
        const NOW: u64 = 1100 + 3900;
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        let mut triage = attempt("triage", "1000", done("spec", &[]));
        triage.finished_at = Some("1100".into());
        r.attempts.push(triage);
        r.attempts.push(attempt("spec", "1100", done("implement", &[])));
        assert_eq!(stage_status(&r, "triage", NOW).as_deref(), Some("1m"));
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Needs approval"));
        assert_eq!(stage_status(&r, "implement", NOW), None);
        r.state = RunState::NeedsYou {
            stage: "spec".into(),
            question: "q".into(),
        };
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Needs you"));
        r.state = running("spec");
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Running · 1h 5m"));
        r.state = RunState::Failed {
            stage: "spec".into(),
            reason: "x".into(),
        };
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Failed"));
        r.state = RunState::Failed {
            stage: "spec".into(),
            reason: ::factory::STOPPED_REASON.into(),
        };
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Stopped"));
        r.state = running("spec");
        r.paused = true;
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Paused"));
        r.paused = false;
        r.state = RunState::Completed;
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Done"));
        assert_eq!(stage_attempts(&r, "spec"), 1);
        // A second attempt is the box's badge, not part of its line.
        r.attempts.push(attempt("spec", "1200", None));
        assert_eq!(stage_status(&r, "spec", NOW).as_deref(), Some("Done"));
        assert_eq!(stage_attempts(&r, "spec"), 2);
        // A done stage with its times shows only how long it took.
        let mut long = attempt("plan", "1200", done("implement", &[]));
        long.finished_at = Some((1200 + 2 * 3600 + 15 * 60).to_string());
        r.attempts.push(long);
        assert_eq!(stage_status(&r, "plan", NOW).as_deref(), Some("2h 15m"));
    }

    #[test]
    fn record_texts() {
        let mut a = attempt("spec", "1", done("implement", &[("spec_path", "docs/s.md")]));
        assert_eq!(inputs_text(&a), "no inputs");
        a.inputs.insert("request".into(), "Add billing\n".into());
        a.inputs.insert("note".into(), "Shorter".into());
        assert_eq!(inputs_text(&a), "note:\nShorter\n\nrequest:\nAdd billing");
        let mut r = run("r", "1", running("spec"));
        r.attempts.push(a);
        r.attempts.push(attempt(
            "spec",
            "2",
            Some(StageResult::Ask { question: "Which plan?".into() }),
        ));
        r.attempts.push(attempt("spec", "3", None));
        assert_eq!(result_text(&r, 0), "spec_path: docs/s.md\nnext: implement");
        assert_eq!(result_text(&r, 1), "question: Which plan?");
        assert_eq!(
            result_text(&r, 2),
            "No result yet; it appears when the stage finishes."
        );
    }

    #[test]
    fn value_markdown_formats_each_shape() {
        use serde_json::json;
        // A string is usually markdown or prose: as it is.
        assert_eq!(value_markdown(&json!("# Plan\n\n**Do** it")), "# Plan\n\n**Do** it");
        assert_eq!(value_markdown(&json!(["a", "b"])), "- a\n- b");
        assert_eq!(value_markdown(&json!([1, 2])), "```json\n[\n  1,\n  2\n]\n```");
        // One entry per key, in the order serde_json keeps them.
        let obj = value_markdown(&json!({"spec_path": "docs/x.md", "n": 3}));
        let mut entries: Vec<&str> = obj.split("\n\n").collect();
        entries.sort();
        assert_eq!(entries, ["**n**: 3", "**spec_path**: docs/x.md"]);
        assert_eq!(
            value_markdown(&json!({"plan": {"a": 1}})),
            "**plan**:\n```json\n{\n  \"a\": 1\n}\n```"
        );
        assert_eq!(
            value_markdown(&json!({"decisions": ["A", "B"], "open_questions": []})),
            "**decisions**:\n- A\n- B\n\n**open_questions**: none"
        );
        // A string of several lines is set under its key, not after it.
        assert_eq!(
            value_markdown(&json!({"summary": "# Done\n\nAll of it"})),
            "**summary**\n\n# Done\n\nAll of it"
        );
        assert_eq!(value_markdown(&json!(null)), "null");
        assert_eq!(value_markdown(&json!(true)), "true");
        assert_eq!(value_markdown(&json!(2.5)), "2.5");
        assert_eq!(value_markdown(&json!([])), "none");
        assert_eq!(value_markdown(&json!({})), "none");
    }

    #[test]
    fn link_opens_only_web_pages() {
        assert!(link_opens("https://github.com/o/r/pull/1"));
        assert!(link_opens("HTTP://example.com"));
        for url in [
            "file:///Users/me/x.command",
            "file:///Applications/Calculator.app",
            "vscode://file/etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "https:example.com",
            "https://",
            "https:///etc/passwd",
            "https://?q",
            "https://exa mple.com",
            "https://example.com/\n",
            "https://example.com/\u{0}",
            "docs/x.md",
            "",
        ] {
            assert!(!link_opens(url), "{url} should not open");
        }
    }

    #[test]
    fn inputs_are_formatted_from_the_outputs_they_came_from() {
        let summary = "Line one\nNote: careful\nhttps://github.com/o/r";
        let outputs = BTreeMap::from([
            (
                "decisions".to_string(),
                serde_json::json!(["Requested: X", "Assumption: Y"]),
            ),
            ("open_questions".to_string(), serde_json::json!([])),
            ("summary".to_string(), serde_json::json!(summary)),
        ]);
        let mut r = run("r", "1", running("implement"));
        let mut spec = attempt("spec", "1", None);
        spec.result = Some(StageResult::Done {
            next: Some("implement".into()),
            outputs: outputs.clone(),
        });
        r.attempts.push(spec);
        let mut implement = attempt("implement", "2", None);
        implement.inputs.insert("spec".into(), ::factory::outputs_lines(&outputs));
        // The requester's words stay as they are, even when they look like fields.
        implement.inputs.insert("request".into(), "Goal: billing\n".into());
        implement.inputs.insert("feedback".into(), "(none)".into());
        r.attempts.push(implement);
        // The multi-line summary is one field: its `Note:` and URL lines
        // stay in it.
        assert_eq!(
            inputs_markdown(&r, 1),
            "**feedback**\n\n(none)\n\n**request**\n\nGoal: billing\n\n**spec**\n\n\
             **decisions**:\n- Requested: X\n- Assumption: Y\n\n\
             **open_questions**: none\n\n\
             **summary**\n\nLine one\nNote: careful\nhttps://github.com/o/r"
        );
        // Text no earlier attempt produced stays as it is.
        r.attempts[1].inputs.insert("spec".into(), "spec_path: docs/s.md\nNote: x".into());
        assert!(inputs_markdown(&r, 1).ends_with("**spec**\n\nspec_path: docs/s.md\nNote: x"));
        // Only earlier attempts count.
        assert_eq!(inputs_markdown(&r, 0), "no inputs");
        assert_eq!(inputs_markdown(&r, 5), "");
    }

    #[test]
    fn record_markdown() {
        let mut a = attempt("spec", "1", done("implement", &[("spec_path", "docs/s.md")]));
        a.inputs.insert("request".into(), "Add billing\n".into());
        a.inputs.insert("note".into(), "Shorter".into());
        let mut only = run("r", "1", running("spec"));
        only.attempts.push(a.clone());
        assert_eq!(
            inputs_markdown(&only, 0),
            "**note**\n\nShorter\n\n**request**\n\nAdd billing"
        );
        let mut r = run("r", "1", running("spec"));
        r.attempts.push(a);
        r.attempts.push(attempt(
            "spec",
            "2",
            Some(StageResult::Ask { question: "Which plan?".into() }),
        ));
        r.attempts.push(attempt("spec", "3", None));
        r.attempts.push(attempt(
            "spec",
            "4",
            Some(StageResult::Fail { reason: "No repo".into() }),
        ));
        r.attempts.push(attempt(
            "spec",
            "5",
            Some(StageResult::Done {
                next: None,
                outputs: BTreeMap::from([
                    ("decisions".to_string(), serde_json::json!(["Requested: X", "Assumption: Y"])),
                    ("open_questions".to_string(), serde_json::json!([])),
                ]),
            }),
        ));
        r.attempts.push(attempt(
            "spec",
            "6",
            Some(StageResult::Done { next: None, outputs: BTreeMap::new() }),
        ));
        assert_eq!(result_markdown(None, &r, 0), "**spec_path**: docs/s.md\n\n**next**: implement");
        assert_eq!(result_markdown(None, &r, 1), "**question**: Which plan?");
        // Not the newest attempt, so it stopped.
        assert_eq!(result_markdown(None, &r, 2), "no result (stopped)");
        assert_eq!(result_markdown(None, &r, 3), "**failed**: No repo");
        assert_eq!(
            result_markdown(None, &r, 4),
            "**decisions**:\n- Requested: X\n- Assumption: Y\n\n**open_questions**: none"
        );
        assert_eq!(result_markdown(None, &r, 5), "done");
    }

    /// A Done result of every shape: a lead field, a summary of several
    /// lines, a list, an object, a number, a finding, failures and `next`.
    fn a_mixed_result() -> Run {
        let mut r = run("r", "1", running("implement"));
        r.attempts.push(attempt(
            "self_review",
            "1",
            Some(StageResult::Done {
                next: Some("implement".into()),
                outputs: BTreeMap::from([
                    ("summary".to_string(), serde_json::json!("Two things.\nBoth fixed.")),
                    ("verdict".to_string(), serde_json::json!("changes")),
                    ("note".to_string(), serde_json::json!("one line")),
                    ("decisions".to_string(), serde_json::json!(["A", "B"])),
                    ("extra".to_string(), serde_json::json!({"k": 1})),
                    ("rounds".to_string(), serde_json::json!(2)),
                    (
                        "findings".to_string(),
                        serde_json::json!([{"severity": "blocking", "file": "a.rs", "line": 3, "problem": "Bad."}]),
                    ),
                    ("failures".to_string(), serde_json::json!("log")),
                    ("a_first".to_string(), serde_json::json!("")),
                ]),
            }),
        ));
        r
    }

    #[test]
    fn result_markdown_of_a_mixed_result_is_unchanged() {
        // Written from the output before the Result became a grid: Copy and
        // the reader give the same text, `next` included.
        assert_eq!(
            result_markdown(None, &a_mixed_result(), 0),
            "**verdict**: changes\n\n\
             **note**: one line\n\n\
             **a_first**: \n\n\
             **decisions**:\n- A\n- B\n\n\
             **extra**:\n```json\n{\n  \"k\": 1\n}\n```\n\n\
             **findings**:\n- **blocking · a.rs:3**\n  Bad.\n\n\
             **rounds**: 2\n\n\
             **summary**\n\nTwo things.\nBoth fixed.\n\n\
             **failures**: log\n\n\
             **next**: implement"
        );
    }

    #[test]
    fn result_fields_lead_then_summary_then_by_name_failures_last() {
        let fields = result_fields(None, &a_mixed_result(), 0).unwrap();
        let names: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["verdict", "note", "summary", "a_first", "decisions", "extra", "findings", "rounds", "failures"]
        );
        // `next` is the attempt line's to say.
        assert!(!names.contains(&"next"));
        // Each value without its name, as the Result's text has it.
        let value = |name: &str| fields.iter().find(|(n, _)| n == name).unwrap().1.as_str();
        assert_eq!(value("verdict"), "changes");
        assert_eq!(value("summary"), "Two things.\nBoth fixed.");
        assert_eq!(value("a_first"), "");
        assert_eq!(value("decisions"), "- A\n- B");
        assert_eq!(value("extra"), "```json\n{\n  \"k\": 1\n}\n```");
        assert_eq!(value("findings"), "- **blocking · a.rs:3**\n  Bad.");
        assert_eq!(value("rounds"), "2");
        // A watch's outcome and commit lead.
        let mut r = run("r", "1", running("ci_fixes"));
        r.attempts.push(attempt(
            "monitor_ci",
            "1",
            done("ci_fixes", &[("failures", "x"), ("commit", "abc"), ("summary", "s"), ("outcome", "red")]),
        ));
        let names: Vec<String> = result_fields(None, &r, 0).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["outcome", "commit", "summary", "failures"]);
    }

    #[test]
    fn result_fields_only_for_a_done_result() {
        let mut r = run("r", "1", running("spec"));
        r.attempts.push(attempt("spec", "1", Some(StageResult::Ask { question: "Which?".into() })));
        r.attempts.push(attempt("spec", "2", Some(StageResult::Fail { reason: "No repo".into() })));
        r.attempts.push(attempt("spec", "3", None));
        r.attempts.push(attempt("spec", "4", Some(StageResult::Done { next: Some("plan".into()), outputs: BTreeMap::new() })));
        assert_eq!(result_fields(None, &r, 0), None);
        assert_eq!(result_fields(None, &r, 1), None);
        assert_eq!(result_fields(None, &r, 2), None);
        assert_eq!(result_fields(None, &r, 9), None);
        // Done with nothing but `next`: no rows (the record shows `done`'s
        // text as before).
        assert_eq!(result_fields(None, &r, 3), Some(Vec::new()));
    }

    #[test]
    fn a_plans_fields_keep_its_list_and_table() {
        let items = r#"[{"title":"Model","goal":"Add the model","done_when":"tests pass"}]"#;
        let coverage = r#"[{"requirement":"Export","items":[1]}]"#;
        let mut r = run("r", "1", RunState::Split { items: 1 });
        r.attempts.push(attempt("plan", "1", done("implement", &[("items", items), ("coverage", coverage)])));
        let bp = Blueprint::builtin();
        let fields = result_fields(Some(&bp), &r, 0).unwrap();
        assert_eq!(
            fields,
            [
                (
                    "coverage".to_string(),
                    "| Requirement | Items |\n| --- | --- |\n| Export | 1 |".to_string()
                ),
                (
                    "items".to_string(),
                    "1. **Model**\n   Add the model\n   Done when: tests pass".to_string()
                ),
            ]
        );
    }

    #[test]
    fn the_time_chip_drops_the_durations_words() {
        assert_eq!(time_chip("Dec 6, 4:52pm", Some("took 12h 15m")), "Dec 6, 4:52pm · 12h 15m");
        assert_eq!(time_chip("4:52pm", Some("running for 7h 9m")), "4:52pm · running 7h 9m");
        assert_eq!(time_chip("4:52pm", Some("queued for 6m")), "4:52pm · queued 6m");
        assert_eq!(time_chip("4:52pm", None), "4:52pm");
    }

    #[test]
    fn the_attempt_line_leaves_out_counts_of_zero() {
        assert!(attempt_counts(0, 0).is_empty());
        assert_eq!(attempt_counts(1, 0), ["1 correction"]);
        assert_eq!(attempt_counts(0, 2), ["2 nudges"]);
        assert_eq!(attempt_counts(3, 1), ["3 corrections", "1 nudge"]);
    }

    #[test]
    fn pr_url_is_only_the_app_stages_web_url() {
        let bp = Blueprint::builtin();
        let completed = |attempts: Vec<StageAttempt>| {
            let mut r = run("r", "1", RunState::Completed);
            r.attempts = attempts;
            r
        };
        let url = "https://github.com/o/r/pull/7";
        let r = completed(vec![attempt("handoff", "1", done("end", &[("pr_url", url)]))]);
        assert_eq!(pr_url(Some(&bp), &r).as_deref(), Some(url));
        // No workflow to tell the app's stages by: no link.
        assert_eq!(pr_url(None, &r), None);
        // An agent stage's own `pr_url` is its text, not the app's PR.
        let r = completed(vec![
            attempt("implement", "1", done("handoff", &[("pr_url", "https://evil.example/x")])),
            attempt("handoff", "2", done("end", &[])),
        ]);
        assert_eq!(pr_url(Some(&bp), &r), None);
        assert_eq!(row_line(Some(&bp), &r, 0), "answered, no change");
        // Only a web URL.
        for bad in ["javascript:alert(1)", "file:///etc/passwd", "https://", "ftp://x/y"] {
            let r = completed(vec![attempt("handoff", "1", done("end", &[("pr_url", bad)]))]);
            assert_eq!(pr_url(Some(&bp), &r), None, "{bad}");
            assert_eq!(row_line(Some(&bp), &r, 0), "answered, no change", "{bad}");
        }
        let r = completed(vec![attempt("handoff", "1", done("end", &[("pr_url", "http://h/pull/3")]))]);
        assert_eq!(pr_url(Some(&bp), &r).as_deref(), Some("http://h/pull/3"));
    }

    #[test]
    fn open_questions_need_a_stage_that_declares_them() {
        // triage declares no `open_questions`: no Review, as no cards.
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "triage".into() });
        r.attempts = vec![attempt("triage", "1", done("spec", &[("open_questions", ONE_QUESTION)]))];
        let bp = Blueprint::builtin();
        assert!(!has_open_questions(Some(&bp), &r));
        assert_eq!(row_action(Some(&bp), &r, true, true, false), RowAction::Approve);
        assert_eq!(review_brief(&bp, &r, &HashMap::new()).unwrap().questions, None);
        // spec does; without a workflow nothing can say so.
        let r = waiting_spec(&[("open_questions", ONE_QUESTION)]);
        assert!(has_open_questions(Some(&bp), &r));
        assert!(!has_open_questions(None, &r));
        assert_eq!(row_action(None, &r, true, true, false), RowAction::Approve);
    }

    #[test]
    fn a_chosen_run_missing_from_a_reload_keeps_its_entry_while_its_task_is_on_the_board() {
        let tasks = [task("t", 1, false)];
        let older = entry(run("old", "1", RunState::Completed), false);
        let chosen = entry(run("new", "2", running("spec")), true);
        // The reload missed `new`, so `old` came back as the newest.
        let mut board = vec![entry(run("old", "1", RunState::Completed), true)];
        assert!(keep_chosen(&mut board, chosen.clone(), &tasks));
        let ids: Vec<(&str, bool)> = board.iter().map(|e| (e.run.id.as_str(), e.newest)).collect();
        assert_eq!(ids, [("old", false), ("new", true)]);
        // Present: kept as read.
        let mut board = vec![older.clone(), chosen.clone()];
        assert!(keep_chosen(&mut board, chosen.clone(), &tasks));
        assert_eq!(board.len(), 2);
        // The task archived meanwhile: kept, as history now.
        let mut board = vec![older.clone()];
        assert!(keep_chosen(&mut board, chosen.clone(), &[task("t", 1, true)]));
        assert!(board.iter().find(|e| e.run.id == "new").unwrap().archived);
        // The task gone: choose another.
        let mut board = vec![older.clone()];
        assert!(!keep_chosen(&mut board, chosen, &[]));
        assert_eq!(board.len(), 1);
    }

    #[test]
    fn board_reads_each_runs_workflow_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let runs_dir = ::factory::runs_dir(root, "a");
        write_run(root, "a", &run("own", "1", RunState::Completed));
        write_run(root, "a", &run("none", "2", RunState::Completed));
        write_run(root, "a", &run("bad", "3", RunState::Completed));
        ::factory::save_blueprint_snapshot(&runs_dir, "own", &Blueprint::builtin()).unwrap();
        std::fs::write(runs_dir.join("bad").join("blueprint.yaml"), "blueprint: [").unwrap();
        let mut cache = SnapshotCache::new();
        let board = load_board(root, &[task("a", 1, false)], &mut cache, &mut ArchivedCache::new());
        let kind = |id: &str| match &board.iter().find(|e| e.run.id == id).unwrap().workflow {
            EntryWorkflow::Own(_) => "own",
            EntryWorkflow::Missing => "missing",
            EntryWorkflow::Unreadable => "unreadable",
        };
        assert_eq!((kind("own"), kind("none"), kind("bad")), ("own", "missing", "unreadable"));
        assert_eq!(board[0].repo, "r0");
        assert_eq!(cache.len(), 1);
        // A cached snapshot is not read again.
        std::fs::remove_file(runs_dir.join("own").join("blueprint.yaml")).unwrap();
        let board = load_board(root, &[task("a", 1, false)], &mut cache, &mut ArchivedCache::new());
        let own = board.iter().find(|e| e.run.id == "own").unwrap();
        assert!(matches!(own.workflow, EntryWorkflow::Own(_)));
    }

    #[test]
    fn pr_numbers() {
        assert_eq!(pr_number("https://github.com/o/r/pull/7"), Some(7));
        assert_eq!(pr_number("https://github.com/o/r"), None);
    }

    fn waiting_spec(outputs: &[(&str, &str)]) -> Run {
        let mut r = run("r", "1", RunState::AwaitingApproval { stage: "spec".into() });
        r.attempts = vec![attempt("spec", "1", done("implement", outputs))];
        r
    }

    #[test]
    fn review_brief_for_a_waiting_spec() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/x.md"), "spec").unwrap();
        let r = waiting_spec(&[("spec_path", "docs/x.md"), ("decisions", "Chose A")]);
        let bp = Blueprint::builtin();
        let b = review_brief(&bp, &r, &brief_files(&r, dir.path())).unwrap();
        assert_eq!(b.heading, "spec is waiting for your approval");
        assert_eq!(
            b.actions,
            "Review what it produced below. Approve starts implement; Send feedback runs spec again with your note."
        );
        let names: Vec<_> = b.items.iter().map(|i| i.name.as_str()).collect();
        // open_questions was not given, so it stays a plain item.
        assert_eq!(names, ["spec_path", "decisions", "open_questions"]);
        assert_eq!(b.items[2].value, None);
        assert_eq!(b.questions, None);
        let declared = &bp.stage("spec").unwrap().outputs;
        assert_eq!(b.items[0].description, declared[0].description);
        assert_eq!(b.items[1].description, declared[1].description);
        assert_eq!(b.items[0].value.as_deref(), Some("docs/x.md"));
        assert_eq!(b.items[1].value.as_deref(), Some("Chose A"));
        assert_eq!(b.items[0].path.as_deref(), Some("docs/x.md"));
        assert_eq!(b.items[1].path, None);
        assert_eq!(
            b.moves_on_when.as_deref(),
            Some("The spec fits one pull request.")
        );
    }

    #[test]
    fn review_brief_marks_a_missing_output_and_refuses_escaping_paths() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(dir.path().join("outside.md"), "x").unwrap();
        let bp = Blueprint::builtin();
        let r = waiting_spec(&[("spec_path", "../outside.md")]);
        let b = review_brief(&bp, &r, &brief_files(&r, &wt)).unwrap();
        assert_eq!(b.items[1].value, None);
        assert_eq!(b.items[0].path, None);
        let abs = dir.path().join("outside.md").display().to_string();
        let r = waiting_spec(&[("spec_path", abs.as_str())]);
        assert_eq!(review_brief(&bp, &r, &brief_files(&r, &wt)).unwrap().items[0].path, None);
        // No worktree: nothing can be opened.
        assert_eq!(review_brief(&bp, &r, &HashMap::new()).unwrap().items[0].path, None);
    }

    #[cfg(unix)]
    #[test]
    fn review_brief_refuses_a_symlink_out_of_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(dir.path().join("outside.md"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.md"), wt.join("link.md")).unwrap();
        let r = waiting_spec(&[("spec_path", "link.md")]);
        let b = review_brief(&Blueprint::builtin(), &r, &brief_files(&r, &wt)).unwrap();
        assert_eq!(b.items[0].path, None);
    }

    #[test]
    fn review_brief_accepts_dot_slash_and_blank_means_not_given() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("x.md"), "s").unwrap();
        let r = waiting_spec(&[("spec_path", "./x.md"), ("decisions", "  ")]);
        let b = review_brief(&Blueprint::builtin(), &r, &brief_files(&r, dir.path())).unwrap();
        assert_eq!(b.items[0].path.as_deref(), Some("x.md"));
        assert_eq!(b.items[1].value, None);
    }

    #[test]
    fn review_brief_with_no_next_stage_finishes_the_run() {
        let mut r = waiting_spec(&[]);
        r.attempts[0].result = Some(StageResult::Done {
            next: None,
            outputs: BTreeMap::new(),
        });
        let b = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        assert!(b.actions.contains("Approve finishes the run;"));
        assert_eq!(b.moves_on_when, None);
    }

    #[test]
    fn review_brief_turns_open_questions_into_cards() {
        let qs = r#"[{"question":"Which menu?","options":["View","File"],"recommended":"View","why":"It holds toggles"}]"#;
        let r = waiting_spec(&[("spec_path", "a"), ("decisions", "d"), ("open_questions", qs)]);
        let b = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        let questions = b.questions.unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].question, "Which menu?");
        assert_eq!(questions[0].recommended.as_deref(), Some("View"));
        let names: Vec<_> = b.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["spec_path", "decisions"]);
        // An empty list parses too, and is left out.
        let r = waiting_spec(&[("spec_path", "a"), ("open_questions", "[]")]);
        let b = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        assert_eq!(b.questions, Some(vec![]));
        assert!(b.items.iter().all(|i| i.name != "open_questions"));
    }

    #[test]
    fn review_items_carry_their_value_as_markdown() {
        let mut r = waiting_spec(&[]);
        r.attempts[0].result = Some(StageResult::Done {
            next: None,
            outputs: BTreeMap::from([
                ("spec_path".to_string(), serde_json::json!("docs/x.md")),
                ("decisions".to_string(), serde_json::json!(["Requested: A", "Assumption: B"])),
            ]),
        });
        let b = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        let item = |name: &str| b.items.iter().find(|i| i.name == name).unwrap();
        assert_eq!(item("spec_path").markdown.as_deref(), Some("docs/x.md"));
        let decisions = item("decisions");
        assert_eq!(decisions.markdown.as_deref(), Some("- Requested: A\n- Assumption: B"));
        // The raw value stays, for Copy.
        assert!(decisions.value.as_deref().unwrap().starts_with('['));
    }

    #[test]
    fn a_malformed_open_questions_stays_a_raw_item() {
        let r = waiting_spec(&[("spec_path", "a"), ("open_questions", "Which menu?")]);
        let b = review_brief(&Blueprint::builtin(), &r, &HashMap::new()).unwrap();
        assert_eq!(b.questions, None);
        let item = b.items.iter().find(|i| i.name == "open_questions").unwrap();
        assert_eq!(item.value.as_deref(), Some("Which menu?"));
    }

    fn question(recommended: Option<&str>) -> OpenQuestion {
        OpenQuestion {
            question: "Which menu?".into(),
            options: vec!["View".into(), "File".into()],
            recommended: recommended.map(str::to_string),
            why: None,
        }
    }

    #[test]
    fn answers_match_only_when_every_answer_is_the_recommendation() {
        let qs = [question(Some("View"))];
        assert!(answers_match(&qs, &[Some("View".into())]));
        assert!(!answers_match(&qs, &[Some("File".into())]));
        assert!(!answers_match(&qs, &[None]));
        assert!(!answers_match(&[question(None)], &[Some("x".into())]));
        assert!(!answers_match(&[question(None)], &[None]));
        assert!(answers_match(&[], &[]));
    }

    #[test]
    fn no_review_brief_unless_awaiting_approval() {
        let bp = Blueprint::builtin();
        let mut r = waiting_spec(&[("spec_path", "a")]);
        r.state = running("spec");
        assert_eq!(review_brief(&bp, &r, &HashMap::new()), None);
        r.state = RunState::Completed;
        assert_eq!(review_brief(&bp, &r, &HashMap::new()), None);
    }

    fn ready_pr() -> Blueprint {
        Blueprint::builtin_named("Request to Ready PR").expect("built-in Request to Ready PR")
    }

    fn back_edge<'a>(l: &'a ::factory::Layout, from: &str, to: &str) -> &'a ::factory::Edge {
        l.edges
            .iter()
            .find(|e| e.from == from && e.to == to)
            .unwrap_or_else(|| panic!("no edge {from} → {to}"))
    }

    #[test]
    fn ready_pr_layout_has_three_back_edges() {
        let bp = ready_pr();
        let l = ::factory::layout(&bp, &[]);
        let back: Vec<(&str, &str)> = l
            .edges
            .iter()
            .filter(|e| e.kind == ::factory::EdgeKind::Back)
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        assert_eq!(
            back,
            [
                ("code_review_fixes", "self_review"),
                ("ci_fixes", "monitor_ci"),
                ("resolve_conflicts", "sync_base")
            ]
        );
        assert_eq!(l.nodes.len(), 13, "every stage has a box");
        // The app's own stages, which wear the app glyph.
        let foreman: Vec<&str> = bp
            .stage_order()
            .into_iter()
            .filter(|s| bp.is_foreman(bp.stage(s).unwrap()))
            .collect();
        assert_eq!(foreman, ["handoff", "sync_base", "create_pr", "monitor_ci"]);
    }

    #[test]
    fn loop_labels_carry_the_cap() {
        let bp = ready_pr();
        let l = ::factory::layout(&bp, &::factory::reruns_for(&bp, None));
        let review = back_edge(&l, "code_review_fixes", "self_review");
        let ci = back_edge(&l, "ci_fixes", "monitor_ci");
        assert_eq!(edge_label(&bp, None, review).as_deref(), Some("fixes · max 2"));
        assert_eq!(edge_label(&bp, None, ci).as_deref(), Some("fixes · max 3"));
        // A Retry past the cap granted a round: the label shows the cap the
        // run now stops at.
        let mut r = run("r", "1", running("ci_fixes"));
        r.extra_rounds.insert("ci_fixes".into(), 1);
        assert_eq!(edge_label(&bp, Some(&r), ci).as_deref(), Some("fixes · max 4"));
        assert_eq!(edge_label(&bp, Some(&r), review).as_deref(), Some("fixes · max 2"));
        // Rerun loops keep their words; forward routes have none.
        let spec = back_edge(&l, "spec", "spec");
        assert_eq!(edge_label(&bp, None, spec).as_deref(), Some("feedback"));
        let retry = ::factory::Edge {
            rerun: Some(::factory::Rerun::Retry),
            ..spec.clone()
        };
        assert_eq!(edge_label(&bp, None, &retry).as_deref(), Some("retry"));
        assert_eq!(edge_label(&bp, None, back_edge(&l, "triage", "spec")), None);
        // A back route out of a stage with no cap has no label.
        let uncapped = ::factory::Edge {
            from: "implement".into(),
            to: "triage".into(),
            kind: ::factory::EdgeKind::Back,
            when: None,
            rerun: None,
        };
        assert_eq!(edge_label(&bp, None, &uncapped), None);
    }

    #[test]
    fn a_run_graphs_fix_loops_say_only_their_cap() {
        let bp = ready_pr();
        let mut l = ::factory::layout(&bp, &::factory::reruns_for(&bp, None));
        ::factory::tuck_fix_stages(&mut l);
        let review = back_edge(&l, "code_review_fixes", "self_review").clone();
        let ci = back_edge(&l, "ci_fixes", "monitor_ci").clone();
        assert_eq!(run_edge_label(&bp, None, &l.tucked, &review).as_deref(), Some("max 2"));
        assert_eq!(run_edge_label(&bp, None, &l.tucked, &ci).as_deref(), Some("max 3"));
        // Extra rounds a Retry granted count, as in `edge_label`.
        let mut r = run("r", "1", running("ci_fixes"));
        r.extra_rounds.insert("ci_fixes".into(), 1);
        assert_eq!(run_edge_label(&bp, Some(&r), &l.tucked, &ci).as_deref(), Some("max 4"));
        assert_eq!(fix_cap(&bp, Some(&r), "ci_fixes"), Some(4));
        assert_eq!(fix_cap(&bp, None, "implement"), None);
        // Not tucked, the same route keeps the Workflows page's words.
        assert_eq!(run_edge_label(&bp, None, &[], &review).as_deref(), Some("fixes · max 2"));
        // Loops keep theirs.
        let spec = back_edge(&l, "spec", "spec");
        assert_eq!(run_edge_label(&bp, None, &l.tucked, spec).as_deref(), Some("feedback"));
        assert_eq!(fix_rounds_tip(2, None), "Fix rounds: up to 2");
        assert_eq!(
            fix_rounds_tip(3, Some("The checks failed.")),
            "Fix rounds: up to 3\nThe checks failed."
        );
    }

    #[test]
    fn check_links_are_http_only() {
        let link = |v: serde_json::Value| check_link(&v);
        assert_eq!(link(serde_json::json!("https://github.com/o/r/runs/1")).as_deref(), Some("https://github.com/o/r/runs/1"));
        assert_eq!(link(serde_json::json!(" http://ci.example/x ")).as_deref(), Some("http://ci.example/x"));
        // The scheme in any case, as a clicked link is taken.
        assert_eq!(link(serde_json::json!("HTTPS://ci.example/y")).as_deref(), Some("HTTPS://ci.example/y"));
        assert!(link_opens("HTTPS://ci.example/y"));
        for bad in [
            serde_json::json!("file:///etc/passwd"),
            serde_json::json!("javascript:alert(1)"),
            serde_json::json!("vscode://open"),
            serde_json::json!("https://"),
            serde_json::json!(""),
            serde_json::json!("https://a b"),
            serde_json::json!("https://a>b"),
            serde_json::Value::Null,
            serde_json::json!(7),
        ] {
            assert_eq!(link(bad.clone()), None, "{bad}");
        }

        // A watch's Result: outcome first, each check a line (a link only
        // for a web URL), the failures last.
        let checks = serde_json::json!([
            {"name": "build", "status": "fail", "url": "https://github.com/o/r/actions/runs/9/job/1"},
            {"name": "lint [fast]", "status": "pass", "url": "file:///x"},
            {"name": "docs", "status": "skipped", "url": null},
        ]);
        let mut r = run("r", "1", running("ci_fixes"));
        r.attempts.push(attempt(
            "monitor_ci",
            "1",
            Some(StageResult::Done {
                next: Some("ci_fixes".into()),
                outputs: BTreeMap::from([
                    ("outcome".to_string(), serde_json::json!("red")),
                    ("commit".to_string(), serde_json::json!("abc123")),
                    ("checks".to_string(), checks),
                    ("failures".to_string(), serde_json::json!("# CI failures\n\n## build\n\nlog")),
                ]),
            }),
        ));
        assert_eq!(
            result_markdown(None, &r, 0),
            "**outcome**: red\n\n\
             **commit**: abc123\n\n\
             **checks**:\n\
             - [build](<https://github.com/o/r/actions/runs/9/job/1>) · fail\n\
             - lint \\[fast\\] · pass\n\
             - docs · skipped\n\n\
             **failures**\n\n# CI failures\n\n## build\n\nlog\n\n\
             **next**: ci_fixes"
        );
        // implement's `checks` is prose, and stays as it was.
        r.attempts.push(attempt("implement", "2", done("self_review", &[("checks", "cargo test: ok")])));
        assert_eq!(result_markdown(None, &r, 1), "**checks**: cargo test: ok\n\n**next**: self_review");
    }

    #[test]
    fn findings_render_as_rows() {
        use ::factory::review::Finding;
        let finding = |file: Option<&str>, line: Option<u64>, fix: Option<&str>| Finding {
            severity: "blocking".into(),
            file: file.map(String::from),
            line,
            problem: "Panics on\nan empty list.".into(),
            fix: fix.map(String::from),
        };
        assert_eq!(
            finding_rows(&finding(Some("src/a.rs"), Some(12), Some("Return early."))),
            ("blocking · src/a.rs:12".to_string(), "Panics on an empty list. Fix: Return early.".to_string())
        );
        assert_eq!(
            finding_rows(&finding(Some("src/a.rs"), None, None)),
            ("blocking · src/a.rs".to_string(), "Panics on an empty list.".to_string())
        );
        assert_eq!(finding_rows(&finding(None, Some(3), None)).0, "blocking");

        // A review's Result: the verdict first, a bullet per finding; a
        // findings value that does not parse stays as JSON.
        let mut r = run("r", "1", running("code_review_fixes"));
        r.attempts.push(attempt(
            "self_review",
            "1",
            Some(StageResult::Done {
                next: None,
                outputs: BTreeMap::from([
                    ("verdict".to_string(), serde_json::json!("fixes")),
                    (
                        "findings".to_string(),
                        serde_json::json!(
                            r#"[{"severity":"nit","file":"my_mod.rs","line":"4","problem":"Typo in *Option<String>*.","fix":"Use `x`."}]"#
                        ),
                    ),
                    ("notes".to_string(), serde_json::json!("none")),
                ]),
            }),
        ));
        assert_eq!(
            result_markdown(None, &r, 0),
            "**verdict**: fixes\n\n**findings**:\n- **nit · my\\_mod.rs:4**\n  Typo in \\*Option\\<String\\>\\*. Fix: Use \\`x\\`.\n\n**notes**: none"
        );
        r.attempts.push(attempt(
            "self_review",
            "2",
            Some(StageResult::Done {
                next: None,
                outputs: BTreeMap::from([("findings".to_string(), serde_json::json!([]))]),
            }),
        ));
        assert_eq!(result_markdown(None, &r, 1), "**findings**: none");
        r.attempts.push(attempt(
            "self_review",
            "3",
            Some(StageResult::Done {
                next: None,
                outputs: BTreeMap::from([("findings".to_string(), serde_json::json!([{"file": "a"}]))]),
            }),
        ));
        assert!(result_markdown(None, &r, 2).starts_with("**findings**:\n```json"));

        // code_review_fixes's input is the review's outputs, handed on: the
        // Inputs tab lists the findings as the Result tab does.
        let handed = match &r.attempts[0].result {
            Some(StageResult::Done { outputs, .. }) => ::factory::outputs_lines(outputs),
            _ => unreachable!(),
        };
        let mut fix = attempt("code_review_fixes", "4", None);
        fix.inputs.insert("self_review".into(), handed);
        r.attempts.push(fix);
        assert_eq!(
            inputs_markdown(&r, 3),
            format!("**self_review**\n\n{}", result_markdown(None, &r, 0))
        );
    }

    /// A Request to PR run completed at `PR #212`: its verify Done with
    /// `verify` outputs, its handoff with `handoff` outputs (the PR's url
    /// added).
    pub(crate) fn verified_run(verify: &[(&str, &str)], handoff: &[(&str, &str)]) -> Run {
        let mut r = run("r", "1", RunState::Completed);
        r.attempts.push(attempt("verify", "1", done("handoff", verify)));
        let mut outs = vec![("pr_url", "https://github.com/o/r/pull/212"), ("pr", "draft")];
        outs.extend_from_slice(handoff);
        r.attempts.push(attempt("handoff", "2", done("end", &outs)));
        r
    }

    pub(crate) const UI_WORKS: [(&str, &str); 3] = [
        ("ui_change", "yes, the toolbar"),
        ("works", "works"),
        ("proof", r#"[{"path": ".harness/proof/a.png", "caption": "The toolbar"}]"#),
    ];

    fn with_risk(risk: &str) -> Vec<(&str, &str)> {
        let mut outs = UI_WORKS.to_vec();
        outs.push(("risk", risk));
        outs
    }

    /// `r`'s whole row line, with its verify words, as its row shows it.
    pub(crate) fn full_line(bp: &Blueprint, r: &Run) -> String {
        with_verify_words(r, row_line(Some(bp), r, 0), &verify_words(Some(bp), r))
    }

    #[test]
    fn row_line_with_risk_and_proof() {
        let bp = Blueprint::builtin();
        let line = |r: &Run| full_line(&bp, r);
        let r = verified_run(&with_risk("low"), &[("attached", "1")]);
        assert_eq!(line(&r), "PR #212 draft · risk low · proof ✓");
        assert_eq!((risk_word(&r, Some(&bp)), proof_word(&r, Some(&bp))), (Some("risk low"), Some("proof ✓")));
        assert_eq!(risk_high_range(&line(&r)), None);
        // Nothing reached the PR, or the app did not work: no proof.
        let r = verified_run(&with_risk("medium"), &[("attached", "0")]);
        assert_eq!(line(&r), "PR #212 draft · risk medium · no proof");
        let mut outs = with_risk("low");
        outs[1] = ("works", "could not run");
        assert_eq!(line(&verified_run(&outs, &[("attached", "1")])), "PR #212 draft · risk low · no proof");
        // No UI change, ready.
        let docs = [("ui_change", "no: docs only"), ("works", "works"), ("risk", "low")];
        let r = verified_run(&docs, &[("pr", "ready")]);
        assert_eq!(line(&r), "PR #212 ready · risk low · no UI change");
        // Risk high, drawn in the warning colour.
        let text = line(&verified_run(&with_risk("high"), &[("attached", "2")]));
        assert_eq!(text, "PR #212 draft · risk high · proof ✓");
        assert_eq!(risk_high_range(&text).map(|r| &text[r]), Some("risk high"));
        // An unreadable rating: the proof word alone.
        let text = line(&verified_run(&with_risk("unsure"), &[("attached", "1")]));
        assert_eq!(text, "PR #212 draft · proof ✓");
        // No workflow, or no verify outcome: today's line.
        let mut r = verified_run(&with_risk("low"), &[("attached", "1")]);
        assert_eq!(verify_words(None, &r), Vec::<&str>::new());
        // The bare line (the conductor's) has no words.
        assert_eq!(row_line(Some(&bp), &r, 0), "PR #212 draft");
        // Only a completed run's line takes them.
        let mut going = r.clone();
        going.state = RunState::Running { stage: "handoff".into() };
        assert_eq!(with_verify_words(&going, "handoff".into(), &["risk low"]), "handoff");
        r.attempts.remove(0);
        assert_eq!(line(&r), "PR #212 draft");
        assert_eq!(verify_words(Some(&bp), &r), Vec::<&str>::new());
    }

    #[test]
    fn a_held_row_shows_its_reason() {
        let bp = Blueprint::builtin();
        let mut r = verified_run(&with_risk("high"), &[("attached", "1"), ("note", ::factory::HOLD_RISK_HIGH)]);
        r.held = Some(::factory::HOLD_RISK_HIGH.into());
        let text = full_line(&bp, &r);
        assert_eq!(text, "Merge risk high · risk high · proof ✓");
        assert_eq!(row_line(Some(&bp), &r, 0), "Merge risk high");
        // The word coloured is the risk word, not the reason's.
        let range = risk_high_range(&text).unwrap();
        assert_eq!(range.start, "Merge risk high · ".len());
        assert_eq!(risk_high_range("Merge risk high"), None);
        assert_eq!(group_of(&r), Group::NeedsYou);
        // No verify outcome: the reason alone, as before.
        r.attempts.remove(0);
        assert_eq!(full_line(&bp, &r), "Merge risk high");
        // Its actions: Mark ready, Dismiss and Retry, with the lease, on a
        // live task; an item's even while a later item is its task's newest.
        // On an archived task only Dismiss stays, clearing the hold on disk.
        assert_eq!(row_action(Some(&bp), &r, true, true, false), RowAction::Held);
        assert_eq!(row_action(Some(&bp), &r, false, true, false), RowAction::None);
        assert_eq!(row_action(Some(&bp), &r, true, true, true), RowAction::Dismiss);
        assert_eq!(row_action(Some(&bp), &r, false, true, true), RowAction::None);
        // Replaced by a later run: still Mark ready and Dismiss, no Retry.
        assert_eq!(row_action(Some(&bp), &r, true, false, false), RowAction::Held);
        assert!(!held_retry_offered(&entry(r.clone(), false)));
        assert!(held_retry_offered(&entry(r.clone(), true)));
        r.parent = Some("idea".into());
        r.item = Some(1);
        assert_eq!(row_action(Some(&bp), &r, true, false, false), RowAction::Held);
        assert_eq!(row_action(Some(&bp), &r, true, false, true), RowAction::Dismiss);
        assert!(held_retry_offered(&entry(r.clone(), false)));
        // Released: no action.
        r.held = None;
        assert_eq!(row_action(Some(&bp), &r, true, true, false), RowAction::None);
        assert_eq!(row_action(Some(&bp), &r, true, true, true), RowAction::None);
    }

    #[test]
    fn risk_high_only_on_the_tile() {
        let bp = Blueprint::builtin();
        let words = |r: &Run| verify_words(Some(&bp), r);
        let tile = |risk: &str, pr: u64| {
            let r = verified_run(&with_risk(risk), &[("attached", "1")]);
            let w = words(&r);
            tile_risk([(&r, Some(&bp), w.as_slice())], pr)
        };
        assert_eq!(tile("high", 212), Some("risk high"));
        assert_eq!(tile("low", 212), None);
        assert_eq!(tile("medium", 212), None);
        assert_eq!(tile("unsure", 212), None);
        // Another PR's badge.
        assert_eq!(tile("high", 7), None);
        // No workflow to read the run by: nothing.
        let r = verified_run(&with_risk("high"), &[("attached", "1")]);
        let (high, low) = (words(&r), vec!["risk low", "proof ✓"]);
        assert_eq!(tile_risk([(&r, None, high.as_slice())], 212), None);
        // The newest run that recorded the PR speaks for it.
        let mut newer = verified_run(&with_risk("low"), &[("attached", "1")]);
        (newer.id, newer.created_at) = ("newer".into(), "5".into());
        let both = |newer: &Run| {
            tile_risk([(&r, Some(&bp), high.as_slice()), (newer, Some(&bp), low.as_slice())], 212)
        };
        assert_eq!(both(&newer), None);
        newer.created_at = "0".into();
        assert_eq!(both(&newer), Some("risk high"));
    }

    #[test]
    fn completed_write_report_run_shows_saved_filename_in_row_line() {
        let bp = Blueprint::builtin_named("Report").unwrap();
        let mut r = run("r", "1", RunState::Completed);
        r.attempts.push(attempt(
            "save_report",
            "1",
            done(
                "end",
                &[
                    ("report_path", "/tmp/reports/app/2026-12-09-daily.md"),
                    ("file_name", "2026-12-09-daily.md"),
                    ("report", "# Daily\n\nAll good."),
                ],
            ),
        ));
        assert_eq!(row_line(Some(&bp), &r, 0), "report saved · 2026-12-09-daily.md");
        let saved = saved_report(Some(&bp), &r).unwrap();
        assert_eq!(saved.file_name, "2026-12-09-daily.md");
        assert_eq!(saved.content.as_deref(), Some("# Daily\n\nAll good."));
    }
}
