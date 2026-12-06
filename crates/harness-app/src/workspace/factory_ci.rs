//! The CI watch's decision: given the head commit the factory pushed and what
//! the forge reports for the PR, wait, call CI green or red, end the run on a
//! PR merged by hand, or stop the run; and the outputs and failure report a
//! finished watch records. No gpui and
//! no clock: the forge's answers are passed in, and the caller times the
//! polls and the reads.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use forge::{CheckStatus, HeadChecks, PrState};

use super::factory::forge_error_text;

/// How long a pushed head may have no checks at all before the PR is taken
/// to have no CI (or, with workflow files, CI that did not start).
pub(crate) const NO_CHECKS_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long after a push an all-passing set of checks must stand before it is
/// called green: a check from another workflow may register late.
pub(crate) const CI_SETTLE: Duration = Duration::from_secs(2 * 60);
/// How often the watch reads the PR's checks.
pub(crate) const CI_POLL: Duration = Duration::from_secs(30);
/// How long the watch waits for CI to finish before it gives up.
pub(crate) const CI_TIMEOUT: Duration = Duration::from_secs(120 * 60);
/// How long one read of the PR's checks may take before it counts as a
/// failed read: a hung `gh` must not hold the watch past [`CI_TIMEOUT`].
pub(crate) const CI_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a red watch waits for its failed logs before it reports the
/// failed checks without them.
pub(crate) const CI_LOGS_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// Why [`ci_decision`] stops a watch whose PR has workflow files but no checks.
pub(crate) const CI_DID_NOT_START: &str = "CI did not start on the PR";

/// Why [`ci_decision`] stops a watch whose PR was closed without merging.
pub(crate) const PR_CLOSED: &str = "the PR was closed without merging";

/// Why [`ci_decision`] stops a watch that found no PR.
pub(crate) const PR_NOT_FOUND: &str = "the PR was not found";

/// The note a watch that found its PR merged ends the run with.
pub(crate) const PR_MERGED_NOTE: &str = "the PR was merged";

/// The note a stacked item's PR is left a draft with when its CI did not run.
pub(crate) const NO_CI_STACKED_NOTE: &str =
    "CI did not run on this stacked PR; it runs once the PR below merges";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CiDecision {
    Wait,
    /// Every finished check passed (or was skipped); `no_ci` when there were
    /// no checks at all.
    Green { no_ci: bool },
    /// A stacked PR (an item above the first) whose CI did not start: many
    /// repositories run CI only on PRs into the default branch. The watch
    /// ends on its green route, recording `no_ci_stacked`, and deliver
    /// leaves the PR a draft.
    NoCiStacked,
    Red,
    /// The PR was merged (by hand, while the run watched it): there is
    /// nothing left to watch, mark ready or push, so the run ends,
    /// completed, whatever its checks say.
    Merged,
    Stop(String),
}

/// What to do now. `pushed` is the commit the factory pushed; `seen` is what
/// the forge last reported for the PR (`None`: no PR); `since_push` is how
/// long ago the push was; `has_workflows`: whether the worktree has GitHub
/// Actions workflow files, so a PR with no checks means CI did not start
/// rather than that the repo has none.
pub(crate) fn ci_decision(
    pushed: &str,
    seen: Option<&HeadChecks>,
    since_push: Duration,
    has_workflows: bool,
) -> CiDecision {
    let Some(seen) = seen else {
        return CiDecision::Stop(PR_NOT_FOUND.to_string());
    };
    match seen.state {
        PrState::Merged => return CiDecision::Merged,
        PrState::Closed => return CiDecision::Stop(PR_CLOSED.to_string()),
        PrState::Open | PrState::Draft => {}
    }
    let wait = || {
        if since_push >= CI_TIMEOUT {
            CiDecision::Stop(format!(
                "CI still running after {} min",
                CI_TIMEOUT.as_secs() / 60
            ))
        } else {
            CiDecision::Wait
        }
    };
    // Results on another head are for a commit we did not push: not trusted.
    if seen.head != pushed {
        return wait();
    }
    // GitHub runs no `pull_request` CI on a PR that does not merge.
    if seen
        .mergeable
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("CONFLICTING"))
    {
        return CiDecision::Stop("the PR has merge conflicts, so CI did not run".to_string());
    }
    if seen.checks.is_empty() {
        return if since_push < NO_CHECKS_AFTER {
            CiDecision::Wait
        } else if has_workflows {
            CiDecision::Stop(CI_DID_NOT_START.to_string())
        } else {
            CiDecision::Green { no_ci: true }
        };
    }
    if seen.checks.iter().any(|c| c.status == CheckStatus::Running) {
        return wait();
    }
    if seen.checks.iter().all(|c| c.status == CheckStatus::Skipped) {
        return CiDecision::Stop("CI skipped every check on the draft PR".to_string());
    }
    if seen.checks.iter().any(|c| c.status == CheckStatus::Fail) {
        return CiDecision::Red;
    }
    if since_push < CI_SETTLE {
        return CiDecision::Wait;
    }
    CiDecision::Green { no_ci: false }
}

