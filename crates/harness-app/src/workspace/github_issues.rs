//! The GitHub side of New Task's ticket picker: whether `gh` is signed in,
//! the debounced search across the chosen projects, and which source a
//! query is meant for.

use std::path::PathBuf;
use std::time::Duration;

/// How long the picker waits after a keystroke before it searches.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// The most issues asked of one repo.
const LIST_LIMIT: u32 = 50;

/// The app's GitHub-issues state: whether `gh` is installed and signed in
/// (unknown until read) and New Task's picker results.
#[derive(Default)]
pub(crate) struct GithubState {
    pub(crate) ready: Option<bool>,
    pub(crate) installed: Option<bool>,
    /// A readiness check is under way: opening New Task again doesn't start
    /// another.
    checking: bool,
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

    /// A Linear ticket was picked: drop the search or pick in flight, so its
    /// late answer can't replace that pick, and stop its spinner. The rows
    /// stay.
    pub(crate) fn cancel(&mut self) {
        self.seq += 1;
        self.loading = false;
    }

    /// The note under the picker: why a pick failed, else why the search
    /// found nothing, unless `linear_listed` (Linear's rows are answer
    /// enough). With `linear_signed_in`, Linear is searched for the query
    /// too unless it is a `#123`.
    pub(crate) fn shown_note(&self, label: &str, linear_listed: bool, linear_signed_in: bool) -> Option<String> {
        if let Some(note) = &self.note {
            return Some(note.clone());
        }
        let s = self.searched.as_ref()?;
        let linear_source = linear_signed_in && query_targets(&s.query, true).linear;
        github_note(&s.query, self.results.len(), s.failed, s.repos, label, linear_listed, linear_source)
    }

    /// A readiness check came back; true when gh has just become ready (it
    /// wasn't before), which is when an open New Task should search it.
    fn checked(&mut self, installed: bool, ready: bool) -> bool {
        self.checking = false;
        let became = ready && self.ready != Some(true);
        self.installed = Some(installed);
        self.ready = Some(ready);
        became
    }
}

/// Which sources a query is meant for.
pub(crate) struct Targets {
    pub(crate) linear: bool,
    pub(crate) github: bool,
}

/// `#123` can only be a GitHub issue and `ENG-5` only a Linear ticket;
/// anything else may be either. Without `linear_signed_in`, an `ENG-5`
/// (or `bug 5`, which reads as `BUG-5`) is searched for as GitHub text:
/// sent to a Linear that isn't searched, it would just find nothing.
pub(crate) fn query_targets(q: &str, linear_signed_in: bool) -> Targets {
    let q = q.trim();
    if q.is_empty() {
        return Targets { linear: true, github: true };
    }
    if forge::issue_number_query(q).is_some() {
        return Targets { linear: false, github: true };
    }
    if linear_signed_in && linear::as_identifier(q).is_some() {
        return Targets { linear: true, github: false };
    }
    Targets { linear: true, github: true }
}

