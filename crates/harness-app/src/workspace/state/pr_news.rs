//! The PR watcher's side of the workspace: which PRs to watch, and what a
//! report from the watcher thread does to a member's state.
//!
//! A task's state is keyed by its slug and member; a project's plain
//! worktree's by its scope (`worktree:<id>`, see
//! [`crate::workspace::plain_scope`]) and its own id, so every `task_id`
//! here may be a plain worktree's scope too.

use super::*;
use crate::workspace::plain_scope::{scope_pane_key, scope_worktree_id, worktree_scope_id};
use crate::workspace::pr_watch::{self as watch, MemberWatch, PrNews};
use forge::{Forge, PrState, WatchReport, WatchTarget};
use crate::workspace::ui::merge_dialog::{merge_blocked_reason, method_order};
use crate::workspace::{MergeDialog, MergeTarget};
use futures::future::Either;

/// The PRs to watch: those of the members of the tasks given (the active
/// ones) whose PR is open or draft and has a github.com URL (the watcher
/// cannot read another host's comments), minus members `owned` says a
/// factory run has. `pr_of(member)` is the member's PR, by whatever
/// the caller knows.
fn watch_targets_from<'a>(
    tasks: impl IntoIterator<Item = &'a worktrees::Task>,
    repo_root: impl Fn(&worktrees::TaskMember) -> Option<PathBuf>,
    pr_of: impl Fn(&worktrees::TaskMember) -> Option<(PrState, Option<String>)>,
    owned: impl Fn(&worktrees::Task, &worktrees::TaskMember) -> bool,
) -> Vec<WatchTarget> {
    let mut targets = Vec::new();
    for task in tasks.into_iter().filter(|t| !t.archived) {
        for member in &task.members {
            let Some((PrState::Open | PrState::Draft, Some(url))) = pr_of(member) else {
                continue;
            };
            if forge::repo_of_pr_url(&url).is_none() {
                continue;
            }
            let Some(repo_dir) = repo_root(member) else {
                continue;
            };
            if owned(task, member) {
                continue;
            }
            targets.push(WatchTarget {
                key: format!("{}/{}", task.slug, member.worktree_id),
                repo_dir,
                pr_url: url,
            });
        }
    }
    targets
}

/// The PRs to watch of the projects' plain worktrees (`entries`: the
/// registry's): active ones with no task, of a project in the sidebar
/// (`listed`: their row shows the news), whose PR is open or draft and has
/// a github.com URL, keyed by the worktree's scope (`worktree:<id>`), which
/// no task's `<slug>/<worktree id>` key can be.
fn plain_watch_targets_from<'a>(
    entries: impl IntoIterator<Item = &'a worktrees::WorktreeEntry>,
    listed: impl Fn(&Path) -> bool,
    pr_of: impl Fn(&worktrees::WorktreeEntry) -> Option<(PrState, Option<String>)>,
) -> Vec<WatchTarget> {
    entries
        .into_iter()
        .filter(|e| !e.archived && e.task_id.is_none() && listed(&e.repo_root))
        .filter_map(|e| {
            let Some((PrState::Open | PrState::Draft, Some(url))) = pr_of(e) else {
                return None;
            };
            forge::repo_of_pr_url(&url)?;
            Some(WatchTarget {
                key: worktree_scope_id(&e.id),
                repo_dir: e.repo_root.clone(),
                pr_url: url,
            })
        })
        .collect()
}

/// The `(slug, worktree id)` a report is for, when it is still one of the
/// PRs being watched (`targets`: an active task's member or plain worktree,
/// the same PR). A plain worktree's key is its scope, which is also its
/// "slug" here. A report that was in flight while its task or worktree was
/// deleted or archived, or while the member moved to another PR, is for
/// nothing.
fn report_member<'a>(
    key: &'a str,
    pr_url: &str,
    targets: &[WatchTarget],
) -> Option<(&'a str, &'a str)> {
    if !targets.iter().any(|t| t.key == key && t.pr_url == pr_url) {
        return None;
    }
    match scope_worktree_id(key) {
        Some(id) => Some((key, id)),
        None => key.split_once('/'),
    }
}

/// Fold a watcher result into one task's member states. Returns what was
/// added (empty for a failed look, a gone PR, or nothing new). A failed look
/// leaves the state untouched; a gone PR clears what is pending; another PR
/// than the state's starts from nothing (`watch::step`).
fn fold_report(
    members: &mut HashMap<String, MemberWatch>,
    worktree_id: &str,
    me: &str,
    result: Result<Option<(forge::PrWatch, Vec<forge::ReviewComment>)>, forge::ForgeError>,
) -> PrNews {
    match result {
        Err(_) => PrNews::default(),
        Ok(None) => {
            if let Some(state) = members.get(worktree_id) {
                let cleared = watch::dismissed(state);
                members.insert(worktree_id.to_string(), cleared);
            }
            PrNews::default()
        }
        Ok(Some((pr, comments))) => {
            let before = members.get(worktree_id).cloned().unwrap_or_default();
            let (next, added) = watch::step(&before, &pr, &comments, me);
            members.insert(worktree_id.to_string(), next);
            added
        }
    }
}

/// Why **Send to agent** is off: the member has no agent to hand its news to.
pub(crate) const NO_AGENT: &str = "No agent is running here";

/// Why **Send to agent** is off: an active factory run owns the member, and
/// its stages' agents are not to be typed into.
pub(crate) const FACTORY_RUNNING: &str = "The factory is running this task";

/// Why **Send to agent** is off: without tmux there is no session to type
/// into and no way to confirm a line arrived.
pub(crate) const NEEDS_TMUX: &str = "Sending to an agent needs tmux";

/// The tab Send types into, under the member's worktree `root` (`None`: not
/// a member of the task): the active tab when it runs an agent, else the
/// newest agent tab (the highest id; a pane keeps no order of use). `tabs`
/// are the pane's `(tab id, runs an agent)`. Nothing while an active factory
/// run owns the member (`factory_owned`, checked first), without tmux
/// (`has_tmux`), when the member's agent is known to have exited
/// (`agent_missing`), or when no tab runs one.
fn send_target_from(
    factory_owned: bool,
    has_tmux: bool,
    root: Option<PathBuf>,
    agent_missing: bool,
    tabs: &[(u64, bool)],
    active: Option<u64>,
) -> Result<(PathBuf, u64), &'static str> {
    if factory_owned {
        return Err(FACTORY_RUNNING);
    }
    if !has_tmux {
        return Err(NEEDS_TMUX);
    }
    let root = root.ok_or(NO_AGENT)?;
    if agent_missing {
        return Err(NO_AGENT);
    }
    let is_agent = |id: u64| tabs.iter().any(|&(t, agent)| t == id && agent);
    let tab = active
        .filter(|&id| is_agent(id))
        .or_else(|| tabs.iter().filter(|(_, agent)| *agent).map(|(id, _)| *id).max())
        .ok_or(NO_AGENT)?;
    Ok((root, tab))
}