/// Whether a read of the PR, made before the watch pushes, found it merged:
/// then nothing is pushed (a Retry of the watch, or a round of CI fixes,
/// after the PR was merged by hand must not push to its branch) and the run
/// ends as [`CiDecision::Merged`]. No PR, or a failed read, is not: the push
/// goes ahead and the watch's polls judge the PR, as before.
pub(crate) fn pr_merged(read: &Result<Option<HeadChecks>, forge::ForgeError>) -> bool {
    matches!(read, Ok(Some(seen)) if seen.state == PrState::Merged)
}

/// Whether the PR of a run with item number `item` is stacked, for its CI:
/// it is an item's above the first, and the PR is based (`base`, as gh
/// reads it) on a branch other than the repository's default branch
/// (`default`). An item whose PR Restack pointed at the default branch,
/// once the PR below merged, is not. When either is unknown it is, as it
/// was opened. Item 1 never is: its PR is opened on the default branch,
/// and `default` may be a guess (`git` falls back to `main`, `master` or
/// the current branch without `origin/HEAD`).
pub(crate) fn pr_stacked(item: Option<u32>, base: Option<&str>, default: Option<&str>) -> bool {
    if !item.is_some_and(|k| k > 1) {
        return false;
    }
    match (base.map(str::trim).filter(|b| !b.is_empty()), default) {
        (Some(base), Some(default)) => base != default,
        _ => true,
    }
}

/// [`ci_decision`]'s `decision` for a PR that is `stacked` (based on the
/// branch of the item below it): CI that did not start is
/// [`CiDecision::NoCiStacked`], not a stop. Any other decision, and every
/// decision for a PR that is not stacked, is unchanged.
pub(crate) fn stacked_decision(decision: CiDecision, stacked: bool) -> CiDecision {
    match decision {
        CiDecision::Stop(reason) if stacked && reason == CI_DID_NOT_START => {
            CiDecision::NoCiStacked
        }
        other => other,
    }
}

/// Whether a PR that changes `files` (every path, and where a renamed file
/// came from) changes the repository's GitHub Actions workflows: anything
/// under `.github/workflows/` at the repository's root.
pub(crate) fn touches_workflows(files: &[String]) -> bool {
    files.iter().any(|f| f.starts_with(".github/workflows/"))
}

/// Whether the watch takes the PR's repository to have workflow files, for
/// [`ci_decision`]: read from GitHub, on the PR's base branch as `read` (the
/// PR read before the push) names it, with `list` ([`forge::GhCli::base_has_workflows`]).
/// Never from the worktree, which the run's agent can change. When either
/// read fails it does: a PR with no checks then stops the watch as CI that
/// did not start, never passes as a repository with no CI.
pub(crate) fn base_workflows(
    read: &Result<Option<HeadChecks>, forge::ForgeError>,
    list: impl FnOnce(&str) -> Result<bool, forge::ForgeError>,
) -> bool {
    match read {
        Ok(Some(seen)) if !seen.base.trim().is_empty() => list(&seen.base).unwrap_or(true),
        _ => true,
    }
}

/// The Actions run id in `https://github.com/<o>/<r>/actions/runs/<id>/…`.
pub(crate) fn actions_run_id(url: &str) -> Option<u64> {
    let (_, tail) = url.split_once("/actions/runs/")?;
    let id = tail.split(['/', '?', '#']).next()?;
    id.parse().ok()
}

/// The most of a failed log's text a failure report keeps (its end).
pub(crate) const LOG_TAIL_BYTES: usize = 20 * 1024;

/// The last `n` lines of `text`, and no more than its last
/// [`LOG_TAIL_BYTES`] (cut on a character).
pub(crate) fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(n)..].join("\n");
    let mut cut = tail.len().saturating_sub(LOG_TAIL_BYTES);
    while !tail.is_char_boundary(cut) {
        cut += 1;
    }
    tail[cut..].to_string()
}

