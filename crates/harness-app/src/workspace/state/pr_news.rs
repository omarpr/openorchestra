//! The PR watcher's side of the workspace: which PRs to watch, and what a
//! report from the watcher thread does to a member's state.

use super::*;
use crate::workspace::pr_watch::{self as watch, MemberWatch, PrNews};
use forge::{PrState, WatchReport, WatchTarget};

/// The PRs to watch: those of the members of the tasks given (the active
/// ones) whose PR is open or draft and has a URL, minus members `owned`
/// says a factory run has. `pr_of(member)` is the member's PR, by whatever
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

/// Fold a watcher result into one task's member states. Returns what was
/// added (empty for a failed look, a gone PR, or nothing new). A failed look
/// leaves the state untouched; a gone PR clears what is pending.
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
    /// watcher) clears its member's pending news. No status changes nothing.
    pub(crate) fn clear_closed_pr_news(&mut self, cx: &mut Context<Self>) {
        let mut changed = Vec::new();
        for task in self.task_store.active() {
            let Some(members) = self.pr_watch.get_mut(&task.slug) else {
                continue;
            };
            let mut touched = false;
            for m in &task.members {
                let pr_state = self
                    .manager
                    .registry
                    .get(&m.worktree_id)
                    .and_then(|w| self.forge_status.get(&w.repo_root)?.get(&m.branch))
                    .and_then(|s| s.pr.as_ref())
                    .map(|pr| pr.state);
                let cleared = members
                    .get(&m.worktree_id)
                    .and_then(|s| watch::cleared_when_closed(s, pr_state));
                if let Some(c) = cleared {
                    members.insert(m.worktree_id.clone(), c);
                    touched = true;
                }
            }
            if touched {
                changed.push((task.slug.clone(), members.clone()));
            }
        }
        for (slug, snapshot) in changed {
            queue_save(watch::pr_watch_path(&self.data_dir, &slug), snapshot, cx);
        }
    }

    /// The PRs the watcher should look at now.
    pub(crate) fn watch_targets(&self) -> Vec<WatchTarget> {
        watch_targets_from(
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
        )
    }

    pub(crate) fn sync_pr_watch(&self) {
        if let Some(watcher) = &self.pr_watcher {
            watcher.set_targets(self.watch_targets());
        }
    }

    pub(crate) fn apply_pr_watch(&mut self, report: WatchReport, cx: &mut Context<Self>) {
        let Some((slug, worktree_id)) = report.key.split_once('/') else {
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
        if let Some(label) = watch::news_label(&added) {
            let task = self.task_store.get(&slug);
            let name = task.map_or(slug.clone(), |t| t.name.clone());
            let repo = task
                .and_then(|t| t.members.iter().find(|m| m.worktree_id == worktree_id))
                .map(|m| m.repo.clone())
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

    // Read by the chip (a later task).
    #[allow(dead_code)]
    /// What is pending on a member's PR, when there is something.
    pub(crate) fn pr_news(&self, slug: &str, worktree_id: &str) -> Option<&PrNews> {
        let news = &self.pr_watch.get(slug)?.get(worktree_id)?.pending;
        (!news.is_empty()).then_some(news)
    }

    #[allow(dead_code)]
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
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::{CheckDetail, CheckStatus, PrWatch, ReviewComment};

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