/// The file Send writes a member's news to, for its agent to read. A plain
/// worktree's (`slug` is its scope) goes in its own state folder.
pub(crate) fn pr_feedback_path(data_dir: &Path, slug: &str, worktree_id: &str) -> PathBuf {
    if let Some(id) = scope_worktree_id(slug) {
        return ::oo_hub::worktree_state_dir(data_dir, id).join("pr-feedback.md");
    }
    let name = worktree_id.replace(['/', '\\'], "-");
    data_dir
        .join("tasks")
        .join(slug)
        .join(format!("pr-feedback-{name}.md"))
}

/// What stays pending once `sent` reached the agent: only what arrived
/// while it was being sent.
fn unsent(pending: &PrNews, sent: &PrNews) -> PrNews {
    let comments: Vec<_> = pending
        .comments
        .iter()
        .filter(|c| !sent.comments.contains(c))
        .cloned()
        .collect();
    let (ci_failed_head, ci_failed) = if pending.ci_failed_head == sent.ci_failed_head {
        (None, Vec::new())
    } else {
        (pending.ci_failed_head.clone(), pending.ci_failed.clone())
    };
    PrNews {
        pr_url: pending.pr_url.clone(),
        unread: pending.unread && !sent.unread && !comments.is_empty(),
        comments,
        ci_failed_head,
        ci_failed,
        conflict_base: pending
            .conflict_base
            .clone()
            .filter(|_| pending.conflict_base != sent.conflict_base),
    }
}

/// The state once Send handed `sent` to the agent: what was sent is seen,
/// and what came in meanwhile stays. `None` when the state moved on to
/// another PR meanwhile (a report for a new PR resets it): that PR's news
/// is not what was sent, even where it looks alike. News saved before its
/// URL was kept is taken as the state's PR's.
fn after_send(state: &MemberWatch, sent: &PrNews) -> Option<MemberWatch> {
    if !sent.pr_url.is_empty() && state.pr_url != sent.pr_url {
        return None;
    }
    Some(MemberWatch {
        pending: unsent(&state.pending, sent),
        ..watch::dismissed(state)
    })
}

/// Write a slug's states off the UI thread; the generation is taken here,
/// so an older snapshot cannot overwrite a newer one.
fn queue_save(
    path: PathBuf,
    snapshot: HashMap<String, MemberWatch>,
    cx: &mut Context<HarnessWorkspace>,
) {
    let generation = watch::next_generation();
    cx.background_spawn(async move {
        if let Err(e) = watch::save_if_newer(&path, generation, &snapshot) {
            log::warn!("could not save {}: {e}", path.display());
        }
    })
    .detach();
}

impl HarnessWorkspace {
    /// A PR seen merged or closed (by the forge poller, ahead of the
    /// watcher) clears its member's pending news, when the news is that
    /// PR's. No status changes nothing.
    pub(crate) fn clear_closed_pr_news(&mut self, cx: &mut Context<Self>) {
        let mut changed = Vec::new();
        for task in self.task_store.active() {
            let Some(members) = self.pr_watch.get_mut(&task.slug) else {
                continue;
            };
            let mut touched = false;
            for m in &task.members {
                let pr = self
                    .manager
                    .registry
                    .get(&m.worktree_id)
                    .and_then(|w| self.forge_status.get(&w.repo_root)?.get(&m.branch))
                    .and_then(|s| s.pr.as_ref());
                let cleared = members.get(&m.worktree_id).and_then(|s| {
                    watch::cleared_when_closed(s, pr.map(|pr| pr.state), pr.and_then(|pr| pr.url.as_deref()))
                });
                if let Some(c) = cleared {
                    members.insert(m.worktree_id.clone(), c);
                    touched = true;
                }
            }
            if touched {
                changed.push((task.slug.clone(), members.clone()));
            }
        }
        // Projects' plain worktrees, by their scope.
        let plain: Vec<(String, String, Option<forge::PrInfo>)> = self
            .data
            .repos
            .iter()
            .flat_map(|r| r.worktrees.iter().map(move |w| (r, w)))
            .filter(|(_, w)| w.task_id.is_none())
            .map(|(r, w)| {
                let pr = self
                    .branch_status(&r.repo_root, &w.branch)
                    .and_then(|s| s.pr.clone());
                (worktree_scope_id(&w.id), w.id.clone(), pr)
            })
            .collect();
        for (scope, id, pr) in plain {
            let Some(members) = self.pr_watch.get_mut(&scope) else {
                continue;
            };
            let cleared = members.get(&id).and_then(|s| {
                watch::cleared_when_closed(
                    s,
                    pr.as_ref().map(|pr| pr.state),
                    pr.as_ref().and_then(|pr| pr.url.as_deref()),
                )
            });
            if let Some(c) = cleared {
                members.insert(id, c);
                changed.push((scope, members.clone()));
            }
        }
        for (slug, snapshot) in changed {
            queue_save(watch::pr_watch_path(&self.data_dir, &slug), snapshot, cx);
        }
        self.close_stale_pr_news_card();
    }

    /// The open card's news is gone (merged, closed, cleared): close it, so
    /// it does not pop open again with the next news.
    fn close_stale_pr_news_card(&mut self) {
        if let Some((task_id, worktree_id)) = &self.pr_news_card
            && self.pr_news_of_task(task_id, worktree_id).is_none()
        {
            self.pr_news_card = None;
        }
    }

    /// The slug of task `task_id`, which the watcher's state is keyed by
    /// (a legacy task's id can differ from it). An unknown id is taken as
    /// its own slug.
    pub(crate) fn task_slug(&self, task_id: &str) -> String {
        self.task_store
            .get(task_id)
            .map_or_else(|| task_id.to_string(), |t| t.slug.clone())
    }

    /// What is pending on a member's PR, by task id (or a plain worktree's
    /// scope), when there is something, and only while it is the news of
    /// the PR the row's branch has now ([`watch::news_for_row`]).
    pub(crate) fn pr_news_of_task(&self, task_id: &str, worktree_id: &str) -> Option<&PrNews> {
        let state = self.pr_watch.get(&self.task_slug(task_id))?.get(worktree_id)?;
        let row_pr = self.member_pull_request(task_id, worktree_id);
        watch::news_for_row(state, row_pr.and_then(|pr| pr.url.as_deref()))
    }