/// A check's status as the watch's outputs name it.
fn check_status_name(status: forge::CheckStatus) -> &'static str {
    match status {
        forge::CheckStatus::Pass => "pass",
        forge::CheckStatus::Fail => "fail",
        forge::CheckStatus::Running => "running",
        forge::CheckStatus::Skipped => "skipped",
    }
}

/// One poll of the CI watch: what the forge's read of the PR's head gave
/// (`None`: no answer within [`CI_READ_TIMEOUT`], a failed read like any
/// other), the PR's checks (empty when it reported none), and what that
/// means for the commit `pushed` `since_push` ago (`has_workflows`: see
/// [`ci_decision`]). A failed read is waited out (up to the watch's
/// timeout), except a missing or signed-out `gh`.
pub(crate) fn ci_read(
    read: Option<Result<Option<HeadChecks>, forge::ForgeError>>,
    pushed: &str,
    since_push: Duration,
    has_workflows: bool,
) -> (CiDecision, Vec<forge::CheckDetail>) {
    let read = read.unwrap_or_else(|| {
        Err(forge::ForgeError::CommandFailed {
            message: format!(
                "gh pr view did not answer within {} s",
                CI_READ_TIMEOUT.as_secs()
            ),
        })
    });
    match read {
        Ok(seen) => {
            let decision = ci_decision(pushed, seen.as_ref(), since_push, has_workflows);
            (decision, seen.map(|s| s.checks).unwrap_or_default())
        }
        Err(e @ forge::ForgeError::Unavailable) => {
            (CiDecision::Stop(forge_error_text(&e)), Vec::new())
        }
        // Deliberate: a read that keeps failing (gh errors, no network, no
        // answer) is given the whole timeout, then stops the run with the
        // forge's error.
        Err(e) if since_push >= CI_TIMEOUT => {
            (CiDecision::Stop(forge_error_text(&e)), Vec::new())
        }
        Err(e) => {
            log::warn!("factory CI watch: could not read the PR's checks: {e}");
            (CiDecision::Wait, Vec::new())
        }
    }
}

/// The error a red watch's failed logs give when they did not all come
/// within [`CI_LOGS_TIMEOUT`].
pub(crate) fn ci_logs_timed_out() -> forge::ForgeError {
    forge::ForgeError::CommandFailed {
        message: format!(
            "gh run view did not answer within {} min",
            CI_LOGS_TIMEOUT.as_secs() / 60
        ),
    }
}

/// The text of a red watch's `ci-failures.md`: each failed check's name,
/// link and the last 200 lines (at most 20 KB) of its Actions run's failed
/// log (fetched once per run).
/// `log` fetches a run's failed log.
pub(crate) fn ci_failures_text(
    checks: &[forge::CheckDetail],
    mut log: impl FnMut(u64) -> Result<String, forge::ForgeError>,
) -> String {
    let mut logs: HashMap<u64, String> = HashMap::new();
    let mut out = "# CI failures\n".to_string();
    for check in checks.iter().filter(|c| c.status == forge::CheckStatus::Fail) {
        let link = check.url.as_deref().unwrap_or("(no link)");
        let log = match check.url.as_deref().and_then(actions_run_id) {
            None => "No log: not a GitHub Actions run.".to_string(),
            Some(id) => logs
                .entry(id)
                .or_insert_with(|| match log(id) {
                    Ok(log) => format!("```text\n{}\n```", tail_lines(&log, 200)),
                    Err(e) => format!("No log: {}", forge_error_text(&e)),
                })
                .clone(),
        };
        out.push_str(&format!("\n## {}\n\n{link}\n\n{log}\n", check.name));
    }
    out
}

/// A watch's outputs: `outcome`, the pushed `commit`, each check's name,
/// status and link, a red watch's `failures`, and the note of a green
/// one with no CI.
pub(crate) fn ci_outputs(
    outcome: &str,
    commit: &str,
    checks: &[forge::CheckDetail],
    failures: Option<&str>,
    no_ci: bool,
) -> BTreeMap<String, serde_json::Value> {
    let list: Vec<serde_json::Value> = checks
        .iter()
        .map(|c| {
            serde_json::json!({
                "name": c.name,
                "status": check_status_name(c.status),
                "url": c.url,
            })
        })
        .collect();
    let mut outputs = BTreeMap::from([
        ("outcome".to_string(), serde_json::json!(outcome)),
        ("commit".to_string(), serde_json::json!(commit)),
        ("checks".to_string(), serde_json::Value::Array(list)),
    ]);
    if let Some(text) = failures {
        outputs.insert("failures".to_string(), serde_json::json!(text));
    }
    if no_ci {
        outputs.insert("note".to_string(), serde_json::json!("no CI checks"));
    }
    outputs
}