/// Why GitHub lists nothing: `None` when it listed something, or when
/// Linear did (its rows are answer enough). That GitHub didn't answer is
/// only said when Linear isn't searched too (`linear_source`): a project
/// without a GitHub remote fails every time, which isn't worth saying
/// beside Linear's rows or its own "nothing found".
pub(crate) fn github_note(
    query: &str,
    found: usize,
    failed: usize,
    repos: usize,
    label: &str,
    linear_listed: bool,
    linear_source: bool,
) -> Option<String> {
    if found > 0 || linear_listed {
        return None;
    }
    // With no repos to ask, none failed.
    if repos > 0 && failed == repos {
        // Not "nothing matches" either: no search answered to say so.
        return (!linear_source).then(|| "GitHub didn't answer for these projects.".to_string());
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

/// The answers to merge, in order: every repo's first call, then every
/// repo's second (for a bare number, the issue it names ahead of the text
/// search's); and how many repos failed, those whose every call did (a
/// number looked up is an answer even with the search down).
fn gather(answers: Vec<(PathBuf, Vec<Option<Vec<forge::Issue>>>)>) -> (Vec<(PathBuf, Vec<forge::Issue>)>, usize) {
    let failed = answers.iter().filter(|(_, calls)| calls.iter().all(Option::is_none)).count();
    let rounds = answers.iter().map(|(_, calls)| calls.len()).max().unwrap_or(0);
    let mut answers: Vec<_> = answers.into_iter().map(|(dir, calls)| (dir, calls.into_iter())).collect();
    let mut merged = Vec::new();
    for _ in 0..rounds {
        for (dir, calls) in &mut answers {
            if let Some(Some(found)) = calls.next() {
                merged.push((dir.clone(), found));
            }
        }
    }
    (merged, failed)
}

/// Whether the dialog searches tickets and issues at all: New Task does;
/// a project's New worktree form (`worktree_for`) shows no ticket picker,
/// so it searches nothing.
pub(crate) fn tickets_searched(worktree_for: Option<&str>) -> bool {
    worktree_for.is_none()
}

impl super::HarnessWorkspace {
    /// Read whether `gh` is installed and signed in, off the UI thread;
    /// nothing once it is. Called again as New Task or Settings opens, so
    /// a launch while offline, or a `gh auth login` since, is caught up on.
    pub(crate) fn github_check_ready(&mut self, cx: &mut gpui::Context<Self>) {
        if self.github.checking || self.github.ready == Some(true) {
            return;
        }
        self.github.checking = true;
        cx.spawn(async move |ws, cx| {
            let (installed, ready) = cx
                .background_executor()
                .spawn(async {
                    let gh = forge::GhCli::new();
                    (forge::Forge::available(&gh), gh.authenticated())
                })
                .await;
            ws.update(cx, |ws, cx| {
                // The dialog opened before gh was ready lists no issues yet.
                if ws.github.checked(installed, ready) && ws.new_task.is_some() {
                    ws.github_search(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The directories of the projects the dialog will create its task in.
    pub(crate) fn github_repo_dirs(&self) -> Vec<PathBuf> {
        self.new_task_repos
            .iter()
            .filter_map(|n| self.data.repos.iter().find(|r| &r.name == n))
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
        let Some(dialog) = self
            .new_task
            .as_ref()
            .filter(|d| tickets_searched(d.worktree_for.as_deref()))
        else {
            return;
        };
        let query = dialog.ticket_query.read(cx).text(cx).trim().to_string();
        let label = self.prefs.linear_label.clone();
        let dirs = self.github_repo_dirs();
        self.github.seq += 1;
        let seq = self.github.seq;
        self.github.note = None;
        self.github.searched = None;
        if !query_targets(&query, self.linear.signed_in == Some(true)).github {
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
                    let view = |dir: &PathBuf, n| gh.issue_view(dir, n).map(|i| i.into_iter().collect()).ok();
                    let search = |dir: &PathBuf| gh.issue_list(dir, None, Some(&q), LIST_LIMIT).ok();
                    dirs.into_iter()
                        .map(|dir| {
                            let calls = if q.is_empty() {
                                vec![gh.issue_list(&dir, Some(&l), None, LIST_LIMIT).ok()]
                            } else if let Some(n) = forge::issue_number_query(&q) {
                                vec![view(&dir, n)]
                            } else if let Some(n) = forge::bare_number_query(&q) {
                                // `123` may be an issue's number or text in one.
                                vec![view(&dir, n), search(&dir)]
                            } else {
                                vec![search(&dir)]
                            };
                            (dir, calls)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            // A call that failed is skipped.
            let (answers, failed) = gather(answers);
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
        // One pick at a time across both sources: the later click wins.
        self.linear.cancel();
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

    /// A Linear pick cancels GitHub's search or pick: its answer is dropped
    /// and its spinner stops, while its rows stay.
    #[test]
    fn cancel_drops_the_answer_in_flight() {
        let mut github = GithubState { loading: true, results: vec![issue("u", true)], ..Default::default() };
        let seq = github.seq;
        github.cancel();
        assert_ne!(github.seq, seq);
        assert!(!github.loading);
        assert_eq!(github.results.len(), 1);
    }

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
        let t = query_targets("", true);
        assert!(t.linear && t.github);
        let t = query_targets("#5", true);
        assert!(!t.linear && t.github);
        let t = query_targets("ENG-5", true);
        assert!(t.linear && !t.github);
        let t = query_targets("login bug", true);
        assert!(t.linear && t.github);
        // A bare number is GitHub's issue number and Linear's text alike.
        let t = query_targets("123", true);
        assert!(t.linear && t.github);
    }

    #[test]
    fn identifiers_go_to_github_text_while_linear_is_signed_out() {
        for q in ["ENG-5", "bug 5"] {
            let t = query_targets(q, false);
            assert!(t.github, "{q}");
        }
        let t = query_targets("#5", false);
        assert!(!t.linear && t.github);
    }

    #[test]
    fn github_note_only_when_nothing_else_listed() {
        assert_eq!(github_note("x", 0, 0, 1, "factory", true, true), None);
        assert_eq!(github_note("x", 2, 0, 1, "factory", false, false), None);
        assert_eq!(
            github_note("x", 0, 2, 2, "factory", false, false).as_deref(),
            Some("GitHub didn't answer for these projects.")
        );
        assert_eq!(github_note("#9", 0, 0, 1, "factory", false, false).as_deref(), Some("No GitHub issue #9."));
        assert_eq!(
            github_note("", 0, 0, 1, "factory", false, false).as_deref(),
            Some("No open GitHub issues labelled “factory”.")
        );
        assert_eq!(github_note("bug", 0, 0, 1, "factory", false, false).as_deref(), Some("No GitHub issues match."));
        assert_eq!(github_note("123", 0, 0, 1, "factory", false, false).as_deref(), Some("No GitHub issues match."));
    }

    #[test]
    fn no_repos_is_not_gh_failing() {
        // Nothing was asked, so gh can't be blamed.
        assert_eq!(github_note("bug", 0, 0, 0, "factory", false, false).as_deref(), Some("No GitHub issues match."));
    }

    #[test]
    fn gh_failing_is_not_said_beside_linear_rows() {
        // A project without a GitHub remote always fails; Linear's rows stand alone.
        assert_eq!(github_note("bug", 0, 1, 1, "factory", true, true), None);
    }

    #[test]
    fn gh_failing_is_not_said_while_linear_is_searched() {
        // Linear found nothing and says so; GitHub failing adds nothing,
        // and "nothing matches" would claim a search that never answered.
        assert_eq!(github_note("bug", 0, 1, 1, "factory", false, true), None);
        assert_eq!(github_note("", 0, 1, 1, "factory", false, true), None);
    }

    #[test]
    fn the_nothing_found_note_waits_on_linear() {
        let mut gh = GithubState {
            searched: Some(Searched { query: "bug".into(), failed: 0, repos: 1 }),
            ..Default::default()
        };
        assert_eq!(gh.shown_note("factory", false, true).as_deref(), Some("No GitHub issues match."));
        // Linear's rows, whenever they land, make it moot.
        assert_eq!(gh.shown_note("factory", true, true), None);
        // A failed pick is always said.
        gh.note = Some("No GitHub issue #5.".into());
        assert_eq!(gh.shown_note("factory", true, true).as_deref(), Some("No GitHub issue #5."));
        gh.reset();
        assert_eq!(gh.shown_note("factory", false, true), None);
    }

    #[test]
    fn gh_failing_is_said_when_linear_is_not_searched() {
        let failing = |query: &str| GithubState {
            searched: Some(Searched { query: query.into(), failed: 1, repos: 1 }),
            ..Default::default()
        };
        let said = Some("GitHub didn't answer for these projects.");
        assert_eq!(failing("bug").shown_note("factory", false, true), None);
        assert_eq!(failing("bug").shown_note("factory", false, false).as_deref(), said);
        // `#5` isn't Linear's to search, so nothing else would be said.
        assert_eq!(failing("#5").shown_note("factory", false, true).as_deref(), said);
    }

    #[test]
    fn a_check_says_when_gh_became_ready() {
        let mut gh = GithubState {
            checking: true,
            ..GithubState::default()
        };
        assert!(!gh.checked(true, false));
        assert_eq!((gh.installed, gh.ready, gh.checking), (Some(true), Some(false), false));
        assert!(gh.checked(true, true));
        assert!(!gh.checked(true, true));
        let mut missing = GithubState::default();
        assert!(!missing.checked(false, false));
        assert_eq!(missing.installed, Some(false));
        // Closing New Task forgets results, not what gh is.
        gh.reset();
        assert_eq!((gh.installed, gh.ready), (Some(true), Some(true)));
    }

    #[test]
    fn gather_puts_numbers_first_and_fails_only_a_repo_that_never_answered() {
        let (a, b, c) = (PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/c"));
        let (answers, failed) = gather(vec![
            (a.clone(), vec![None, Some(vec![issue("a-search", true)])]),
            (b.clone(), vec![Some(vec![issue("b-123", true)]), None]),
            (c.clone(), vec![None, None]),
        ]);
        assert_eq!(failed, 1);
        let urls: Vec<_> = answers.iter().map(|(d, f)| (d.clone(), f[0].url.clone())).collect();
        assert_eq!(urls, [(b, "b-123".to_string()), (a, "a-search".to_string())]);
        let (answers, failed) = gather(vec![(PathBuf::from("/a"), vec![None])]);
        assert!(answers.is_empty());
        assert_eq!(failed, 1);
    }

    #[test]
    fn a_number_found_in_the_search_too_is_listed_once_first() {
        let n = issue("u123", true);
        let (answers, _) = gather(vec![(PathBuf::from("/a"), vec![Some(vec![n.clone()]), Some(vec![issue("u1", true), n])])]);
        let (issues, _) = merge_results("123", answers);
        assert_eq!(issues.iter().map(|i| i.url.as_str()).collect::<Vec<_>>(), ["u123", "u1"]);
    }

    #[test]
    fn a_worktree_form_searches_no_tickets() {
        assert!(!tickets_searched(Some("app")));
        assert!(tickets_searched(None));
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