    /// The PR of the member's branch, from the forge status its row shows:
    /// a task member's, or (by its scope) a project's plain worktree's.
    pub(crate) fn member_pull_request(&self, task_id: &str, worktree_id: &str) -> Option<&forge::PrInfo> {
        let branch = match self.plain_worktree_of_scope(task_id) {
            Some(entry) => self.plain_worktree_branch(entry),
            None => self
                .task_store
                .get(task_id)?
                .members
                .iter()
                .find(|m| m.worktree_id == worktree_id)?
                .branch
                .clone(),
        };
        self.worktree_pull_request(worktree_id, &branch)
    }

    /// Task `task` is deleted: its members' watch state goes, in memory and
    /// on disk (off the UI thread), so a task recreated under its slug
    /// starts from nothing. A legacy task can share its slug with another;
    /// then only this task's members are dropped from the file.
    pub(crate) fn forget_pr_watch(&mut self, task: &worktrees::Task, cx: &mut Context<Self>) {
        let path = watch::pr_watch_path(&self.data_dir, &task.slug);
        if self
            .pr_news_card
            .as_ref()
            .is_some_and(|(t, _)| *t == task.id)
        {
            self.pr_news_card = None;
        }
        let shared = self.task_store.tasks().iter().any(|t| t.slug == task.slug);
        if shared {
            let members = self
                .pr_watch
                .entry(task.slug.clone())
                .or_insert_with(|| watch::load(&path));
            for m in &task.members {
                members.remove(&m.worktree_id);
            }
            let snapshot = members.clone();
            queue_save(path, snapshot, cx);
            return;
        }
        self.pr_watch.remove(&task.slug);
        let generation = watch::next_generation();
        cx.background_spawn(async move {
            if let Err(e) = watch::remove_if_newer(&path, generation) {
                log::warn!("could not remove {}: {e}", path.display());
            }
        })
        .detach();
    }

    /// A project's plain worktree `id` is deleted: its watch state goes, in
    /// memory and on disk, and then its whole state folder (audit, helper
    /// requests; off the UI thread), so a worktree made again under its
    /// name starts from nothing. The watch file is removed first, through
    /// its generation, so a save still queued can't bring the folder back.
    pub(crate) fn forget_plain_worktree_state(&mut self, id: &str, cx: &mut Context<Self>) {
        let scope = worktree_scope_id(id);
        if self.pr_news_card.as_ref().is_some_and(|(t, _)| *t == scope) {
            self.pr_news_card = None;
        }
        self.pr_watch.remove(&scope);
        let path = watch::pr_watch_path(&self.data_dir, &scope);
        let generation = watch::next_generation();
        let (data_dir, id) = (self.data_dir.clone(), id.to_string());
        cx.background_spawn(async move {
            if let Err(e) = watch::remove_if_newer(&path, generation) {
                log::warn!("could not remove {}: {e}", path.display());
            }
            if let Err(e) = crate::workspace::lifecycle::remove_worktree_state(&data_dir, &id) {
                log::warn!("could not remove {id}'s state folder: {e}");
            }
        })
        .detach();
    }

    /// The PRs the watcher should look at now: active tasks' members' and
    /// projects' plain worktrees'.
    pub(crate) fn watch_targets(&self) -> Vec<WatchTarget> {
        let mut targets = watch_targets_from(
            self.task_store.active(),
            |m| {
                self.manager
                    .registry
                    .get(&m.worktree_id)
                    .map(|w| w.repo_root.clone())
            },
            |m| {
                let root = &self.manager.registry.get(&m.worktree_id)?.repo_root;
                let pr = self.branch_status(root, &m.branch)?.pr.as_ref()?;
                Some((pr.state, pr.url.clone()))
            },
            |t, m| self.factory_run_owns_member(&t.id, &m.path),
        );
        targets.extend(plain_watch_targets_from(
            self.manager.registry.entries(),
            |root| self.repo_roots.iter().any(|r| r == root),
            |e| {
                let branch = self.plain_worktree_branch(e);
                let pr = self.branch_status(&e.repo_root, &branch)?.pr.as_ref()?;
                Some((pr.state, pr.url.clone()))
            },
        ));
        targets
    }

    pub(crate) fn sync_pr_watch(&self) {
        if let Some(watcher) = &self.pr_watcher {
            watcher.set_targets(self.watch_targets());
        }
    }

    pub(crate) fn apply_pr_watch(&mut self, report: WatchReport, cx: &mut Context<Self>) {
        // Checked before the state is loaded: a stale report must not bring
        // back what a deleted task dropped.
        let targets = self.watch_targets();
        let Some((slug, worktree_id)) = report_member(&report.key, &report.pr_url, &targets)
        else {
            return;
        };
        let (slug, worktree_id) = (slug.to_string(), worktree_id.to_string());
        let path = watch::pr_watch_path(&self.data_dir, &slug);
        let members = self
            .pr_watch
            .entry(slug.clone())
            .or_insert_with(|| watch::load(&path));
        let before = members.get(&worktree_id).cloned();
        let failed = report.result.is_err();
        let added = fold_report(members, &worktree_id, &report.me, report.result);
        if failed || members.get(&worktree_id).cloned() == before {
            return;
        }
        let snapshot = members.clone();
        queue_save(path, snapshot, cx);
        self.close_stale_pr_news_card();
        if let Some(label) = watch::news_label(&added) {
            // By slug and member: a legacy task's id is not its slug, and
            // two legacy tasks can share one. A plain worktree by its scope.
            let task = self
                .task_store
                .active()
                .find(|t| t.slug == slug && t.members.iter().any(|m| m.worktree_id == worktree_id));
            let plain = self.plain_worktree_of_scope(&slug);
            let name = match (task, plain) {
                (Some(t), _) => t.name.clone(),
                (None, Some(e)) => e.name.clone(),
                (None, None) => slug.clone(),
            };
            let repo = task
                .and_then(|t| t.members.iter().find(|m| m.worktree_id == worktree_id))
                .map(|m| m.repo.clone())
                .or_else(|| plain.map(|e| e.repo.clone()))
                .unwrap_or_default();
            crate::notifier::notify_pr_news(
                &name,
                &repo,
                &worktree_id,
                &label,
                &self.prefs.notify_sound,
            );
        }
        cx.notify();
    }