/// The outputs of a watch that found its PR (`pr_url`) merged: outcome
/// `merged`, the PR as `merged`, the note, the checks as last read, and the
/// `commit` the watch pushed (`None` when it found the PR merged before
/// pushing).
pub(crate) fn merged_outputs(
    pr_url: &str,
    commit: Option<&str>,
    checks: &[forge::CheckDetail],
) -> BTreeMap<String, serde_json::Value> {
    let mut outputs = ci_outputs("merged", commit.unwrap_or_default(), checks, None, false);
    if commit.is_none() {
        outputs.remove("commit");
    }
    outputs.insert("pr_url".to_string(), serde_json::json!(pr_url));
    outputs.insert("pr".to_string(), serde_json::json!("merged"));
    outputs.insert("note".to_string(), serde_json::json!(PR_MERGED_NOTE));
    outputs
}

/// The outputs of a stacked PR's watch whose CI did not run: green, with
/// `no_ci_stacked` set and the note deliver repeats.
pub(crate) fn no_ci_stacked_outputs(commit: &str) -> BTreeMap<String, serde_json::Value> {
    let mut outputs = ci_outputs("green", commit, &[], None, false);
    outputs.insert("no_ci_stacked".to_string(), serde_json::json!(true));
    outputs.insert("note".to_string(), serde_json::json!(NO_CI_STACKED_NOTE));
    outputs
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge::{CheckDetail, Forge};
    use std::path::Path;

    const MIN: Duration = Duration::from_secs(60);

    fn check(status: CheckStatus) -> CheckDetail {
        CheckDetail {
            name: "c".into(),
            status,
            url: None,
        }
    }

    fn seen(head: &str, state: PrState, checks: &[CheckStatus]) -> HeadChecks {
        HeadChecks {
            head: head.into(),
            base: "main".into(),
            state,
            mergeable: Some("MERGEABLE".into()),
            checks: checks.iter().copied().map(check).collect(),
        }
    }

    fn open(checks: &[CheckStatus]) -> HeadChecks {
        seen("abc", PrState::Draft, checks)
    }

    #[test]
    fn old_head_results_are_not_trusted() {
        let s = seen("old", PrState::Draft, &[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&s), 10 * MIN, false), CiDecision::Wait);
    }

    #[test]
    fn no_checks_after_five_minutes_is_green() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[])), 5 * MIN, false),
            CiDecision::Green { no_ci: true }
        );
    }

    #[test]
    fn no_checks_with_workflow_files_means_ci_did_not_start() {
        let stop = CiDecision::Stop("CI did not start on the PR".into());
        assert_eq!(ci_decision("abc", Some(&open(&[])), 5 * MIN, true), stop);
        assert_eq!(
            ci_decision("abc", Some(&open(&[])), 4 * MIN, true),
            CiDecision::Wait
        );
        // Checks that did appear are judged as ever.
        assert_eq!(
            ci_decision("abc", Some(&open(&[CheckStatus::Fail])), 5 * MIN, true),
            CiDecision::Red
        );
    }

    #[test]
    fn stacked_is_the_prs_base_not_the_items_number() {
        // Item 2 on item 1's branch is stacked; item 1 on main is not.
        assert!(pr_stacked(Some(2), Some("feat/big-1"), Some("main")));
        assert!(!pr_stacked(Some(1), Some("main"), Some("main")));
        // Item 2 retargeted onto main (the PR below merged) follows the
        // normal rule: CI that did not start stops it.
        assert!(!pr_stacked(Some(2), Some("main"), Some("main")));
        let no_checks = ci_decision("abc", Some(&open(&[])), 5 * MIN, true);
        assert_eq!(
            stacked_decision(no_checks, pr_stacked(Some(2), Some("main"), Some("main"))),
            CiDecision::Stop(CI_DID_NOT_START.into())
        );
        // Unknown base or default: as opened, item 2 and up are stacked.
        assert!(pr_stacked(Some(2), None, Some("main")));
        assert!(pr_stacked(Some(2), Some(" "), Some("main")));
        assert!(pr_stacked(Some(3), Some("feat/big-2"), None));
        assert!(!pr_stacked(Some(1), None, None));
        // Item 1 keeps the normal rule even when the default branch read is
        // a guess (the current branch, with no `origin/HEAD`).
        assert!(!pr_stacked(Some(1), Some("main"), Some("feat/big-1")));
        // A run that is not an item never is.
        assert!(!pr_stacked(None, Some("feat/other"), Some("main")));
    }

    #[test]
    fn stacked_items_without_ci_stay_drafts() {
        let no_checks = ci_decision("abc", Some(&open(&[])), 5 * MIN, true);
        // Item 1 keeps the rule: CI that did not start stops the run.
        assert_eq!(
            stacked_decision(no_checks.clone(), false),
            CiDecision::Stop(CI_DID_NOT_START.into())
        );
        // Items 2 and up end green, marked, for deliver to leave a draft.
        assert_eq!(stacked_decision(no_checks, true), CiDecision::NoCiStacked);
        let outputs = no_ci_stacked_outputs("abc");
        assert_eq!(outputs["outcome"], serde_json::json!("green"));
        assert_eq!(outputs["commit"], serde_json::json!("abc"));
        assert_eq!(outputs["no_ci_stacked"], serde_json::json!(true));
        assert_eq!(outputs["note"], serde_json::json!(NO_CI_STACKED_NOTE));
        // Every other decision is the same stacked or not.
        for d in [
            CiDecision::Wait,
            CiDecision::Red,
            CiDecision::Green { no_ci: true },
            CiDecision::Merged,
            CiDecision::Stop(PR_CLOSED.into()),
        ] {
            assert_eq!(stacked_decision(d.clone(), true), d);
        }
    }

    #[test]
    fn a_conflicting_pr_stops_the_run() {
        let stop = CiDecision::Stop("the PR has merge conflicts, so CI did not run".into());
        let mut s = open(&[]);
        s.mergeable = Some("CONFLICTING".into());
        assert_eq!(ci_decision("abc", Some(&s), MIN, false), stop);
        s.checks = vec![check(CheckStatus::Pass)];
        assert_eq!(ci_decision("abc", Some(&s), 10 * MIN, false), stop);
        // Reported on a head we did not push: that push may resolve it.
        s.head = "old".into();
        assert_eq!(ci_decision("abc", Some(&s), MIN, false), CiDecision::Wait);
        // Still computing, or not said: not a conflict.
        for mergeable in [Some("UNKNOWN"), None] {
            let mut s = open(&[CheckStatus::Pass]);
            s.mergeable = mergeable.map(String::from);
            assert_eq!(
                ci_decision("abc", Some(&s), 2 * MIN, false),
                CiDecision::Green { no_ci: false }
            );
        }
    }

    #[test]
    fn a_pr_changes_workflows_when_a_path_is_under_github_workflows() {
        let files = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        assert!(!touches_workflows(&[]));
        assert!(!touches_workflows(&files(&["src/main.rs", ".github/CODEOWNERS", "docs/.github/workflows/x.yml"])));
        assert!(!touches_workflows(&files(&[".github/workflows-old/ci.yml"])));
        assert!(touches_workflows(&files(&["src/main.rs", ".github/workflows/ci.yml"])));
        // A file moved out of the folder changes it too.
        assert!(touches_workflows(&files(&["ci.yml", ".github/workflows/ci.yml"])));
        assert!(touches_workflows(&files(&[".github/workflows/nested/x.yaml"])));
    }

    #[test]
    fn has_workflows_comes_from_the_base_branch_on_github() {
        let pr = |base: &str| -> Result<Option<HeadChecks>, forge::ForgeError> {
            Ok(Some(HeadChecks {
                head: "abc".into(),
                base: base.into(),
                state: PrState::Draft,
                mergeable: None,
                checks: Vec::new(),
            }))
        };
        let asked = std::cell::RefCell::new(Vec::new());
        let list = |answer: Result<bool, forge::ForgeError>| {
            let asked = &asked;
            move |base: &str| {
                asked.borrow_mut().push(base.to_string());
                answer
            }
        };
        assert!(!base_workflows(&pr("main"), list(Ok(false))));
        assert!(base_workflows(&pr("main"), list(Ok(true))));
        assert_eq!(*asked.borrow(), ["main", "main"]);
        // Not known: taken to have workflows.
        let failed = || Err(forge::ForgeError::CommandFailed { message: "HTTP 502".into() });
        assert!(base_workflows(&pr("main"), list(failed())));
        assert!(base_workflows(&pr(""), list(Ok(false))));
        assert!(base_workflows(&Ok(None), list(Ok(false))));
        assert!(base_workflows(&failed().map(|_: bool| None), list(Ok(false))));
    }

    #[test]
    fn no_checks_before_five_minutes_waits() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[])), 4 * MIN, false),
            CiDecision::Wait
        );
    }

    #[test]
    fn only_skipped_checks_stop_the_run() {
        assert_eq!(
            ci_decision("abc", Some(&open(&[CheckStatus::Skipped])), MIN, false),
            CiDecision::Stop("CI skipped every check on the draft PR".into())
        );
    }

    #[test]
    fn passed_and_skipped_is_green() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Pass, CheckStatus::Skipped])),
                2 * MIN, false
            ),
            CiDecision::Green { no_ci: false }
        );
    }

    #[test]
    fn green_waits_until_checks_settle() {
        let s = open(&[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&s), MIN, false), CiDecision::Wait);
        assert_eq!(
            ci_decision("abc", Some(&s), 2 * MIN, false),
            CiDecision::Green { no_ci: false }
        );
    }

    #[test]
    fn any_failure_after_all_finished_is_red() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Pass, CheckStatus::Fail])),
                MIN, false
            ),
            CiDecision::Red
        );
    }

    #[test]
    fn running_checks_wait_even_with_a_failure() {
        assert_eq!(
            ci_decision(
                "abc",
                Some(&open(&[CheckStatus::Fail, CheckStatus::Running])),
                MIN, false
            ),
            CiDecision::Wait
        );
    }

    #[test]
    fn a_closed_pr_stops_the_run() {
        assert_eq!(
            ci_decision("abc", None, MIN, false),
            CiDecision::Stop(PR_NOT_FOUND.into())
        );
        let stop = CiDecision::Stop(PR_CLOSED.into());
        for checks in [&[CheckStatus::Pass][..], &[CheckStatus::Running], &[]] {
            let s = seen("abc", PrState::Closed, checks);
            assert_eq!(ci_decision("abc", Some(&s), MIN, false), stop);
        }
        assert_eq!(PR_CLOSED, "the PR was closed without merging");
    }

    #[test]
    fn a_merged_pr_ends_the_watch_whatever_its_checks() {
        // Merged by hand mid-watch: CI running, failed, not started, on a
        // head we did not push, or past the deadline. None of it matters.
        let cases = [
            seen("abc", PrState::Merged, &[CheckStatus::Running]),
            seen("abc", PrState::Merged, &[CheckStatus::Fail]),
            seen("abc", PrState::Merged, &[CheckStatus::Pass]),
            seen("abc", PrState::Merged, &[]),
            seen("old", PrState::Merged, &[CheckStatus::Pass]),
        ];
        for s in &cases {
            assert_eq!(ci_decision("abc", Some(s), MIN, true), CiDecision::Merged);
            assert_eq!(ci_decision("abc", Some(s), 121 * MIN, true), CiDecision::Merged);
            assert_eq!(stacked_decision(ci_decision("abc", Some(s), MIN, true), true), CiDecision::Merged);
        }
        let read = ci_read(Some(Ok(Some(cases[0].clone()))), "abc", MIN, false);
        assert_eq!(read.0, CiDecision::Merged);
        assert_eq!(read.1, cases[0].checks);
    }

    #[test]
    fn a_merged_pr_is_not_pushed_to() {
        let read = |state| Ok(Some(seen("abc", state, &[])));
        assert!(pr_merged(&read(PrState::Merged)));
        for state in [PrState::Open, PrState::Draft, PrState::Closed] {
            assert!(!pr_merged(&read(state)));
        }
        // No PR, or a read that failed: the push goes ahead, as before, and
        // the watch's polls judge the PR.
        assert!(!pr_merged(&Ok(None)));
        assert!(!pr_merged(&Err(forge::ForgeError::CommandFailed {
            message: "gh: timeout".into(),
        })));
    }

    #[test]
    fn a_merged_watch_records_the_pr_and_says_so() {
        let checks = vec![check(CheckStatus::Running)];
        let outputs = merged_outputs(PR_URL, Some("abc"), &checks);
        assert_eq!(outputs["outcome"], serde_json::json!("merged"));
        assert_eq!(outputs["pr_url"], serde_json::json!(PR_URL));
        assert_eq!(outputs["pr"], serde_json::json!("merged"));
        assert_eq!(outputs["commit"], serde_json::json!("abc"));
        assert_eq!(outputs["note"], serde_json::json!(PR_MERGED_NOTE));
        assert_eq!(outputs["checks"][0]["status"], serde_json::json!("running"));
        assert!(!outputs.contains_key("failures"));
        // Found merged before the push: no commit was pushed.
        let outputs = merged_outputs(PR_URL, None, &[]);
        assert!(!outputs.contains_key("commit"));
        assert_eq!(outputs["checks"], serde_json::json!([]));
        assert_eq!(PR_MERGED_NOTE, "the PR was merged");
    }

    #[test]
    fn two_hours_of_waiting_stops_the_run() {
        let stop = CiDecision::Stop("CI still running after 120 min".into());
        let running = open(&[CheckStatus::Running]);
        assert_eq!(ci_decision("abc", Some(&running), 119 * MIN, false), CiDecision::Wait);
        assert_eq!(ci_decision("abc", Some(&running), 120 * MIN, false), stop);
        let old = seen("old", PrState::Draft, &[CheckStatus::Pass]);
        assert_eq!(ci_decision("abc", Some(&old), 120 * MIN, false), stop);
    }

    #[test]
    fn actions_run_id_reads_the_url() {
        assert_eq!(
            actions_run_id("https://github.com/o/r/actions/runs/12345/job/678"),
            Some(12345)
        );
        assert_eq!(
            actions_run_id("https://github.com/o/r/actions/runs/9"),
            Some(9)
        );
        assert_eq!(actions_run_id("https://ci.example/build/1"), None);
        assert_eq!(actions_run_id("https://github.com/o/r/actions/runs/x"), None);
    }

    #[test]
    fn tail_lines_keeps_the_last_n() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail_lines("a\nb", 200), "a\nb");
    }

    #[test]
    fn tail_lines_keeps_at_most_the_last_20_kb() {
        // Few lines, but long ones: the end is kept. 30,003 bytes, so the
        // 20 KB mark falls inside an `é`, and the cut moves past it.
        let long = format!("{}\nen", "é".repeat(15_000));
        let tail = tail_lines(&long, 200);
        assert_eq!(tail.len(), LOG_TAIL_BYTES - 1);
        assert!(tail.ends_with("é\nen"));
        assert!(long.ends_with(&tail));
        // A short log is untouched.
        assert_eq!(tail_lines("é\nb", 200), "é\nb");
    }

    const PR_URL: &str = "https://github.com/o/r/pull/7";

    #[test]
    fn a_red_poll_lists_every_failed_check_with_its_log() {
        use forge::{CheckDetail, CheckStatus, HeadChecks, PrState};
        let run_url = |id: u64| Some(format!("https://github.com/o/r/actions/runs/{id}/job/1"));
        let checks = vec![
            CheckDetail { name: "lint".into(), status: CheckStatus::Pass, url: run_url(1) },
            CheckDetail { name: "test (mac)".into(), status: CheckStatus::Fail, url: run_url(2) },
            CheckDetail { name: "test (win)".into(), status: CheckStatus::Fail, url: run_url(2) },
            CheckDetail {
                name: "deploy".into(),
                status: CheckStatus::Fail,
                url: Some("https://ci.example/9".into()),
            },
        ];
        let log: String = (1..=250).map(|n| format!("line {n}\n")).collect();
        let forge = CiForge {
            seen: std::sync::Mutex::new(vec![Ok(Some(HeadChecks {
                head: "abc".into(),
                base: "main".into(),
                state: PrState::Draft,
                mergeable: None,
                checks: checks.clone(),
            }))]),
            log,
            logs: Default::default(),
        };
        let wt = Path::new("/wt");
        let (decision, seen) = ci_read(Some(forge.pr_head_checks(wt, PR_URL)), "abc", MIN, false);
        assert_eq!(decision, CiDecision::Red);
        assert_eq!(seen, checks);
        let text = ci_failures_text(&seen, |id| forge.failed_log(wt, id));
        // One fetch per Actions run, whatever its number of failed checks.
        assert_eq!(forge.logs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!text.contains("lint"), "{text}");
        assert!(text.contains("## test (mac)\n\nhttps://github.com/o/r/actions/runs/2/job/1"), "{text}");
        assert!(text.contains("## test (win)"), "{text}");
        assert!(text.contains("## deploy\n\nhttps://ci.example/9\n\nNo log: not a GitHub Actions run."), "{text}");
        assert!(text.contains("line 51\n") && !text.contains("line 50\n"), "{text}");
        let outputs = ci_outputs("red", "abc", &seen, Some(&text), false);
        assert_eq!(outputs["outcome"], serde_json::json!("red"));
        assert_eq!(outputs["commit"], serde_json::json!("abc"));
        assert_eq!(outputs["failures"], serde_json::json!(text));
        assert_eq!(
            outputs["checks"][1],
            serde_json::json!({"name": "test (mac)", "status": "fail", "url": run_url(2)})
        );
        assert!(!outputs.contains_key("note"));
    }

    #[test]
    fn a_poll_error_waits_but_a_missing_pr_stops() {
        let read = |seen, since| ci_read(Some(seen), "abc", since, false).0;
        let failed = || {
            Err(forge::ForgeError::CommandFailed {
                message: "gh: timeout".into(),
            })
        };
        assert_eq!(read(failed(), MIN), CiDecision::Wait);
        assert_eq!(read(failed(), 120 * MIN), CiDecision::Stop("gh: timeout".into()));
        assert_eq!(
            read(Err(forge::ForgeError::Unavailable), MIN),
            CiDecision::Stop("the GitHub CLI (gh) is not installed or not signed in".into())
        );
        assert_eq!(read(Ok(None), MIN), CiDecision::Stop(PR_NOT_FOUND.into()));
    }

    #[test]
    fn a_read_that_does_not_answer_is_an_error_and_the_deadline_still_stops() {
        // No answer within the read's timeout: waited out like any failed read…
        assert_eq!(ci_read(None, "abc", MIN, false), (CiDecision::Wait, Vec::new()));
        // …until the watch's deadline, which a hung read cannot hold off.
        assert_eq!(
            ci_read(None, "abc", 120 * MIN, false).0,
            CiDecision::Stop("gh pr view did not answer within 60 s".into())
        );
        // An answer that is still waiting stops at the deadline too.
        let running = Ok(Some(open(&[CheckStatus::Running])));
        assert_eq!(
            ci_read(Some(running), "abc", 120 * MIN, false).0,
            CiDecision::Stop("CI still running after 120 min".into())
        );
        // A real result that lands just past the deadline stands.
        let passed = Ok(Some(open(&[CheckStatus::Pass])));
        assert_eq!(
            ci_read(Some(passed), "abc", 121 * MIN, false).0,
            CiDecision::Green { no_ci: false }
        );
    }

    #[test]
    fn failed_logs_that_do_not_come_leave_the_checks_listed() {
        let checks = vec![CheckDetail {
            name: "test".into(),
            status: CheckStatus::Fail,
            url: Some("https://github.com/o/r/actions/runs/2/job/1".into()),
        }];
        let text = ci_failures_text(&checks, |_| Err(ci_logs_timed_out()));
        assert!(
            text.contains(
                "## test\n\nhttps://github.com/o/r/actions/runs/2/job/1\n\n\
                 No log: gh run view did not answer within 3 min"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_green_with_no_ci_says_so() {
        let outputs = ci_outputs("green", "abc", &[], None, true);
        assert_eq!(outputs["note"], serde_json::json!("no CI checks"));
        assert_eq!(outputs["checks"], serde_json::json!([]));
        assert!(!outputs.contains_key("failures"));
        assert!(!ci_outputs("green", "abc", &[], None, false).contains_key("note"));
    }

    /// A forge that reports `seen` in turn for the PR's head and `log` for
    /// every failed log, counting the log fetches.
    struct CiForge {
        seen: std::sync::Mutex<Vec<Result<Option<forge::HeadChecks>, forge::ForgeError>>>,
        log: String,
        logs: std::sync::atomic::AtomicUsize,
    }

    impl Forge for CiForge {
        fn available(&self) -> bool {
            true
        }

        fn pr_for_branch(
            &self,
            _: &Path,
            _: &str,
        ) -> Result<Option<forge::PrInfo>, forge::ForgeError> {
            panic!("the watch never looks a PR up by branch")
        }

        fn checks_for_branch(
            &self,
            _: &Path,
            _: &str,
        ) -> Result<Vec<forge::CheckRun>, forge::ForgeError> {
            panic!("the watch reads the PR's head checks")
        }

        fn create_pr(
            &self,
            _: &Path,
            _: &forge::CreatePrRequest,
        ) -> Result<forge::PrInfo, forge::ForgeError> {
            panic!("the watch opens no PR")
        }

        fn pr_head_checks(
            &self,
            _: &Path,
            pr_url: &str,
        ) -> Result<Option<forge::HeadChecks>, forge::ForgeError> {
            assert_eq!(pr_url, PR_URL);
            self.seen.lock().unwrap().pop().expect("an unexpected poll")
        }

        fn failed_log(&self, _: &Path, run_id: u64) -> Result<String, forge::ForgeError> {
            assert_eq!(run_id, 2);
            self.logs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.log.clone())
        }
    }
}
