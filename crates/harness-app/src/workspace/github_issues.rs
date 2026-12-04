//! The GitHub side of New Task's ticket picker: whether `gh` is signed in,
//! the debounced search across the chosen projects, and which source a
//! query is meant for.

use std::path::PathBuf;
use std::time::Duration;

/// How long the picker waits after a keystroke before it searches.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// The most issues asked of one repo.
const LIST_LIMIT: u32 = 50;

/// The app's GitHub-issues state: whether `gh` is signed in (unknown until
/// read) and New Task's picker results.
#[derive(Default)]
pub(crate) struct GithubState {
    pub(crate) ready: Option<bool>,
    /// The picker's last results; `dirs[i]` is the repo directory
    /// `results[i]` came from, which reading that issue again must use.
    pub(crate) results: Vec<forge::Issue>,
    pub(crate) dirs: Vec<PathBuf>,
    /// Why a pick failed.
    pub(crate) note: Option<String>,
    /// What the last search was asked and how it went, for the note saying
    /// why it found nothing ([`github_note`]): that note depends on whether
    /// Linear lists rows by the time it is drawn.
    pub(crate) searched: Option<Searched>,
    /// A search or pick is under way.
    pub(crate) loading: bool,
    /// The latest search or pick: an answer to an older one is dropped.
    seq: u64,
}

/// A finished search: its query, and how many of the repos asked failed.
pub(crate) struct Searched {
    pub(crate) query: String,
    pub(crate) failed: usize,
    pub(crate) repos: usize,
}

impl GithubState {
    /// New Task opened or closed: nothing listed, and an answer still on its
    /// way is dropped.
    pub(crate) fn reset(&mut self) {
        self.seq += 1;
        self.results.clear();
        self.dirs.clear();
        self.note = None;
        self.searched = None;
        self.loading = false;
    }

    /// The note under the picker: why a pick failed, else why the search
    /// found nothing, unless `linear_listed` (Linear's rows are answer
    /// enough).
    pub(crate) fn shown_note(&self, label: &str, linear_listed: bool) -> Option<String> {
        if let Some(note) = &self.note {
            return Some(note.clone());
        }
        let s = self.searched.as_ref()?;
        github_note(&s.query, self.results.len(), s.failed, s.repos, label, linear_listed)
    }
}

/// Which sources a query is meant for.
pub(crate) struct Targets {
    pub(crate) linear: bool,
    pub(crate) github: bool,
}

/// `#123` can only be a GitHub issue and `ENG-5` only a Linear ticket;
/// anything else may be either.
pub(crate) fn query_targets(q: &str) -> Targets {
    let q = q.trim();
    if q.is_empty() {
        return Targets { linear: true, github: true };
    }
    if forge::issue_number_query(q).is_some() {
        return Targets { linear: false, github: true };
    }
    if linear::as_identifier(q).is_some() {
        return Targets { linear: true, github: false };
    }
    Targets { linear: true, github: true }
}

/// Why GitHub lists nothing: `None` when it listed something, or when
/// Linear did (its rows are answer enough; a project without a GitHub
/// remote fails every time, which isn't worth saying under them).
pub(crate) fn github_note(
    query: &str,
    found: usize,
    failed: usize,
    repos: usize,
    label: &str,
    linear_listed: bool,
) -> Option<String> {
    if found > 0 || linear_listed {
        return None;
    }
    // With no repos to ask, none failed.
    if repos > 0 && failed == repos {
        return Some("GitHub didn't answer for these projects (is gh signed in?).".to_string());
    }
    Some(if let Some(n) = forge::issue_number_query(query) {
        format!("No GitHub issue #{n}.")
    } else if query.is_empty() {
        format!("No open GitHub issues labelled “{label}”.")
    } else {
        "No GitHub issues match.".to_string()
    })
}

/// The repos' answers, in repo order, each issue once (by url) with the
/// directory it came from; for the factory label (an empty query) only the
/// open ones, since closed work isn't picked up again.
fn merge_results(query: &str, answers: Vec<(PathBuf, Vec<forge::Issue>)>) -> (Vec<forge::Issue>, Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    let mut issues = Vec::new();
    let mut dirs = Vec::new();
    for (dir, found) in answers {
        for issue in found {
            if (query.is_empty() && !issue.open) || !seen.insert(issue.url.clone()) {
                continue;
            }
            issues.push(issue);
            dirs.push(dir.clone());
        }
    }
    (issues, dirs)
}