    /// The user dismissed the chip: what it showed is seen for good.
    pub(crate) fn dismiss_pr_news(&mut self, slug: &str, worktree_id: &str, cx: &mut Context<Self>) {
        let Some(members) = self.pr_watch.get_mut(slug) else {
            return;
        };
        let Some(state) = members.get(worktree_id) else {
            return;
        };
        let cleared = watch::dismissed(state);
        members.insert(worktree_id.to_string(), cleared);
        let snapshot = members.clone();
        let path = watch::pr_watch_path(&self.data_dir, slug);
        queue_save(path, snapshot, cx);
        if self.pr_news_card.as_ref().is_some_and(|(_, w)| w == worktree_id) {
            self.pr_news_card = None;
        }
        cx.notify();
    }

    /// The member's worktree and the agent tab Send would type into, or why
    /// there is none.
    pub(crate) fn send_target(
        &self,
        task_id: &str,
        worktree_id: &str,
    ) -> Result<(PathBuf, u64), &'static str> {
        let root = self.scope_member_root(task_id, worktree_id);
        let key = scope_pane_key(task_id, worktree_id);
        let (tabs, active): (Vec<(u64, bool)>, Option<u64>) =
            if let Some(pane) = self.panes.get(&key) {
                let tabs = pane.tabs.iter().map(|t| (t.id, t.agent.is_some())).collect();
                (tabs, Some(pane.active))
            } else if self.has_tmux {
                // An evicted pane's tmux tabs live on: its record lists them.
                self.panes_state
                    .worktrees
                    .get(&key)
                    .map(|w| {
                        let tabs = w
                            .tabs
                            .iter()
                            .map(|t| {
                                let agent =
                                    matches!(t.kind, crate::panes_state::TabRecordKind::Agent(_));
                                (t.id, agent)
                            })
                            .collect();
                        (tabs, w.active)
                    })
                    .unwrap_or_default()
            } else {
                (Vec::new(), None)
            };
        // The same notion of "owned" that keeps the watcher off the member.
        let factory_owned = root
            .as_deref()
            .is_some_and(|path| self.factory_run_owns_member(task_id, path));
        send_target_from(
            factory_owned,
            self.has_tmux,
            root,
            // STOPPED: the same key `agent_missing` reads for a task member.
            self.missing_agents.contains(&key),
            &tabs,
            active,
        )
    }

    /// Whether Send is handing this member's news to its agent right now.
    pub(crate) fn pr_news_sending(&self, task_id: &str, worktree_id: &str) -> bool {
        self.pr_news_sending
            .contains(&format!("{task_id}/{worktree_id}"))
    }

    /// **Send to agent**: write the member's news (with the failed CI
    /// logs' tails, when CI failed) to a file and type one line pointing at
    /// it into the member's agent, only if that agent is running. Only a
    /// send that went through marks the news seen; a failed one leaves it
    /// pending and says why.
    pub(crate) fn send_pr_news(
        &mut self,
        task_id: &str,
        worktree_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pr_news_sending(task_id, worktree_id) {
            return;
        }
        let slug = match self.task_store.get(task_id) {
            Some(t) => t.slug.clone(),
            // A plain worktree's state is keyed by its scope.
            None if self.plain_worktree_of_scope(task_id).is_some() => task_id.to_string(),
            None => return,
        };
        // Only the news the row shows: not another PR's.
        let Some(news) = self.pr_news_of_task(task_id, worktree_id).cloned() else {
            return;
        };
        let (root, tab_id) = match self.send_target(task_id, worktree_id) {
            Ok(target) => target,
            Err(why) => {
                self.set_error_note(why.to_string());
                cx.notify();
                return;
            }
        };
        let key = scope_pane_key(task_id, worktree_id);
        let session = crate::tmux::session_name(&key, tab_id);
        let repo_dir = self
            .manager
            .registry
            .get(worktree_id)
            .map(|w| w.repo_root.clone())
            .unwrap_or_else(|| root.clone());
        let file = pr_feedback_path(&self.data_dir, &slug, worktree_id);
        let data_dir = self.data_dir.clone();
        let sending = format!("{task_id}/{worktree_id}");
        self.pr_news_sending.insert(sending.clone());
        cx.notify();
        let worktree_id = worktree_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            let ci_text = if news.ci_failed_head.is_some() && !news.ci_failed.is_empty() {
                let checks: Vec<forge::CheckDetail> = news
                    .ci_failed
                    .iter()
                    .map(|f| forge::CheckDetail {
                        name: f.name.clone(),
                        status: forge::CheckStatus::Fail,
                        url: f.url.clone(),
                    })
                    .collect();
                let logs = cx.background_spawn(async move {
                    let gh = forge::GhCli::new();
                    crate::workspace::factory_ci::ci_failures_text(&checks, |id| {
                        gh.failed_log(&repo_dir, id)
                    })
                });
                let timer = cx
                    .background_executor()
                    .timer(crate::workspace::factory_ci::CI_LOGS_TIMEOUT);
                // Out of time: the file lists the failed checks' links.
                match futures::future::select(logs, timer).await {
                    Either::Left((text, _)) => Some(
                        text.strip_prefix("# CI failures\n")
                            .unwrap_or(&text)
                            .trim_start()
                            .to_string(),
                    ),
                    Either::Right(_) => None,
                }
            } else {
                None
            };
            let markdown = watch::feedback_markdown(&news, ci_text.as_deref(), 10);
            let line = watch::feedback_line(&news, &file);
            let at = file.clone();
            let written = cx
                .background_spawn(async move {
                    // In a folder agents can write: opened without
                    // following a link, and the file is private.
                    os_compat::private_fs::write_private_under(&data_dir, &at, markdown.as_bytes())
                })
                .await;
            let result = match written {
                // Never point the agent at a file that is not there.
                Err(e) => Err(format!("Could not write {}: {e}", file.display())),
                // Only tmux gets here (`send_target`): typed only into an
                // agent it says is running, and sent only once it took the
                // keys.
                Ok(()) => {
                    let target = crate::conductor::AgentTarget::new(&root, Some(tab_id));
                    cx.background_spawn(async move {
                        match super::tmux_agent_alive(&target, &key) {
                            Some(true) if crate::tmux::send_keys(&session, &line) => Ok(()),
                            Some(true) => Err(SEND_FAILED.to_string()),
                            _ => Err(NOT_RUNNING.to_string()),
                        }
                    })
                    .await
                }
            };
            let _ = view.update(cx, |ws, cx| {
                ws.pr_news_sent(&sending, &slug, &worktree_id, &news, result, cx)
            });
        })
        .detach();
    }

    /// Send's answer. Sent: what was sent is seen for good, and what came
    /// in meanwhile stays ([`after_send`]; nothing changes once the state
    /// is another PR's). Not sent: the news stays pending and the note says
    /// why.
    fn pr_news_sent(
        &mut self,
        sending: &str,
        slug: &str,
        worktree_id: &str,
        sent: &PrNews,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        self.pr_news_sending.remove(sending);
        match result {
            Err(why) => self.set_error_note(why),
            Ok(()) => {
                if let Some(members) = self.pr_watch.get_mut(slug)
                    && let Some(next) = members.get(worktree_id).and_then(|state| after_send(state, sent))
                {
                    let left = !next.pending.is_empty();
                    members.insert(worktree_id.to_string(), next);
                    let snapshot = members.clone();
                    queue_save(watch::pr_watch_path(&self.data_dir, slug), snapshot, cx);
                    if !left && self.pr_news_card.as_ref().is_some_and(|(_, w)| w == worktree_id) {
                        self.pr_news_card = None;
                    }
                }
                self.set_note("Sent the pull request's news to the agent".to_string());
            }
        }
        cx.notify();
    }
}

/// What the dialog says when `gh pr merge` failed without a word.
const MERGE_FAILED: &str = "The merge failed";

/// What the dialog says when the PR's head moved after it opened: the
/// merge was pinned to the head read then, so nothing was merged.
pub(crate) const PR_CHANGED: &str = "This PR changed since you opened this. Reopen it to check again.";

/// A failed merge as the dialog shows it: gh's own words, or for a PR that
/// changed since the dialog opened, [`PR_CHANGED`].
fn merge_error_text(e: &forge::ForgeError) -> String {
    match e {
        forge::ForgeError::HeadMoved => PR_CHANGED.to_string(),
        other => other.to_string(),
    }
}

/// The PR a merge was started for, handed to its answer.
struct MergedPr<'a> {
    task_id: &'a str,
    worktree_id: &'a str,
    repo_dir: &'a Path,
    url: &'a str,
    number: u64,
}

/// The note for a merge's answer that came after its dialog closed.
fn merge_note(outcome: forge::MergeOutcome, number: u64) -> String {
    match outcome {
        forge::MergeOutcome::Merged => format!("Merged #{number}"),
        forge::MergeOutcome::Queued => format!("Added #{number} to the merge queue"),
        forge::MergeOutcome::Unconfirmed => {
            format!("Asked GitHub to merge #{number}; it has not confirmed the merge yet")
        }
    }
}