/// The projects whose issues are searched: a worktree dialog's one project,
/// else the ones ticked.
fn search_repos(worktree_for: Option<&str>, chosen: &[String]) -> Vec<String> {
    match worktree_for {
        Some(one) => vec![one.to_string()],
        None => chosen.to_vec(),
    }
}

impl super::HarnessWorkspace {
    /// Read whether `gh` is signed in, off the UI thread.
    pub(crate) fn github_check_ready(&mut self, cx: &mut gpui::Context<Self>) {
        cx.spawn(async move |ws, cx| {
            let ready = cx.background_executor().spawn(async { forge::GhCli::new().authenticated() }).await;
            ws.update(cx, |ws, cx| {
                ws.github.ready = Some(ready);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The directories of the projects the dialog will create its task in.
    pub(crate) fn github_repo_dirs(&self) -> Vec<PathBuf> {
        let worktree_for = self.new_task.as_ref().and_then(|d| d.worktree_for.as_deref());
        search_repos(worktree_for, &self.new_task_repos)
            .into_iter()
            .filter_map(|n| self.data.repos.iter().find(|r| r.name == n))
            .map(|r| r.repo_root.clone())
            .collect()
    }

    /// Search the picker's query in the chosen projects' GitHub issues, a
    /// moment after the last keystroke; only when `gh` is signed in and New
    /// Task is open.
    pub(crate) fn github_search(&mut self, cx: &mut gpui::Context<Self>) {
        if self.github.ready != Some(true) {
            return;
        }
        let Some(dialog) = self.new_task.as_ref() else {
            return;
        };
        let query = dialog.ticket_query.read(cx).text(cx).trim().to_string();
        let label = self.prefs.linear_label.clone();
        let dirs = self.github_repo_dirs();
        self.github.seq += 1;
        let seq = self.github.seq;
        self.github.note = None;
        self.github.searched = None;
        if !query_targets(&query).github {
            // An identifier like ENG-5 is Linear's: no stale GitHub rows.
            self.github.results.clear();
            self.github.dirs.clear();
            self.github.loading = false;
            self.github_rows_replaced();
            cx.notify();
            return;
        }
        self.github.loading = true;
        cx.notify();
        cx.spawn(async move |ws, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            if ws.update(cx, |ws, _| ws.github.seq != seq).unwrap_or(true) {
                return;
            }
            let repos = dirs.len();
            let (q, l) = (query.clone(), label);
            let answers = cx
                .background_executor()
                .spawn(async move {
                    let gh = forge::GhCli::new();
                    dirs.into_iter()
                        .map(|dir| {
                            let found = if q.is_empty() {
                                gh.issue_list(&dir, Some(&l), None, LIST_LIMIT)
                            } else if let Some(n) = forge::issue_number_query(&q) {
                                gh.issue_view(&dir, n).map(|i| i.into_iter().collect())
                            } else {
                                gh.issue_list(&dir, None, Some(&q), LIST_LIMIT)
                            };
                            (dir, found.ok())
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            // A repo whose call failed is skipped.
            let failed = answers.iter().filter(|(_, found)| found.is_none()).count();
            let answers: Vec<_> = answers.into_iter().filter_map(|(dir, found)| Some((dir, found?))).collect();
            ws.update(cx, |ws, cx| {
                if ws.github.seq != seq {
                    return;
                }
                let (issues, dirs) = merge_results(&query, answers);
                ws.github.searched = Some(Searched { query, failed, repos });
                ws.github.results = issues;
                ws.github.dirs = dirs;
                ws.github.loading = false;
                ws.github_rows_replaced();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether New Task offers its ticket picker: Linear is signed in or gh
    /// is.
    pub(crate) fn ticket_sources(&self) -> bool {
        self.linear.signed_in == Some(true) || self.github.ready == Some(true)
    }

    /// GitHub's rows were replaced: a highlight on one of them goes back to
    /// the top (one on a Linear row stays), so Enter picks a row that is
    /// there and a new list starts at its first.
    fn github_rows_replaced(&mut self) {
        if self.linear.highlight >= self.linear.results.len() {
            self.linear.highlight = 0;
            self.linear.list_scroll.scroll_to_item(0);
        }
    }

    /// Pick GitHub result `i`: the issue is read in full (a listed one has
    /// no body) from the repo it came from, off the UI thread, then the
    /// dialog's name and brief take it ([`Self::apply_picked`]).
    pub(crate) fn github_pick(&mut self, i: usize, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        let (Some(issue), Some(dir)) = (self.github.results.get(i), self.github.dirs.get(i)) else {
            return;
        };
        let (number, dir) = (issue.number, dir.clone());
        self.github.seq += 1;
        let seq = self.github.seq;
        self.github.loading = true;
        self.github.note = None;
        cx.notify();
        cx.spawn_in(window, async move |ws, cx| {
            let at = dir.clone();
            let found = cx
                .background_executor()
                .spawn(async move { forge::GhCli::new().issue_view(&at, number) })
                .await;
            ws.update_in(cx, |ws, window, cx| {
                if ws.github.seq != seq {
                    return;
                }
                ws.github.loading = false;
                match found {
                    Ok(Some(issue)) => ws.apply_picked(super::linear::Picked::GitHub { issue, repo_dir: dir }, window, cx),
                    Ok(None) => ws.github.note = Some(format!("No GitHub issue #{number}.")),
                    Err(e) => ws.github.note = Some(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(url: &str, open: bool) -> forge::Issue {
        forge::Issue {
            repo: "o/r".into(),
            number: 1,
            title: "t".into(),
            body: String::new(),
            url: url.into(),
            labels: Vec::new(),
            open,
            assignee: None,
        }
    }

    #[test]
    fn targets_route_numbers_and_identifiers() {
        let t = query_targets("");
        assert!(t.linear && t.github);
        let t = query_targets("#5");
        assert!(!t.linear && t.github);
        let t = query_targets("ENG-5");
        assert!(t.linear && !t.github);
        let t = query_targets("login bug");
        assert!(t.linear && t.github);
    }

    #[test]
    fn github_note_only_when_nothing_else_listed() {
        assert_eq!(github_note("x", 0, 0, 1, "factory", true), None);
        assert_eq!(github_note("x", 2, 0, 1, "factory", false), None);
        assert_eq!(
            github_note("x", 0, 2, 2, "factory", false).as_deref(),
            Some("GitHub didn't answer for these projects (is gh signed in?).")
        );
        assert_eq!(github_note("#9", 0, 0, 1, "factory", false).as_deref(), Some("No GitHub issue #9."));
        assert_eq!(
            github_note("", 0, 0, 1, "factory", false).as_deref(),
            Some("No open GitHub issues labelled “factory”.")
        );
        assert_eq!(github_note("bug", 0, 0, 1, "factory", false).as_deref(), Some("No GitHub issues match."));
    }

    #[test]
    fn no_repos_is_not_gh_failing() {
        // Nothing was asked, so gh can't be blamed.
        assert_eq!(github_note("bug", 0, 0, 0, "factory", false).as_deref(), Some("No GitHub issues match."));
    }

    #[test]
    fn gh_failing_is_not_said_beside_linear_rows() {
        // A project without a GitHub remote always fails; Linear's rows stand alone.
        assert_eq!(github_note("bug", 0, 1, 1, "factory", true), None);
    }

    #[test]
    fn the_nothing_found_note_waits_on_linear() {
        let mut gh = GithubState {
            searched: Some(Searched { query: "bug".into(), failed: 0, repos: 1 }),
            ..Default::default()
        };
        assert_eq!(gh.shown_note("factory", false).as_deref(), Some("No GitHub issues match."));
        // Linear's rows, whenever they land, make it moot.
        assert_eq!(gh.shown_note("factory", true), None);
        // A failed pick is always said.
        gh.note = Some("No GitHub issue #5.".into());
        assert_eq!(gh.shown_note("factory", true).as_deref(), Some("No GitHub issue #5."));
        gh.reset();
        assert_eq!(gh.shown_note("factory", false), None);
    }

    #[test]
    fn a_worktree_dialog_searches_only_its_project() {
        let chosen = vec!["a".to_string(), "b".to_string()];
        assert_eq!(search_repos(Some("c"), &chosen), ["c"]);
        assert_eq!(search_repos(None, &chosen), ["a", "b"]);
    }

    #[test]
    fn merge_dedupes_by_url_and_keeps_the_repo_dir() {
        let a = (PathBuf::from("/a"), vec![issue("u1", true), issue("u2", false)]);
        let b = (PathBuf::from("/b"), vec![issue("u1", true), issue("u3", true)]);
        let (issues, dirs) = merge_results("bug", vec![a.clone(), b.clone()]);
        assert_eq!(issues.iter().map(|i| i.url.as_str()).collect::<Vec<_>>(), ["u1", "u2", "u3"]);
        assert_eq!(dirs, [PathBuf::from("/a"), PathBuf::from("/a"), PathBuf::from("/b")]);
        let (issues, _) = merge_results("", vec![a, b]);
        assert_eq!(issues.iter().map(|i| i.url.as_str()).collect::<Vec<_>>(), ["u1", "u3"]);
    }
}