impl HarnessWorkspace {
    /// **Merge pull request…**: open the dialog for `target` and ask `gh`
    /// for the repository's merge methods off the UI thread. A conflict is
    /// known only from the watcher's pending news; `gh` says so otherwise.
    pub(crate) fn open_merge_dialog(&mut self, target: MergeTarget, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .manager
            .registry
            .get(&target.worktree_id)
            .map(|w| w.repo_root.clone())
        else {
            self.set_error_note("The worktree is gone: nothing to merge from".to_string());
            cx.notify();
            return;
        };
        let conflicting = self
            .pr_news_of_task(&target.task_id, &target.worktree_id)
            .is_some_and(|news| news.conflict_base.is_some());
        let MergeTarget {
            task_id,
            worktree_id,
            number,
            url,
            draft,
        } = target;
        self.merge_dialog = Some(MergeDialog {
            task_id,
            worktree_id,
            repo_dir: repo_dir.clone(),
            number,
            url: url.clone(),
            draft,
            conflicting,
            methods: None,
            head: None,
            chosen: None,
            error: None,
            done: None,
        });
        cx.notify();
        let pr_url = url.clone();
        // The methods and the PR's head, read together: no merge is offered
        // until both are known, and the merge is pinned to that head.
        let read = cx.background_spawn(async move {
            let repo = forge::repo_of_pr_url(&pr_url)
                .ok_or_else(|| format!("Not a GitHub pull request: {pr_url}"))?;
            let gh = forge::GhCli::new();
            let methods = gh.merge_methods(&repo_dir, &repo).map_err(|e| e.to_string())?;
            let head = gh
                .pr_head(&repo_dir, &pr_url)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("The pull request was not found: {pr_url}"))?;
            Ok::<_, String>((methods, head))
        });
        cx.spawn(async move |view, cx| {
            let read = read.await;
            let _ = view.update(cx, |ws, cx| {
                // The dialog may have closed, or another opened, meanwhile.
                let Some(dialog) = ws.merge_dialog.as_mut().filter(|d| d.url == url) else {
                    return;
                };
                let methods = read.map(|(methods, head)| {
                    dialog.head = Some(head);
                    methods
                });
                dialog.chosen = methods
                    .as_ref()
                    .ok()
                    .and_then(|m| method_order(m).first().copied());
                dialog.methods = Some(methods);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether a merge of the PR at `url` is running: the dialog says so,
    /// even reopened, and offers no second merge.
    pub(crate) fn merging_pr(&self, url: &str) -> bool {
        self.merging_prs.contains(url)
    }

    /// Pick the merge method the dialog will use.
    pub(crate) fn choose_merge_method(&mut self, method: forge::MergeMethod, cx: &mut Context<Self>) {
        if let Some(dialog) = self.merge_dialog.as_mut()
            && !self.merging_prs.contains(&dialog.url)
            && dialog.done.is_none()
        {
            dialog.chosen = Some(method);
            cx.notify();
        }
    }

    /// The dialog's **Merge**: `gh pr merge` with the chosen method, then
    /// the PR read back (a merge queue may only have taken it), off the UI
    /// thread. Never deletes the branch; never archives. One merge per PR
    /// at a time, however often the dialog is closed and reopened.
    pub(crate) fn confirm_merge(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.merge_dialog.as_mut() else {
            return;
        };
        if self.merging_prs.contains(&dialog.url)
            || dialog.done.is_some()
            || merge_blocked_reason(dialog.draft, dialog.conflicting).is_some()
        {
            return;
        }
        let (Some(method), Some(head)) = (dialog.chosen, dialog.head.clone()) else {
            return;
        };
        dialog.error = None;
        let (repo_dir, url) = (dialog.repo_dir.clone(), dialog.url.clone());
        let (task_id, worktree_id) = (dialog.task_id.clone(), dialog.worktree_id.clone());
        let number = dialog.number;
        self.merging_prs.insert(url.clone());
        cx.notify();
        let (dir, pr_url) = (repo_dir.clone(), url.clone());
        let merged = cx.background_spawn(async move {
            forge::GhCli::new()
                .merge_and_confirm(&dir, &pr_url, method, &head)
                .map_err(|e| merge_error_text(&e))
        });
        cx.spawn(async move |view, cx| {
            let result = merged.await;
            let _ = view.update(cx, |ws, cx| {
                let pr = MergedPr {
                    task_id: &task_id,
                    worktree_id: &worktree_id,
                    repo_dir: &repo_dir,
                    url: &url,
                    number,
                };
                ws.merge_finished(pr, result, cx)
            });
        })
        .detach();
    }

    /// `gh pr merge` answered. Merged: the member's news is dismissed, if
    /// it is still this PR's (a report for a new PR may have come in during
    /// the merge). Queued or unconfirmed: the news stays. Either way the repo's PR
    /// status is re-read, and the dialog, if still open on this PR, says
    /// what happened; closed, a note does. Failed: gh's error, as is, in
    /// the dialog (closed: as a note).
    fn merge_finished(
        &mut self,
        pr: MergedPr<'_>,
        result: Result<forge::MergeOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        self.merging_prs.remove(pr.url);
        let dialog = self.merge_dialog.as_mut().filter(|d| d.url == pr.url);
        match result {
            Ok(outcome) => {
                match dialog {
                    Some(dialog) => dialog.done = Some(outcome),
                    None => self.set_note(merge_note(outcome, pr.number)),
                }
                let slug = self.task_slug(pr.task_id);
                let this_prs = self
                    .pr_watch
                    .get(&slug)
                    .and_then(|members| members.get(pr.worktree_id))
                    .is_some_and(|state| watch::tracks(state, pr.url));
                if outcome == forge::MergeOutcome::Merged && this_prs {
                    self.dismiss_pr_news(&slug, pr.worktree_id, cx);
                }
                self.refresh_forge_repo(pr.repo_dir);
            }
            Err(why) => {
                let why = if why.trim().is_empty() {
                    MERGE_FAILED.to_string()
                } else {
                    why
                };
                match dialog {
                    Some(dialog) => dialog.error = Some(why),
                    None => self.set_error_note(why),
                }
            }
        }
        cx.notify();
    }

    /// Cancel / Close / a click outside, at any time: a running merge goes
    /// on, and its answer comes as a note.
    pub(crate) fn close_merge_dialog(&mut self, cx: &mut Context<Self>) {
        self.merge_dialog = None;
        cx.notify();
    }

    /// **Archive task** (a plain worktree's: **Archive worktree**), offered
    /// once merged: the usual archive, with its confirmation. Only ever on
    /// the user's click.
    pub(crate) fn archive_merged_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .merge_dialog
            .as_ref()
            .is_some_and(|d| d.done == Some(forge::MergeOutcome::Merged))
        {
            return;
        }
        let Some(dialog) = self.merge_dialog.take() else {
            return;
        };
        self.request_end(
            crate::workspace::plain_scope::scope_end_id(&dialog.task_id),
            crate::workspace::lifecycle::EndKind::Archive,
            window,
            cx,
        );
        cx.notify();
    }
}

/// Send found the agent running but its keys were not taken.
const SEND_FAILED: &str = "Could not type into the agent: nothing was sent";
/// Send found no running agent to type into.
const NOT_RUNNING: &str = "The agent is not running: nothing was sent";

#[cfg(test)]
mod tests {
    use super::*;
    use forge::{CheckDetail, CheckStatus, PrWatch, ReviewComment};

    #[test]
    fn a_merge_refused_for_a_moved_head_says_to_reopen() {
        assert_eq!(
            merge_error_text(&forge::ForgeError::HeadMoved),
            "This PR changed since you opened this. Reopen it to check again."
        );
        // Any other failure is gh's own words, as before.
        let other = forge::ForgeError::CommandFailed { message: "X Pull request is not mergeable".into() };
        assert_eq!(merge_error_text(&other), "X Pull request is not mergeable");
    }

    fn member(id: &str) -> worktrees::TaskMember {
        worktrees::TaskMember {
            repo: "r".into(),
            worktree_id: id.into(),
            path: PathBuf::from(format!("/w/{id}")),
            branch: format!("b-{id}"),
        }
    }

    fn task(slug: &str, archived: bool, ids: &[&str]) -> worktrees::Task {
        worktrees::Task {
            archived_at: None,
            id: slug.into(),
            name: slug.into(),
            slug: slug.into(),
            home_repo: "r".into(),
            members: ids.iter().map(|i| member(i)).collect(),
            agent_kind: Default::default(),
            created_at: String::new(),
            archived,
        }
    }

    fn url(id: &str) -> Option<String> {
        Some(format!("https://github.com/o/r/pull/{}", id.len()))
    }

    #[test]
    fn watch_targets_skip_archived_factory_and_closed() {
        let tasks = vec![
            task("live", false, &["open", "draft", "merged", "none", "owned"]),
            task("old", true, &["open2"]),
        ];
        let targets = watch_targets_from(
            &tasks,
            |_| Some(PathBuf::from("/repo")),
            |m| match m.worktree_id.as_str() {
                "open" | "owned" | "open2" => Some((PrState::Open, url(&m.worktree_id))),
                "draft" => Some((PrState::Draft, url(&m.worktree_id))),
                "merged" => Some((PrState::Merged, url(&m.worktree_id))),
                _ => None,
            },
            |_, m| m.worktree_id == "owned",
        );
        let keys: Vec<_> = targets.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["live/open", "live/draft"]);
        assert_eq!(targets[0].repo_dir, PathBuf::from("/repo"));
    }

    fn plain(id: &str, archived: bool, task: Option<&str>) -> worktrees::WorktreeEntry {
        let (repo, slug) = id.split_once('/').unwrap();
        worktrees::WorktreeEntry {
            id: id.into(),
            repo: repo.into(),
            repo_root: PathBuf::from(format!("/repos/{repo}")),
            branch: format!("feat/{slug}"),
            task_slug: slug.into(),
            name: slug.into(),
            path: PathBuf::from(format!("/wt/{id}")),
            session_file: None,
            avatar: worktrees::Avatar::from_slug(slug),
            pr_number: None,
            created_at: String::new(),
            archived,
            agent_kind: Default::default(),
            task_id: task.map(Into::into),
            archived_at: None,
        }
    }

    /// A project's plain worktree with an open PR is watched too, keyed by
    /// its scope (never a task's `slug/worktree` key); archived ones, task
    /// members (watched through their task) and closed PRs are not.
    #[test]
    fn watch_targets_include_plain_worktrees() {
        let entries = vec![
            plain("app/open", false, None),
            plain("app/draft", false, None),
            plain("app/old", true, None),
            plain("app/member", false, Some("t")),
            plain("app/merged", false, None),
            plain("app/ghe", false, None),
            // Its project was archived from the sidebar: no row to show it.
            plain("gone/open", false, None),
        ];
        let listed = |root: &Path| root != Path::new("/repos/gone");
        let targets = plain_watch_targets_from(&entries, listed, |e| match e.id.as_str() {
            "app/draft" => Some((PrState::Draft, url(&e.id))),
            "app/merged" => Some((PrState::Merged, url(&e.id))),
            "app/ghe" => Some((PrState::Open, Some("https://ghe.example.com/o/r/pull/2".into()))),
            _ => Some((PrState::Open, url(&e.id))),
        });
        let keys: Vec<_> = targets.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["worktree:app/open", "worktree:app/draft"]);
        assert_eq!(targets[0].repo_dir, PathBuf::from("/repos/app"));
        // Its report lands on the worktree, whole id and all.
        assert_eq!(
            report_member("worktree:app/open", &url("app/open").unwrap(), &targets),
            Some(("worktree:app/open", "app/open"))
        );
        // A task whose slug looks like a repo can't take a plain key.
        let tasks = vec![task("app", false, &["open"])];
        let task_keys: Vec<_> = watch_targets_from(
            &tasks,
            |_| Some(PathBuf::from("/repo")),
            |m| Some((PrState::Open, url(&m.worktree_id))),
            |_, _| false,
        )
        .into_iter()
        .map(|t| t.key)
        .collect();
        assert!(task_keys.iter().all(|k| !keys.contains(&k.as_str())));
    }

    fn pr_with_comment_state() -> (PrWatch, Vec<ReviewComment>) {
        let pr = PrWatch {
            number: 1,
            url: "https://github.com/o/r/pull/1".into(),
            head: "h1".into(),
            base: "master".into(),
            state: PrState::Open,
            mergeable: None,
            checks: vec![CheckDetail {
                name: "ci".into(),
                status: CheckStatus::Fail,
                url: None,
            }],
            reviews: vec![],
        };
        (pr, vec![])
    }

    #[test]
    fn watch_targets_skip_non_github_prs() {
        let tasks = vec![task("live", false, &["gh", "ghe"])];
        let targets = watch_targets_from(
            &tasks,
            |_| Some(PathBuf::from("/repo")),
            |m| match m.worktree_id.as_str() {
                "gh" => Some((PrState::Open, Some("https://github.com/o/r/pull/1".into()))),
                _ => Some((PrState::Open, Some("https://ghe.example.com/o/r/pull/2".into()))),
            },
            |_, _| false,
        );
        let keys: Vec<_> = targets.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["live/gh"]);
    }

    #[test]
    fn report_for_a_non_target_is_ignored() {
        let targets = vec![WatchTarget {
            key: "live/org/repo-1".into(),
            repo_dir: PathBuf::from("/repo"),
            pr_url: "https://github.com/o/r/pull/1".into(),
        }];
        assert_eq!(
            report_member("live/org/repo-1", "https://github.com/o/r/pull/1", &targets),
            Some(("live", "org/repo-1"))
        );
        // A deleted or archived task's member: no longer a target.
        assert_eq!(
            report_member("gone/w", "https://github.com/o/r/pull/1", &targets),
            None
        );
        // The member moved to another PR while this look was in flight.
        assert_eq!(
            report_member("live/org/repo-1", "https://github.com/o/r/pull/9", &targets),
            None
        );
        assert_eq!(report_member("live/org/repo-1", "https://github.com/o/r/pull/1", &[]), None);
    }

    #[test]
    fn fold_with_another_pr_url_starts_over() {
        let (mut pr, _) = pr_with_comment_state();
        pr.checks.clear();
        pr.mergeable = Some("CONFLICTING".into());
        let comment = ReviewComment {
            id: 5,
            author: "bob".into(),
            body: "fix".into(),
            path: "a.rs".into(),
            line: Some(1),
            url: "https://github.com/o/r/pull/1#c5".into(),
        };
        let mut members = HashMap::new();
        let first = fold_report(&mut members, "w", "me", Ok(Some((pr.clone(), vec![comment.clone()]))));
        assert!(first.unread && first.conflict_base.is_some());
        members.insert("w".into(), watch::dismissed(&members["w"]));
        // The same PR: nothing new.
        let again = fold_report(&mut members, "w", "me", Ok(Some((pr.clone(), vec![comment.clone()]))));
        assert!(again.is_empty());
        // A new PR on the member (or a task recreated under the slug).
        let mut other = pr.clone();
        other.url = "https://github.com/o/r/pull/2".into();
        let added = fold_report(&mut members, "w", "me", Ok(Some((other, vec![comment]))));
        assert!(added.unread);
        assert_eq!(added.comments.len(), 1);
        assert_eq!(added.conflict_base.as_deref(), Some("master"));
        assert_eq!(members["w"].pr_url, "https://github.com/o/r/pull/2");
    }

    #[test]
    fn merge_notes() {
        assert_eq!(merge_note(forge::MergeOutcome::Merged, 42), "Merged #42");
        assert_eq!(
            merge_note(forge::MergeOutcome::Queued, 42),
            "Added #42 to the merge queue"
        );
        assert_eq!(
            merge_note(forge::MergeOutcome::Unconfirmed, 42),
            "Asked GitHub to merge #42; it has not confirmed the merge yet"
        );
    }

    #[test]
    fn error_report_leaves_state() {
        let (pr, comments) = pr_with_comment_state();
        let mut members = HashMap::new();
        let added = fold_report(&mut members, "w", "me", Ok(Some((pr, comments))));
        assert!(!added.is_empty());
        let before = members.clone();
        assert!(!before["w"].pending.is_empty());
        let added = fold_report(
            &mut members,
            "w",
            "me",
            Err(forge::ForgeError::CommandFailed {
                message: "502".into(),
            }),
        );
        assert!(added.is_empty());
        assert_eq!(members, before);
    }

    #[test]
    fn send_target_prefers_active_agent_tab() {
        let root = PathBuf::from("/w/a");
        let tabs = [(1, true), (2, false), (5, true)];
        // The active tab runs an agent: it is the one, though 5 is newer.
        assert_eq!(
            send_target_from(false, true, Some(root.clone()), false, &tabs, Some(1)),
            Ok((root.clone(), 1))
        );
        // The active tab is a shell: the newest agent tab.
        assert_eq!(
            send_target_from(false, true, Some(root.clone()), false, &tabs, Some(2)),
            Ok((root.clone(), 5))
        );
        assert_eq!(
            send_target_from(false, true, Some(root.clone()), false, &tabs, None),
            Ok((root, 5))
        );
    }

    #[test]
    fn send_target_none_without_agent() {
        let root = PathBuf::from("/w/a");
        let none = Err("No agent is running here");
        assert_eq!(NO_AGENT, "No agent is running here");
        // Only shells.
        assert_eq!(
            send_target_from(false, true, Some(root.clone()), false, &[(1, false), (2, false)], Some(1)),
            none
        );
        // No pane at all.
        assert_eq!(send_target_from(false, true, Some(root.clone()), false, &[], None), none);
        // An agent tab whose agent is known to have exited.
        assert_eq!(
            send_target_from(false, true, Some(root), true, &[(1, true)], Some(1)),
            none
        );
        // Not a member of the task.
        assert_eq!(send_target_from(false, true, None, false, &[(1, true)], Some(1)), none);
    }

    #[test]
    fn send_target_off_while_factory_runs() {
        let root = PathBuf::from("/w/a");
        assert_eq!(FACTORY_RUNNING, "The factory is running this task");
        // A live agent tab does not matter: the factory's run owns it.
        assert_eq!(
            send_target_from(true, true, Some(root.clone()), false, &[(1, true)], Some(1)),
            Err("The factory is running this task")
        );
        // Checked first, before the other reasons.
        assert_eq!(
            send_target_from(true, false, None, true, &[], None),
            Err(FACTORY_RUNNING)
        );
        assert_eq!(
            send_target_from(false, true, Some(root.clone()), false, &[(1, true)], Some(1)),
            Ok((root, 1))
        );
    }

    #[test]
    fn send_target_off_without_tmux() {
        let root = PathBuf::from("/w/a");
        assert_eq!(NEEDS_TMUX, "Sending to an agent needs tmux");
        // A live agent tab does not matter: nothing could confirm the send.
        assert_eq!(
            send_target_from(false, false, Some(root.clone()), false, &[(1, true)], Some(1)),
            Err("Sending to an agent needs tmux")
        );
        // Right after the factory rule, before the agent's own reasons.
        assert_eq!(
            send_target_from(false, false, None, true, &[], None),
            Err(NEEDS_TMUX)
        );
        assert_eq!(
            send_target_from(true, false, Some(root), false, &[(1, true)], Some(1)),
            Err(FACTORY_RUNNING)
        );
    }

    #[test]
    fn pr_feedback_path_is_per_member_and_safe() {
        let p = pr_feedback_path(Path::new("/data"), "fix-login", "org/repo-1");
        assert_eq!(
            p,
            PathBuf::from("/data/tasks/fix-login/pr-feedback-org-repo-1.md")
        );
        assert_eq!(
            pr_feedback_path(Path::new("/data"), "t", "wt-1"),
            PathBuf::from("/data/tasks/t/pr-feedback-wt-1.md")
        );
        // A plain worktree's goes in its own state folder, not under tasks/
        // and not in its checkout.
        assert_eq!(
            pr_feedback_path(Path::new("/data"), "worktree:app/x", "app/x"),
            ::oo_hub::worktree_state_dir(Path::new("/data"), "app/x").join("pr-feedback.md")
        );
    }

    fn news_comment(author: &str) -> watch::NewsComment {
        watch::NewsComment {
            author: author.into(),
            body: format!("from {author}"),
            path: Some("a.rs".into()),
            line: Some(1),
            url: None,
        }
    }

    #[test]
    fn unsent_keeps_what_arrived_during_the_send() {
        let sent = PrNews {
            pr_url: "u".into(),
            comments: vec![news_comment("bob")],
            unread: true,
            ci_failed_head: Some("h1".into()),
            ci_failed: vec![watch::FailedCheck {
                name: "ci".into(),
                url: None,
            }],
            conflict_base: None,
        };
        // Nothing new: all of it was sent.
        assert!(unsent(&sent, &sent).is_empty());
        // A comment and a conflict came in while the logs were fetched.
        let mut now = sent.clone();
        now.comments.push(news_comment("ann"));
        now.conflict_base = Some("main".into());
        let left = unsent(&now, &sent);
        assert_eq!(left.comments, vec![news_comment("ann")]);
        assert!(!left.unread);
        assert_eq!(left.ci_failed_head, None);
        assert!(left.ci_failed.is_empty());
        assert_eq!(left.conflict_base.as_deref(), Some("main"));
        assert_eq!(left.pr_url, "u");
        // CI went red again on a new head: that is new.
        let mut now = sent.clone();
        now.ci_failed_head = Some("h2".into());
        let left = unsent(&now, &sent);
        assert_eq!(left.ci_failed_head.as_deref(), Some("h2"));
        assert_eq!(left.ci_failed.len(), 1);
        assert!(left.comments.is_empty());
    }

    /// A report for another PR reset the state while Send fetched CI logs:
    /// the new PR's news is not what was sent, even where it looks alike
    /// (the same base in conflict).
    #[test]
    fn a_send_for_one_pr_leaves_anothers_news() {
        let sent = PrNews {
            pr_url: "https://github.com/o/r/pull/10".into(),
            conflict_base: Some("main".into()),
            ..PrNews::default()
        };
        let now = MemberWatch {
            pr_url: "https://github.com/o/r/pull/11".into(),
            pending: PrNews {
                pr_url: "https://github.com/o/r/pull/11".into(),
                ..sent.clone()
            },
            ..MemberWatch::default()
        };
        assert_eq!(after_send(&now, &sent), None);
        // Still the same PR: what was sent is seen.
        let same_pr = PrNews { pr_url: now.pr_url.clone(), ..sent.clone() };
        let same = after_send(&now, &same_pr).unwrap();
        assert!(same.pending.is_empty());
        // News saved before its URL was kept: taken as this PR's.
        let legacy = PrNews { pr_url: String::new(), ..sent };
        assert!(after_send(&now, &legacy).is_some());
    }

    #[test]
    fn pr_gone_clears_pending() {
        let (pr, comments) = pr_with_comment_state();
        let mut members = HashMap::new();
        fold_report(&mut members, "w", "me", Ok(Some((pr, comments))));
        assert!(!members["w"].pending.is_empty());
        let before = members["w"].clone();
        let added = fold_report(&mut members, "w", "me", Ok(None));
        assert!(added.is_empty());
        assert!(members["w"].pending.is_empty());
        assert_eq!(members["w"].ci_announced_head, before.ci_announced_head);
        // A member never seen stays unknown.
        fold_report(&mut members, "x", "me", Ok(None));
        assert!(!members.contains_key("x"));
    }
}
