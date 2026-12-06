//! Parsing tests for the GhCli backend against recorded gh output fixtures.
//!
//! gh is NOT installed in CI for these tests — a `FakeRunner` plays back
//! canned stdout/stderr/exit codes.
//!
//! `fixtures/` holds hand-authored output covering every branch of the parser;
//! `fixtures/live/` holds *verbatim* output captured from gh 2.95.0 against
//! public repos, which is what retires the "fixture-verified only" half of R7
//! (see docs/archive/m1-gh-verification.md). The hand-authored shapes were confirmed
//! byte-for-byte compatible with the live capture during that pass.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;

use forge::{
    repo_of_pr_url, CheckStatus, CommandOutput, CommandRunner, CreatePrRequest, Forge, ForgeError,
    GhCli, MergeMethod, MergeOutcome, PrState,
};

const PR_OPEN: &str = include_str!("../fixtures/pr_open.json");
const PR_DRAFT: &str = include_str!("../fixtures/pr_draft.json");
const PR_MERGED: &str = include_str!("../fixtures/pr_merged.json");
const PR_CLOSED: &str = include_str!("../fixtures/pr_closed.json");
const CHECKS_MIXED: &str = include_str!("../fixtures/checks_mixed.json");
const CHECKS_PASS: &str = include_str!("../fixtures/checks_pass.json");
const CHECKS_UNKNOWN_BUCKET: &str = include_str!("../fixtures/checks_unknown_bucket.json");
const ISSUE_LIST: &str = include_str!("../fixtures/issue_list.json");
const ISSUE_VIEW: &str = include_str!("../fixtures/issue_view.json");
const PR_WATCH: &str = include_str!("../fixtures/pr_watch.json");
const PR_REVIEW_COMMENTS: &str = include_str!("../fixtures/pr_review_comments.json");
const REPO_MERGE_METHODS: &str = include_str!("../fixtures/repo_merge_methods.json");
const GARBAGE: &str = include_str!("../fixtures/garbage.txt");

/// Plays back recorded outputs keyed by the joined argument list.
struct FakeRunner {
    /// Each command's answers, in the order they are given.
    responses: Mutex<HashMap<String, Vec<io::Result<CommandOutput>>>>,
    /// When true, `gh --version` succeeds (gh "installed").
    gh_present: bool,
}

impl FakeRunner {
    fn new(gh_present: bool) -> Self {
        FakeRunner {
            responses: Mutex::new(HashMap::new()),
            gh_present,
        }
    }

    fn record(self, args: &str, out: io::Result<CommandOutput>) -> Self {
        self.responses
            .lock()
            .unwrap()
            .entry(args.to_string())
            .or_default()
            .push(out);
        self
    }

    fn ok(self, args: &str, code: i32, stdout: &str, stderr: &str) -> Self {
        self.record(
            args,
            Ok(CommandOutput {
                status: Some(code),
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            }),
        )
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, _cwd: Option<&Path>, program: &str, args: &[&str]) -> io::Result<CommandOutput> {
        assert_eq!(program, "gh", "only gh should ever be invoked");
        if args == ["--version"] {
            return if self.gh_present {
                Ok(CommandOutput {
                    status: Some(0),
                    stdout: "gh version 2.62.0 (2026-01-01)\n".into(),
                    stderr: String::new(),
                })
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "gh: command not found",
                ))
            };
        }
        let key = args.join(" ");
        let mut responses = self.responses.lock().unwrap();
        match responses.get_mut(&key) {
            Some(answers) if !answers.is_empty() => answers.remove(0),
            _ => panic!("unexpected command: gh {key}"),
        }
    }
}

fn repo() -> &'static Path {
    Path::new("/repos/openorchestra")
}

const VIEW_ARGS: &str =
    "pr list --head feat/nav --author @me --state all --json number,state,isDraft,title,url";
const CHECKS_ARGS: &str = "pr checks --json name,state,bucket -- feat/nav";

// ---- pr_for_branch ---------------------------------------------------------

#[test]
fn open_pr_parses() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, PR_OPEN, ""));
    let pr = gh.pr_for_branch(repo(), "feat/nav").unwrap().unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.title, "Add worktree navigation sidebar");
    assert_eq!(
        pr.url.as_deref(),
        Some("https://github.com/example/openorchestra/pull/128")
    );
}

#[test]
fn draft_pr_parses() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, PR_DRAFT, ""));
    let pr = gh.pr_for_branch(repo(), "feat/nav").unwrap().unwrap();
    assert_eq!(pr.number, 131);
    assert_eq!(pr.state, PrState::Draft);
}

#[test]
fn merged_pr_parses() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, PR_MERGED, ""));
    let pr = gh.pr_for_branch(repo(), "feat/nav").unwrap().unwrap();
    assert_eq!(pr.state, PrState::Merged);
}

#[test]
fn closed_pr_parses() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, PR_CLOSED, ""));
    let pr = gh.pr_for_branch(repo(), "feat/nav").unwrap().unwrap();
    assert_eq!(pr.state, PrState::Closed);
}

#[test]
fn no_pr_found_is_none() {
    // `gh pr list --head` reports "no PR" as an empty array on exit 0 — no
    // stderr-string matching required, unlike `gh pr view`.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, "[]", ""));
    assert_eq!(gh.pr_for_branch(repo(), "feat/nav").unwrap(), None);
}

#[test]
fn other_gh_failure_is_command_failed() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        VIEW_ARGS,
        1,
        "",
        "HTTP 401: Bad credentials (https://api.github.com/graphql)\n",
    ));
    assert!(matches!(
        gh.pr_for_branch(repo(), "feat/nav"),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn garbage_pr_output_is_parse_error_not_panic() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, GARBAGE, ""));
    assert!(matches!(
        gh.pr_for_branch(repo(), "feat/nav"),
        Err(ForgeError::Parse { .. })
    ));
}

#[test]
fn unknown_pr_state_is_parse_error() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        VIEW_ARGS,
        0,
        r#"{"number":1,"state":"LOCKED","isDraft":false,"title":"x"}"#,
        "",
    ));
    assert!(matches!(
        gh.pr_for_branch(repo(), "feat/nav"),
        Err(ForgeError::Parse { .. })
    ));
}

// ---- checks_for_branch -----------------------------------------------------

#[test]
fn mixed_checks_parse_with_bucket_mapping() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(CHECKS_ARGS, 1, CHECKS_MIXED, ""));
    let checks = gh.checks_for_branch(repo(), "feat/nav").unwrap();
    let by_name: HashMap<&str, CheckStatus> =
        checks.iter().map(|c| (c.name.as_str(), c.status)).collect();
    assert_eq!(by_name["build (ubuntu-latest)"], CheckStatus::Pass);
    assert_eq!(by_name["test (macos-latest)"], CheckStatus::Fail);
    assert_eq!(by_name["clippy"], CheckStatus::Running);
    assert_eq!(by_name["deploy-preview"], CheckStatus::Running);
    assert_eq!(by_name["docs"], CheckStatus::Skipped);
    assert_eq!(by_name["nightly"], CheckStatus::Fail); // bucket "cancel"
    assert_eq!(checks.len(), 6);
}

#[test]
fn passing_checks_parse_even_with_pending_exit_code_8() {
    // gh's human output exits 8 while checks are pending (and 1 when any check
    // fails). With `--json` it exits 0 either way — verified against gh 2.95.0,
    // docs/archive/m1-gh-verification.md §4 — but the parser must not depend on either
    // convention, so feed it the pessimistic case.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(CHECKS_ARGS, 8, CHECKS_PASS, ""));
    let checks = gh.checks_for_branch(repo(), "feat/nav").unwrap();
    assert_eq!(checks.len(), 2);
    assert!(checks.iter().all(|c| c.status == CheckStatus::Pass));
}

#[test]
fn unknown_bucket_falls_back_to_state() {
    let gh =
        GhCli::with_runner(FakeRunner::new(true).ok(CHECKS_ARGS, 0, CHECKS_UNKNOWN_BUCKET, ""));
    let checks = gh.checks_for_branch(repo(), "feat/nav").unwrap();
    assert_eq!(checks[0].status, CheckStatus::Pass); // state SUCCESS
    assert_eq!(checks[1].status, CheckStatus::Running); // unknown everything
}

#[test]
fn no_checks_reported_is_empty() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        CHECKS_ARGS,
        1,
        "",
        "no checks reported on the 'feat/nav' branch\n",
    ));
    assert_eq!(gh.checks_for_branch(repo(), "feat/nav").unwrap(), vec![]);
}

#[test]
fn no_pr_for_checks_is_empty() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        CHECKS_ARGS,
        1,
        "",
        "no pull requests found for branch \"feat/nav\"\n",
    ));
    assert_eq!(gh.checks_for_branch(repo(), "feat/nav").unwrap(), vec![]);
}

#[test]
fn garbage_checks_output_is_error_not_panic() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(CHECKS_ARGS, 0, GARBAGE, ""));
    assert!(gh.checks_for_branch(repo(), "feat/nav").is_err());
}

// ---- live capture from gh 2.95.0 (M1 / R7) ---------------------------------
//
// Verbatim stdout from a real, authenticated gh against public repos. These
// exist so a future gh output change breaks a test instead of a badge.

const LIVE_PR_OPEN: &str = include_str!("../fixtures/live/pr_list_head_open.json");
const LIVE_PR_DRAFT: &str = include_str!("../fixtures/live/pr_list_head_draft.json");
const LIVE_PR_MERGED: &str = include_str!("../fixtures/live/pr_list_head_merged.json");
const LIVE_PR_CLOSED: &str = include_str!("../fixtures/live/pr_list_head_closed.json");
/// A PR opened from a **fork** — the case `gh pr view <branch>` cannot see at
/// all (M1 §5). This fixture is why `pr_for_branch` uses `gh pr list --head`.
const LIVE_PR_FORK: &str = include_str!("../fixtures/live/pr_list_head_fork.json");
/// `gh pr list --head` on a branch with no PR: an empty array, exit 0.
const LIVE_PR_NONE: &str = include_str!("../fixtures/live/pr_list_head_none.json");
const LIVE_CHECKS_MIXED: &str = include_str!("../fixtures/live/pr_checks_pass_fail_skipping.json");
const LIVE_CHECKS_PENDING: &str = include_str!("../fixtures/live/pr_checks_pending.json");

fn live_pr(stdout: &str) -> forge::PrInfo {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, stdout, ""));
    gh.pr_for_branch(repo(), "feat/nav").unwrap().unwrap()
}

fn live_checks(stdout: &str) -> Vec<CheckStatus> {
    // gh exits 0 for --json regardless of check outcome (verification §4).
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(CHECKS_ARGS, 0, stdout, ""));
    gh.checks_for_branch(repo(), "feat/nav")
        .unwrap()
        .into_iter()
        .map(|c| c.status)
        .collect()
}

#[test]
fn live_pr_list_output_resolves_a_fork_head_pr() {
    // The regression this locks in: `gh pr view <branch>` returns "no pull
    // requests found" for a PR opened from a fork, so a fork-pushed worktree
    // branch silently showed no badge. `gh pr list --head` finds it.
    let pr = live_pr(LIVE_PR_FORK);
    assert_eq!(pr.number, 13927);
    assert_eq!(pr.state, PrState::Open);
}

#[test]
fn live_empty_pr_list_is_no_pr_not_an_error() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(VIEW_ARGS, 0, LIVE_PR_NONE, ""));
    assert_eq!(gh.pr_for_branch(repo(), "feat/nav").unwrap(), None);
}

#[test]
fn an_open_pr_wins_over_an_older_closed_one_on_the_same_branch() {
    // A branch can carry several PRs over its life; the badge should show the
    // live one, not whichever happens to come first.
    let both = r#"[{"number":10,"state":"CLOSED","isDraft":false,"title":"old"},
                   {"number":4,"state":"OPEN","isDraft":false,"title":"live"}]"#;
    let pr = live_pr(both);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.number, 4);
}

#[test]
fn with_no_open_pr_the_most_recent_wins() {
    let both = r#"[{"number":4,"state":"CLOSED","isDraft":false,"title":"older"},
                   {"number":10,"state":"MERGED","isDraft":false,"title":"newer"}]"#;
    let pr = live_pr(both);
    assert_eq!(pr.number, 10);
    assert_eq!(pr.state, PrState::Merged);
}

#[test]
fn live_pr_list_output_maps_to_every_pr_state() {
    assert_eq!(live_pr(LIVE_PR_OPEN).state, PrState::Open);
    assert_eq!(live_pr(LIVE_PR_DRAFT).state, PrState::Draft);
    assert_eq!(live_pr(LIVE_PR_MERGED).state, PrState::Merged);
    assert_eq!(live_pr(LIVE_PR_CLOSED).state, PrState::Closed);
    // Numbers and titles survive too, not just the state discriminant.
    let open = live_pr(LIVE_PR_OPEN);
    assert_eq!(open.number, 13894);
    assert!(!open.title.is_empty());
}

#[test]
fn live_pr_checks_output_covers_pass_fail_skipping_and_pending() {
    let mixed = live_checks(LIVE_CHECKS_MIXED);
    assert!(mixed.contains(&CheckStatus::Pass));
    assert!(mixed.contains(&CheckStatus::Fail));
    assert!(mixed.contains(&CheckStatus::Skipped));

    let pending = live_checks(LIVE_CHECKS_PENDING);
    assert!(pending.contains(&CheckStatus::Running));
    assert!(pending.contains(&CheckStatus::Pass));
}

// ---- create_pr (cross-cutting, D3-adjacent) --------------------------------

fn create_request() -> CreatePrRequest {
    CreatePrRequest {
        branch: "feat/nav".into(),
        title: "Add worktree navigation sidebar".into(),
        body: "body".into(),
        base: Some("main".into()),
        draft: false,
        attach: Vec::new(),
    }
}

const CREATE_ARGS: &str = "pr create --head feat/nav --title Add worktree navigation sidebar \
                           --body body --base main";

const NEW_PR_URL: &str = "https://github.com/o/r/pull/128";
const NEW_PR_VIEW_ARGS: &str =
    "pr view --json number,state,isDraft,title,url -- https://github.com/o/r/pull/128";
const NEW_PR_VIEW: &str = r#"{"isDraft":true,"number":128,"state":"OPEN","title":"Add worktree navigation sidebar","url":"https://github.com/o/r/pull/128"}"#;

#[test]
fn create_pr_reads_the_new_pr_by_the_url_gh_prints() {
    // gh prints the new PR's URL. Reading that PR by its URL looks it up by
    // number; the branch list (`--author @me`) goes through GitHub search,
    // which can miss a PR made a second ago. No VIEW_ARGS is recorded, so a
    // branch list here would panic.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(CREATE_ARGS, 0, &format!("{NEW_PR_URL}\n"), "")
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    let pr = gh.create_pr(repo(), &create_request()).unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.state, PrState::Draft);
    assert_eq!(pr.url.as_deref(), Some(NEW_PR_URL));
}

#[test]
fn create_pr_takes_the_url_from_the_last_line_of_gh_output() {
    // gh may print a note before the URL (e.g. "Warning: 1 uncommitted change").
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                CREATE_ARGS,
                0,
                &format!("Warning: 1 uncommitted change\n{NEW_PR_URL}\n"),
                "",
            )
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    assert_eq!(gh.create_pr(repo(), &create_request()).unwrap().number, 128);
}

#[test]
fn create_pr_reads_the_branch_when_gh_prints_no_url() {
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(CREATE_ARGS, 0, "", "")
            .ok(VIEW_ARGS, 0, PR_OPEN, ""),
    );
    let pr = gh.create_pr(repo(), &create_request()).unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.state, PrState::Open);
}

#[test]
fn create_pr_succeeds_from_the_url_when_neither_read_finds_the_pr() {
    // The PR exists (gh printed its URL); a failed view and a lagging search
    // must not turn a created PR into a failed handoff.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &format!("{CREATE_ARGS} --draft"),
                0,
                &format!("{NEW_PR_URL}\n"),
                "",
            )
            .ok(NEW_PR_VIEW_ARGS, 1, "", "HTTP 502: Bad Gateway\n")
            .ok(VIEW_ARGS, 0, "[]", ""),
    );
    let mut req = create_request();
    req.draft = true;
    let pr = gh.create_pr(repo(), &req).unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.state, PrState::Draft);
    assert_eq!(pr.title, "Add worktree navigation sidebar");
    assert_eq!(pr.url.as_deref(), Some(NEW_PR_URL));
}

#[test]
fn create_pr_ignores_a_printed_url_that_is_not_a_pull_request() {
    // Only an http(s) `/pull/<n>` URL is trusted; anything else falls back to
    // the branch read, and with no PR there it is still an error.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(CREATE_ARGS, 0, "file:///etc/passwd/pull/1\n", "")
            .ok(VIEW_ARGS, 0, "[]", ""),
    );
    let err = gh.create_pr(repo(), &create_request()).unwrap_err();
    assert!(matches!(err, ForgeError::Parse { .. }), "{err:?}");
}

#[test]
fn create_pr_surfaces_gh_failures() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        CREATE_ARGS,
        1,
        "",
        "pull request create failed: GraphQL: No commits between main and feat/nav\n",
    ));
    let err = gh.create_pr(repo(), &create_request()).unwrap_err();
    assert!(
        matches!(&err, ForgeError::CommandFailed { message } if message.contains("No commits")),
        "{err:?}"
    );
    // A plain exit code, and the command named once.
    assert_eq!(
        err.to_string(),
        "gh pr create failed (exit code 1): pull request create failed: GraphQL: No commits between main and feat/nav"
    );
}

#[test]
fn create_pr_passes_every_user_value_as_a_flag_argument() {
    // Arg-injection guard: a branch or title starting with `-` must never be
    // able to become an option. There are no positionals in this command.
    struct Capture(std::sync::Mutex<Vec<String>>);
    impl CommandRunner for Capture {
        fn run(&self, _: Option<&Path>, _: &str, args: &[&str]) -> io::Result<CommandOutput> {
            if args == ["--version"] {
                return Ok(CommandOutput {
                    status: Some(0),
                    stdout: "gh 2".into(),
                    stderr: String::new(),
                });
            }
            self.0
                .lock()
                .unwrap()
                .extend(args.iter().map(|a| a.to_string()));
            Ok(CommandOutput {
                status: Some(0),
                stdout: "[]".into(),
                stderr: String::new(),
            })
        }
    }
    let gh = GhCli::with_runner(Capture(std::sync::Mutex::new(Vec::new())));
    let mut req = create_request();
    req.branch = "--not-a-flag".into();
    req.title = "-also-not".into();
    req.draft = true;
    // Errors because the follow-up read finds no PR; the arg shape is the point.
    let _ = gh.create_pr(repo(), &req);

    let gh_args = gh.runner().0.lock().unwrap().clone();
    let head = gh_args
        .iter()
        .position(|a| a == "--head")
        .expect("--head present");
    assert_eq!(
        gh_args[head + 1],
        "--not-a-flag",
        "branch is a flag *value*"
    );
    let title = gh_args
        .iter()
        .position(|a| a == "--title")
        .expect("--title present");
    assert_eq!(gh_args[title + 1], "-also-not");
    assert!(gh_args.contains(&"--draft".to_string()));
}

// ---- availability (R7) -----------------------------------------------------

#[test]
fn missing_gh_binary_degrades_gracefully() {
    let gh = GhCli::with_runner(FakeRunner::new(false));
    assert!(!gh.available());
    assert_eq!(
        gh.pr_for_branch(repo(), "feat/nav"),
        Err(ForgeError::Unavailable)
    );
    assert_eq!(
        gh.checks_for_branch(repo(), "feat/nav"),
        Err(ForgeError::Unavailable)
    );
}

#[test]
fn present_gh_binary_reports_available() {
    let gh = GhCli::with_runner(FakeRunner::new(true));
    assert!(gh.available());
}

// ---- pr_head_checks, failed_log, mark_ready --------------------------------

const HEAD_CHECKS_MIXED: &str = include_str!("../fixtures/pr_head_checks_mixed.json");
const PR_URL: &str = "https://github.com/o/r/pull/128";
const HEAD_CHECKS_ARGS: &str =
    "pr view --json headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup -- https://github.com/o/r/pull/128";

#[test]
fn head_checks_map_check_runs_and_status_contexts() {
    let gh =
        GhCli::with_runner(FakeRunner::new(true).ok(HEAD_CHECKS_ARGS, 0, HEAD_CHECKS_MIXED, ""));
    let hc = gh.pr_head_checks(repo(), PR_URL).unwrap().unwrap();
    assert_eq!(hc.head, "9f3c2a1b7d");
    // The branch the PR is based on: a stacked PR's is the one below.
    assert_eq!(hc.base, "feat/big-1");
    assert_eq!(hc.state, PrState::Draft);
    assert_eq!(hc.mergeable.as_deref(), Some("MERGEABLE"));
    let got: Vec<(&str, CheckStatus, Option<&str>)> = hc
        .checks
        .iter()
        .map(|c| (c.name.as_str(), c.status, c.url.as_deref()))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "test",
                CheckStatus::Pass,
                Some("https://github.com/o/r/actions/runs/101/job/1")
            ),
            (
                "clippy",
                CheckStatus::Fail,
                Some("https://github.com/o/r/actions/runs/102/job/2")
            ),
            (
                "docs",
                CheckStatus::Skipped,
                Some("https://github.com/o/r/actions/runs/103/job/3")
            ),
            (
                "windows",
                CheckStatus::Running,
                Some("https://github.com/o/r/actions/runs/104/job/4")
            ),
            ("queued", CheckStatus::Running, None),
            ("ci/legacy", CheckStatus::Pass, Some("https://ci.example/1")),
            ("ci/broken", CheckStatus::Fail, None),
            ("ci/wait", CheckStatus::Running, None),
        ]
    );
}

#[test]
fn no_pr_is_none_for_head_checks() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        HEAD_CHECKS_ARGS,
        1,
        "",
        "no pull requests found for branch \"feat/nav\"\n",
    ));
    assert_eq!(gh.pr_head_checks(repo(), PR_URL).unwrap(), None);
}

#[test]
fn head_checks_failure_is_an_error() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(HEAD_CHECKS_ARGS, 1, "", "boom"));
    assert!(matches!(
        gh.pr_head_checks(repo(), PR_URL),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn mark_ready_passes_the_url_after_the_separator() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "pr ready -- https://github.com/o/r/pull/128",
        0,
        "",
        "",
    ));
    gh.mark_ready(repo(), PR_URL).unwrap();
    let gh = GhCli::with_runner(FakeRunner::new(true).ok("pr ready -- --web", 0, "", ""));
    gh.mark_ready(repo(), "--web").unwrap();
}

#[test]
fn failed_log_returns_stdout() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "run view 102 --log-failed",
        0,
        "step\terror here\n",
        "",
    ));
    assert_eq!(gh.failed_log(repo(), 102).unwrap(), "step\terror here\n");
}

#[test]
fn completed_check_run_conclusions_stale_skips_and_unknown_fails() {
    let json = r#"{"headRefOid":"a","isDraft":false,"state":"OPEN","statusCheckRollup":[
        {"__typename":"CheckRun","name":"stale","status":"COMPLETED","conclusion":"STALE","detailsUrl":""},
        {"__typename":"CheckRun","name":"odd","status":"COMPLETED","conclusion":"SOMETHING_NEW","detailsUrl":""},
        {"__typename":"CheckRun","name":"empty","status":"COMPLETED","conclusion":"","detailsUrl":""},
        {"__typename":"CheckRun","name":"cancelled","status":"COMPLETED","conclusion":"CANCELLED","detailsUrl":""}]}"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(HEAD_CHECKS_ARGS, 0, json, ""));
    let hc = gh.pr_head_checks(repo(), PR_URL).unwrap().unwrap();
    let got: Vec<CheckStatus> = hc.checks.iter().map(|c| c.status).collect();
    assert_eq!(
        got,
        vec![
            CheckStatus::Skipped,
            CheckStatus::Fail,
            CheckStatus::Fail,
            CheckStatus::Fail
        ]
    );
}

#[test]
fn unresolvable_pr_url_is_none_for_head_checks() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        HEAD_CHECKS_ARGS,
        1,
        "",
        "GraphQL: Could not resolve to a PullRequest with the number of 128. (repository.pullRequest)\n",
    ));
    assert_eq!(gh.pr_head_checks(repo(), PR_URL).unwrap(), None);
}

#[test]
fn head_checks_read_whether_the_pr_merges() {
    let view = |mergeable: &str| {
        format!(
            r#"{{"headRefOid":"a","isDraft":true,"state":"OPEN"{mergeable},"statusCheckRollup":[]}}"#
        )
    };
    let read = |json: String| {
        let gh = GhCli::with_runner(FakeRunner::new(true).ok(HEAD_CHECKS_ARGS, 0, &json, ""));
        gh.pr_head_checks(repo(), PR_URL)
            .unwrap()
            .unwrap()
            .mergeable
    };
    assert_eq!(
        read(view(r#","mergeable":"CONFLICTING""#)).as_deref(),
        Some("CONFLICTING")
    );
    assert_eq!(
        read(view(r#","mergeable":"UNKNOWN""#)).as_deref(),
        Some("UNKNOWN")
    );
    // An older gh, or a field GitHub left out: not known.
    assert_eq!(read(view("")), None);
    assert_eq!(read(view(r#","mergeable":"""#)), None);
    assert_eq!(read(view(r#","mergeable":null"#)), None);
}

#[test]
fn edit_pr_base_passes_the_url_after_the_separator() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "pr edit --base feat/idea-1 -- https://github.com/o/r/pull/128",
        0,
        "",
        "",
    ));
    gh.edit_pr_base(repo(), PR_URL, "feat/idea-1").unwrap();

    let failing = GhCli::with_runner(FakeRunner::new(true).ok(
        "pr edit --base main -- https://github.com/o/r/pull/128",
        1,
        "",
        "no such branch\n",
    ));
    match failing.edit_pr_base(repo(), PR_URL, "main") {
        Err(ForgeError::CommandFailed { message }) => {
            assert!(message.contains("no such branch"), "{message}")
        }
        other => panic!("expected CommandFailed, got {other:?}"),
    }
}

// ---- attachments (proof in the PR) -----------------------------------------

fn attachment(path: &str, alt: &str) -> forge::Attachment {
    forge::Attachment {
        path: path.into(),
        alt: alt.into(),
    }
}

#[test]
fn create_passes_attachments() {
    let mut req = create_request();
    req.attach = vec![
        attachment("/wt/.harness/proof/login.png", "The login\nerror, #2"),
        attachment("/wt/.harness/proof/walk.mp4", ""),
    ];
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &format!(
                    "{CREATE_ARGS} --attach /wt/.harness/proof/login.png#The login error 2 \
                     --attach /wt/.harness/proof/walk.mp4"
                ),
                0,
                &format!("{NEW_PR_URL}\n"),
                "",
            )
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    let pr = gh.create_pr(repo(), &req).unwrap();
    assert_eq!(pr.number, 128);
    assert!(pr.attach_failed.is_empty(), "{:?}", pr.attach_failed);

    // At most 50 go to gh; the rest count as not attached.
    let mut req = create_request();
    req.attach = (0..51)
        .map(|i| attachment(&format!("/p/{i}.png"), ""))
        .collect();
    let sent: Vec<String> = (0..50).map(|i| format!("--attach /p/{i}.png")).collect();
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &format!("{CREATE_ARGS} {}", sent.join(" ")),
                0,
                &format!("{NEW_PR_URL}\n"),
                "",
            )
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    let pr = gh.create_pr(repo(), &req).unwrap();
    assert_eq!(
        pr.attach_failed,
        vec![std::path::PathBuf::from("/p/50.png")]
    );
}

#[test]
fn a_partial_upload_keeps_the_pr() {
    let mut req = create_request();
    req.attach = vec![
        attachment("/wt/.harness/proof/a.png", "A"),
        attachment("/wt/.harness/proof/b.png", "B"),
    ];
    let args = format!(
        "{CREATE_ARGS} --attach /wt/.harness/proof/a.png#A --attach /wt/.harness/proof/b.png#B"
    );
    // gh names the file that failed: only that one is not attached.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &args,
                1,
                &format!("{NEW_PR_URL}\n"),
                "failed to upload /wt/.harness/proof/b.png: HTTP 502\n",
            )
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    let pr = gh.create_pr(repo(), &req).unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.url.as_deref(), Some(NEW_PR_URL));
    assert_eq!(
        pr.attach_failed,
        vec![std::path::PathBuf::from("/wt/.harness/proof/b.png")]
    );

    // gh's words name no file: every one counts as not attached, and the PR
    // is still the one it printed, even when it can't be read back.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &args,
                1,
                &format!("{NEW_PR_URL}\n"),
                "some uploads failed\n",
            )
            .ok(NEW_PR_VIEW_ARGS, 1, "", "HTTP 502\n"),
    );
    let pr = gh.create_pr(repo(), &req).unwrap();
    assert_eq!(pr.number, 128);
    assert_eq!(pr.attach_failed.len(), 2);

    // A failure with no URL printed is still a failed create.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(&args, 1, "", "no commits\n"));
    assert!(matches!(
        gh.create_pr(repo(), &req),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn edit_pr_proof_replaces_the_body_and_attaches() {
    let attach = [attachment("/wt/.harness/proof/a.png", "A")];
    let args = "pr edit --body new body --attach /wt/.harness/proof/a.png#A -- \
                https://github.com/o/r/pull/128";
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(args, 0, PR_URL, ""));
    assert_eq!(
        gh.edit_pr_proof(repo(), PR_URL, Some("new body"), &attach),
        Ok(vec![])
    );
    // A partial upload updates the PR all the same.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(args, 1, PR_URL, "upload failed\n"));
    assert_eq!(
        gh.edit_pr_proof(repo(), PR_URL, Some("new body"), &attach),
        Ok(vec![std::path::PathBuf::from("/wt/.harness/proof/a.png")])
    );
    // Nothing to attach: the body alone; a failure is an error.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "pr edit --body b -- https://github.com/o/r/pull/128",
        1,
        "",
        "HTTP 502\n",
    ));
    assert!(matches!(
        gh.edit_pr_proof(repo(), PR_URL, Some("b"), &[]),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn supports_attach_reads_help_once() {
    let help = "USAGE\n  gh pr create [flags]\n\nFLAGS\n      --attach file   Attach an image or video file\n";
    // The FakeRunner answers each command once: a second read would panic.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok("pr create --help", 0, help, ""));
    assert!(gh.supports_attach());
    assert!(gh.supports_attach());
    let old = GhCli::with_runner(FakeRunner::new(true).ok(
        "pr create --help",
        0,
        "FLAGS\n  -b, --body string\n",
        "",
    ));
    assert!(!old.supports_attach());
    assert!(!old.supports_attach());
    // No gh at all: nothing is run.
    assert!(!GhCli::with_runner(FakeRunner::new(false)).supports_attach());
}

// ---- the body as a file (Windows argv limit) -------------------------------

/// [`FakeRunner`], also noting what the body file at `file` held each time
/// gh ran (`None` when there was none).
struct ReadsBodyFile {
    inner: FakeRunner,
    file: std::path::PathBuf,
    seen: Mutex<Vec<Option<String>>>,
}

impl CommandRunner for ReadsBodyFile {
    fn run(&self, cwd: Option<&Path>, program: &str, args: &[&str]) -> io::Result<CommandOutput> {
        if args != ["--version"] {
            self.seen
                .lock()
                .unwrap()
                .push(std::fs::read_to_string(&self.file).ok());
        }
        self.inner.run(cwd, program, args)
    }
}

fn reads_body_file(dir: &Path, inner: FakeRunner) -> GhCli<ReadsBodyFile> {
    GhCli::with_runner(ReadsBodyFile {
        inner,
        file: dir.join(".harness").join("pr-body.md"),
        seen: Mutex::new(Vec::new()),
    })
    .with_body_file(".harness/pr-body.md")
}

#[test]
fn create_hands_the_body_over_in_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let args = "pr create --head feat/nav --title Add worktree navigation sidebar \
                --body-file .harness/pr-body.md --base main";
    let gh = reads_body_file(
        dir.path(),
        FakeRunner::new(true)
            .ok(args, 0, &format!("{NEW_PR_URL}\n"), "")
            .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
    );
    // `.harness/` is made when it is missing.
    let pr = gh.create_pr(dir.path(), &create_request()).unwrap();
    assert_eq!(pr.number, 128);
    // The create read the body from the file; it is gone once gh returned.
    assert_eq!(
        *gh.runner().seen.lock().unwrap(),
        vec![Some("body".to_string()), None]
    );
    let file = dir.path().join(".harness").join("pr-body.md");
    assert!(!file.exists());
    // A link left at the file's place is replaced, not written through.
    #[cfg(unix)]
    {
        let elsewhere = dir.path().join("elsewhere.md");
        std::fs::write(&elsewhere, "keep").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        let gh = reads_body_file(
            dir.path(),
            FakeRunner::new(true)
                .ok(args, 0, &format!("{NEW_PR_URL}\n"), "")
                .ok(NEW_PR_VIEW_ARGS, 0, NEW_PR_VIEW, ""),
        );
        gh.create_pr(dir.path(), &create_request()).unwrap();
        assert_eq!(gh.runner().seen.lock().unwrap()[0].as_deref(), Some("body"));
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "keep");
        assert!(std::fs::symlink_metadata(&file).is_err());
    }
    // A failed create removes it too.
    let gh = reads_body_file(
        dir.path(),
        FakeRunner::new(true).ok(args, 1, "", "HTTP 502\n"),
    );
    assert!(gh.create_pr(dir.path(), &create_request()).is_err());
    assert_eq!(
        *gh.runner().seen.lock().unwrap(),
        vec![Some("body".to_string())]
    );
    assert!(!file.exists());
}

#[test]
fn edit_pr_proof_hands_the_body_over_in_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let attach = [attachment("./.harness/proof/a.png", "A")];
    let args = "pr edit --body-file .harness/pr-body.md --attach ./.harness/proof/a.png#A \
                -- https://github.com/o/r/pull/128";
    let gh = reads_body_file(dir.path(), FakeRunner::new(true).ok(args, 0, PR_URL, ""));
    assert_eq!(
        gh.edit_pr_proof(dir.path(), PR_URL, Some("new body"), &attach),
        Ok(vec![])
    );
    assert_eq!(
        *gh.runner().seen.lock().unwrap(),
        vec![Some("new body".to_string())]
    );
    assert!(!dir.path().join(".harness").join("pr-body.md").exists());
}

#[test]
fn edit_pr_proof_without_a_body_keeps_the_prs_own() {
    let attach = [attachment("./.harness/proof/a.png", "A")];
    // No body flag: gh keeps the body and appends the attachment.
    let args = "pr edit --attach ./.harness/proof/a.png#A -- https://github.com/o/r/pull/128";
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(args, 0, PR_URL, ""));
    assert_eq!(gh.edit_pr_proof(repo(), PR_URL, None, &attach), Ok(vec![]));
    // Nothing to send: gh is not run (the FakeRunner would panic).
    let gh = GhCli::with_runner(FakeRunner::new(true));
    assert_eq!(gh.edit_pr_proof(repo(), PR_URL, None, &[]), Ok(vec![]));
}

#[test]
fn pr_body_reads_the_prs_body() {
    let args = "pr view --json body -- https://github.com/o/r/pull/128";
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        args,
        0,
        r#"{"body":"Adds it.\r\n\r\n---\r\nOpened by hand."}"#,
        "",
    ));
    assert_eq!(
        gh.pr_body(repo(), PR_URL).as_deref(),
        Ok("Adds it.\r\n\r\n---\r\nOpened by hand.")
    );
    // A failed read is an error, never an empty body.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(args, 1, "", "HTTP 502\n"));
    assert!(matches!(
        gh.pr_body(repo(), PR_URL),
        Err(ForgeError::CommandFailed { .. })
    ));
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(args, 0, "not json", ""));
    assert!(matches!(
        gh.pr_body(repo(), PR_URL),
        Err(ForgeError::Parse { .. })
    ));
    assert_eq!(
        GhCli::with_runner(FakeRunner::new(false)).pr_body(repo(), PR_URL),
        Err(ForgeError::Unavailable)
    );
}

// ---- issues ----------------------------------------------------------------

const ISSUE_LIST_LABEL_ARGS: &str = "issue list --limit 30 --json number,title,url,labels,state,assignees --state open --label bug";
const ISSUE_LIST_SEARCH_ARGS: &str = "issue list --limit 30 --json number,title,url,labels,state,assignees --state all --search dark theme";
const ISSUE_LIST_PLAIN_ARGS: &str =
    "issue list --limit 30 --json number,title,url,labels,state,assignees --state open";
const ISSUE_VIEW_ARGS: &str = "issue view 12 --json number,title,body,url,labels,state,assignees";

#[test]
fn issue_list_by_label_parses_fixture() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_LABEL_ARGS, 0, ISSUE_LIST, ""));
    let issues = gh.issue_list(repo(), Some("bug"), None, 30).unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].repo, "example/openorchestra");
    assert_eq!(issues[0].number, 12);
    assert_eq!(issues[0].labels, vec!["bug", "ui"]);
    assert!(issues[0].open);
    assert_eq!(issues[0].assignee.as_deref(), Some("omarpr"));
    assert!(issues[0].body.is_empty());
    assert!(!issues[1].open);
    assert_eq!(issues[1].assignee, None);
}

#[test]
fn issue_list_search_uses_state_all() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_SEARCH_ARGS, 0, "[]", ""));
    assert!(gh
        .issue_list(repo(), None, Some("dark theme"), 30)
        .unwrap()
        .is_empty());
}

#[test]
fn issue_list_without_filters_is_open_only() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_PLAIN_ARGS, 0, "[]", ""));
    assert!(gh.issue_list(repo(), None, None, 30).unwrap().is_empty());
}

#[test]
fn issue_list_drops_an_issue_whose_url_does_not_parse() {
    let json = r#"[{"number":1,"title":"x","url":"https://example.com/x","labels":[],"state":"OPEN","assignees":[]}]"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_PLAIN_ARGS, 0, json, ""));
    assert!(gh.issue_list(repo(), None, None, 30).unwrap().is_empty());
}

#[test]
fn issue_list_failure_is_command_failed() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_PLAIN_ARGS, 1, "", "boom"));
    assert!(matches!(
        gh.issue_list(repo(), None, None, 30),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn issue_view_parses_body() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_VIEW_ARGS, 0, ISSUE_VIEW, ""));
    let issue = gh.issue_view(repo(), 12).unwrap().unwrap();
    assert_eq!(issue.body, "Resize the window quickly.\n\n- [ ] no flicker");
    assert_eq!(issue.repo, "example/openorchestra");
    assert_eq!(issue.labels, vec!["bug"]);
}

#[test]
fn issue_view_of_a_missing_number_is_none() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "issue view 99 --json number,title,body,url,labels,state,assignees",
        1,
        "",
        "GraphQL: Could not resolve to an issue or pull request with the number of 99.",
    ));
    assert_eq!(gh.issue_view(repo(), 99).unwrap(), None);
}

#[test]
fn issue_view_of_a_pull_request_is_none() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "issue view 5 --json number,title,body,url,labels,state,assignees",
        1,
        "",
        "#5 is a pull request: https://github.com/o/r/pull/5",
    ));
    assert_eq!(gh.issue_view(repo(), 5).unwrap(), None);
}

#[test]
fn issue_view_other_failure_is_command_failed() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_VIEW_ARGS, 1, "", "network down"));
    assert!(matches!(
        gh.issue_view(repo(), 12),
        Err(ForgeError::CommandFailed { .. })
    ));
}

#[test]
fn issue_view_of_a_pull_request_answered_as_one_is_none() {
    // Real gh 2.106: `gh issue view <PR#>` exits 0 with the PR's own URL.
    let json = r#"{"number":5,"title":"A PR","body":"","url":"https://github.com/o/r/pull/5","labels":[],"state":"MERGED","assignees":[]}"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "issue view 5 --json number,title,body,url,labels,state,assignees",
        0,
        json,
        "",
    ));
    assert_eq!(gh.issue_view(repo(), 5).unwrap(), None);
}

#[test]
fn issue_list_drops_pull_requests() {
    let json = r#"[{"number":5,"title":"A PR","url":"https://github.com/o/r/pull/5","labels":[],"state":"OPEN","assignees":[]},{"number":6,"title":"An issue","url":"https://github.com/o/r/issues/6","labels":[],"state":"OPEN","assignees":[]}]"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(ISSUE_LIST_PLAIN_ARGS, 0, json, ""));
    let issues = gh.issue_list(repo(), None, None, 30).unwrap();
    assert_eq!(issues.iter().map(|i| i.number).collect::<Vec<_>>(), [6]);
}

#[test]
fn issue_comment_passes_body() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "issue comment 12 --body Started work.",
        0,
        "https://github.com/example/openorchestra/issues/12#issuecomment-1\n",
        "",
    ));
    gh.issue_comment(repo(), None, 12, "Started work.").unwrap();
}

#[test]
fn issue_comment_names_the_repo() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "issue comment 12 -R o/r --body Started work.",
        0,
        "",
        "",
    ));
    gh.issue_comment(repo(), Some("o/r"), 12, "Started work.")
        .unwrap();
}

/// Records the folder each gh call (other than `--version`) runs in.
struct CwdRunner(Mutex<Vec<Option<std::path::PathBuf>>>);

impl CommandRunner for CwdRunner {
    fn run(&self, cwd: Option<&Path>, _program: &str, args: &[&str]) -> io::Result<CommandOutput> {
        if args != ["--version"] {
            self.0.lock().unwrap().push(cwd.map(Path::to_path_buf));
        }
        Ok(CommandOutput {
            status: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

#[test]
fn issue_comment_with_a_repo_runs_without_a_folder_that_is_gone() {
    let gone = Path::new("/no/such/openorchestra-folder");
    let here = std::env::temp_dir();
    let gh = GhCli::with_runner(CwdRunner(Mutex::new(Vec::new())));
    gh.issue_comment(gone, Some("o/r"), 1, "b").unwrap();
    gh.issue_comment(&here, Some("o/r"), 1, "b").unwrap();
    // Without a repo the folder is what names it, so it's kept.
    gh.issue_comment(gone, None, 1, "b").unwrap();
    assert_eq!(
        *gh.runner().0.lock().unwrap(),
        [None, Some(here.clone()), Some(gone.to_path_buf())]
    );
}

#[test]
fn authenticated_reads_the_github_com_token() {
    const ARGS: &str = "auth token --hostname github.com";
    let yes = GhCli::with_runner(FakeRunner::new(true).ok(ARGS, 0, "gho_x\n", ""));
    assert!(yes.authenticated());
    let no = GhCli::with_runner(FakeRunner::new(true).ok(
        ARGS,
        1,
        "",
        "no oauth token found for github.com",
    ));
    assert!(!no.authenticated());
    let blank = GhCli::with_runner(FakeRunner::new(true).ok(ARGS, 0, "\n", ""));
    assert!(!blank.authenticated());
    assert!(!GhCli::with_runner(FakeRunner::new(false)).authenticated());
}

// ---- PR watch and merge ----------------------------------------------------

const WATCH_ARGS: &str = "pr view --json number,url,headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup,reviews -- https://github.com/o/r/pull/42";
const WATCH_URL: &str = "https://github.com/o/r/pull/42";

#[test]
fn pr_watch_parses_reviews_checks_and_mergeable() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(WATCH_ARGS, 0, PR_WATCH, ""));
    let w = gh.pr_watch(repo(), WATCH_URL).unwrap().unwrap();
    assert_eq!(w.number, 42);
    assert_eq!(w.url, WATCH_URL);
    assert_eq!(w.head, "9f3c2a1b7d");
    assert_eq!(w.base, "master");
    assert_eq!(w.state, PrState::Open);
    assert_eq!(w.mergeable.as_deref(), Some("CONFLICTING"));
    assert_eq!(w.checks.len(), 2);
    assert_eq!(w.checks[0].status, CheckStatus::Fail);
    assert_eq!(w.checks[1].status, CheckStatus::Running);
    assert_eq!(w.reviews.len(), 2);
    assert_eq!(w.reviews[0].id, "PRR_kwDODKw3uc8AAAABbDJVfQ");
    assert_eq!(w.reviews[0].author, "copilot-pull-request-reviewer");
    assert_eq!(w.reviews[0].state, "COMMENTED");
    assert_eq!(w.reviews[1].body, "");
    assert_eq!(w.reviews[1].state, "APPROVED");
}

#[test]
fn pr_watch_missing_pr_is_none() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        WATCH_ARGS,
        1,
        "",
        "GraphQL: Could not resolve to a PullRequest with the number of 42.",
    ));
    assert_eq!(gh.pr_watch(repo(), WATCH_URL).unwrap(), None);
}

#[test]
fn pr_watch_unresolvable_repository_is_an_error() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        WATCH_ARGS,
        1,
        "",
        "GraphQL: Could not resolve to a Repository with the name 'o/r'.",
    ));
    assert!(gh.pr_watch(repo(), WATCH_URL).is_err());
}

#[test]
fn review_comments_concatenate_pages_and_fall_back_to_original_line() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "api --paginate repos/o/r/pulls/42/comments?per_page=100",
        0,
        PR_REVIEW_COMMENTS,
        "",
    ));
    let c = gh.pr_review_comments(repo(), "o/r", 42).unwrap();
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].id, 4737601742);
    assert_eq!(c[0].author, "Copilot");
    assert_eq!(c[0].line, Some(88));
    assert_eq!(c[1].id, 4737601743);
    assert_eq!(c[1].line, Some(347));
    assert_eq!(c[1].path, "pkg/cmd/issue/list/http_test.go");
    assert_eq!(
        c[1].url,
        "https://github.com/cli/cli/pull/15192#discussion_r4737601743"
    );
}

#[test]
fn viewer_login_trims() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok("api user --jq .login", 0, "omarpr\n", ""));
    assert_eq!(gh.viewer_login(repo()).unwrap(), "omarpr");
}

#[test]
fn viewer_login_empty_is_error() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok("api user --jq .login", 0, "\n", ""));
    assert!(gh.viewer_login(repo()).is_err());
}

#[test]
fn merge_methods_parse() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "repo view o/r --json squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed",
        0,
        REPO_MERGE_METHODS,
        "",
    ));
    let m = gh.merge_methods(repo(), "o/r").unwrap();
    assert!(m.squash && m.merge && m.rebase);
}

/// The head commit a merge is pinned to.
const HEAD: &str = "9f3c2a1b7d9f3c2a1b7d9f3c2a1b7d9f3c2a1b7d";
const MOVED: &str = "0000000000000000000000000000000000000001";
const HEAD_ARGS: &str = "pr view --json headRefOid -- https://github.com/o/r/pull/42";

fn head_json(oid: &str) -> String {
    format!("{{\"headRefOid\":\"{oid}\"}}")
}

#[test]
fn merge_pr_is_pinned_to_the_head_shown() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        &format!("pr merge --squash --match-head-commit {HEAD} -- https://github.com/o/r/pull/42"),
        0,
        "",
        "hint: agent noise\n",
    ));
    gh.merge_pr(repo(), WATCH_URL, MergeMethod::Squash, HEAD).unwrap();
}

#[test]
fn merge_pr_refuses_without_a_head_to_pin_to() {
    // No command runs at all (the fake answers none).
    let gh = GhCli::with_runner(FakeRunner::new(true));
    for head in ["", "-x", "HEAD", "9f3c 2a1b"] {
        assert!(gh.merge_pr(repo(), WATCH_URL, MergeMethod::Squash, head).is_err(), "{head}");
    }
}

#[test]
fn merge_pr_error_carries_stderr() {
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &format!("pr merge --rebase --match-head-commit {HEAD} -- https://github.com/o/r/pull/42"),
                1,
                "",
                " X Pull request is not mergeable\n",
            )
            .ok(HEAD_ARGS, 0, &head_json(HEAD), ""),
    );
    let err = gh.merge_pr(repo(), WATCH_URL, MergeMethod::Rebase, HEAD).unwrap_err();
    assert_eq!(
        err,
        ForgeError::CommandFailed {
            message: "X Pull request is not mergeable".into()
        }
    );
}

#[test]
fn a_merge_refused_because_the_head_moved_says_so() {
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(
                &format!("pr merge --squash --match-head-commit {HEAD} -- https://github.com/o/r/pull/42"),
                1,
                "",
                "GraphQL: Head branch was modified.\n",
            )
            .ok(HEAD_ARGS, 0, &head_json(MOVED), ""),
    );
    assert_eq!(
        gh.merge_pr(repo(), WATCH_URL, MergeMethod::Squash, HEAD),
        Err(ForgeError::HeadMoved)
    );
}

#[test]
fn merge_and_confirm_reads_the_pr_back() {
    let merge = format!("pr merge --squash --match-head-commit {HEAD} -- https://github.com/o/r/pull/42");
    let merge = merge.as_str();
    let merged = PR_WATCH.replace("\"OPEN\"", "\"MERGED\"");
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(merge, 0, "", "")
            .ok(WATCH_ARGS, 0, &merged, ""),
    );
    assert_eq!(
        gh.merge_and_confirm(repo(), WATCH_URL, MergeMethod::Squash, HEAD),
        Ok(MergeOutcome::Merged)
    );
    // A merge queue took it: gh exited 0, the PR is still open.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(merge, 0, "", "")
            .ok(WATCH_ARGS, 0, PR_WATCH, ""),
    );
    assert_eq!(
        gh.merge_and_confirm(repo(), WATCH_URL, MergeMethod::Squash, HEAD),
        Ok(MergeOutcome::Queued)
    );
    // The read-back failed: nothing is assumed.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(merge, 0, "", "")
            .ok(WATCH_ARGS, 1, "", "HTTP 502"),
    );
    assert_eq!(
        gh.merge_and_confirm(repo(), WATCH_URL, MergeMethod::Squash, HEAD),
        Ok(MergeOutcome::Unconfirmed)
    );
    // The merge itself failed: gh's words, and no read-back.
    let gh = GhCli::with_runner(
        FakeRunner::new(true)
            .ok(merge, 1, "", "not mergeable\n")
            .ok(HEAD_ARGS, 0, &head_json(HEAD), ""),
    );
    assert!(gh
        .merge_and_confirm(repo(), WATCH_URL, MergeMethod::Squash, HEAD)
        .is_err());
}

#[test]
fn pr_head_reads_the_head_commit() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(HEAD_ARGS, 0, &head_json(HEAD), ""));
    assert_eq!(gh.pr_head(repo(), WATCH_URL), Ok(Some(HEAD.to_string())));
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        HEAD_ARGS,
        1,
        "",
        "GraphQL: Could not resolve to a PullRequest with the number of 42.",
    ));
    assert_eq!(gh.pr_head(repo(), WATCH_URL), Ok(None));
}

const FILES_ARGS: &str =
    "api --hostname github.com --paginate repos/o/r/pulls/42/files?per_page=100";

#[test]
fn pr_changed_files_lists_every_path_and_where_a_rename_came_from() {
    // Two pages, back to back, as `--paginate` writes them.
    let pages = r#"[{"filename":"src/a.rs","status":"modified"},{"filename":"ci.yml","previous_filename":".github/workflows/ci.yml","status":"renamed"}][{"filename":".github/workflows/new.yml","status":"added"}]"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(FILES_ARGS, 0, pages, ""));
    assert_eq!(
        gh.pr_changed_files(repo(), WATCH_URL).unwrap(),
        ["src/a.rs", "ci.yml", ".github/workflows/ci.yml", ".github/workflows/new.yml"]
    );
    // A failed read is an error, never an empty list.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(FILES_ARGS, 1, "", "HTTP 502"));
    assert!(gh.pr_changed_files(repo(), WATCH_URL).is_err());
    // A list GitHub cut short (it lists at most 3000 files) can't be trusted.
    let many: Vec<String> = (0..3000).map(|i| format!(r#"{{"filename":"f{i}"}}"#)).collect();
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(FILES_ARGS, 0, &format!("[{}]", many.join(",")), ""));
    assert!(gh.pr_changed_files(repo(), WATCH_URL).is_err());
    // Not a PR link: nothing runs.
    let gh = GhCli::with_runner(FakeRunner::new(true));
    assert!(gh.pr_changed_files(repo(), "o/r#42").is_err());
}

#[test]
fn pr_changed_files_asks_an_enterprise_host() {
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        "api --hostname git.example.com --paginate repos/o/r/pulls/3/files?per_page=100",
        0,
        r#"[{"filename":"x"}]"#,
        "",
    ));
    assert_eq!(gh.pr_changed_files(repo(), "https://git.example.com/o/r/pull/3").unwrap(), ["x"]);
}

#[test]
fn base_workflows_are_read_from_the_base_branch_on_github() {
    let args = |base: &str| {
        format!("api --hostname github.com repos/o/r/contents/.github/workflows?ref={base}")
    };
    let listing = r#"[{"name":"README.md","type":"file"},{"name":"ci.yml","type":"file"}]"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(&args("main"), 0, listing, ""));
    assert_eq!(gh.base_has_workflows(repo(), WATCH_URL, "main"), Ok(true));
    let docs = r#"[{"name":"README.md","type":"file"},{"name":"old.yaml","type":"dir"}]"#;
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(&args("main"), 0, docs, ""));
    assert_eq!(gh.base_has_workflows(repo(), WATCH_URL, "main"), Ok(false));
    // No such folder on the base.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(
        &args("main"),
        1,
        r#"{"message":"Not Found","status":"404"}"#,
        "gh: Not Found (HTTP 404)",
    ));
    assert_eq!(gh.base_has_workflows(repo(), WATCH_URL, "main"), Ok(false));
    // Any other failure is an error, never "no workflows".
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(&args("main"), 1, "", "HTTP 502"));
    assert!(gh.base_has_workflows(repo(), WATCH_URL, "main").is_err());
    // A branch name is encoded into the query.
    let gh = GhCli::with_runner(FakeRunner::new(true).ok(&args("rel%2F1.0%26x%3Dy%23z"), 0, listing, ""));
    assert_eq!(gh.base_has_workflows(repo(), WATCH_URL, "rel/1.0&x=y#z"), Ok(true));
}

#[test]
fn merge_outcome_from_state() {
    assert_eq!(MergeOutcome::from_state(Some(PrState::Merged)), MergeOutcome::Merged);
    assert_eq!(MergeOutcome::from_state(Some(PrState::Open)), MergeOutcome::Queued);
    assert_eq!(MergeOutcome::from_state(Some(PrState::Draft)), MergeOutcome::Queued);
    assert_eq!(MergeOutcome::from_state(Some(PrState::Closed)), MergeOutcome::Unconfirmed);
    assert_eq!(MergeOutcome::from_state(None), MergeOutcome::Unconfirmed);
}

#[test]
fn merge_method_flags_and_labels() {
    assert_eq!(MergeMethod::Squash.flag(), "--squash");
    assert_eq!(MergeMethod::Merge.flag(), "--merge");
    assert_eq!(MergeMethod::Rebase.flag(), "--rebase");
    assert_eq!(MergeMethod::Squash.label(), "Squash and merge");
    assert_eq!(MergeMethod::Merge.label(), "Create a merge commit");
    assert_eq!(MergeMethod::Rebase.label(), "Rebase and merge");
}

#[test]
fn repo_of_pr_url_only_pull_urls() {
    assert_eq!(
        repo_of_pr_url("https://github.com/o/r/pull/42").as_deref(),
        Some("o/r")
    );
    assert_eq!(repo_of_pr_url("https://github.com/o/r/issues/42"), None);
    assert_eq!(repo_of_pr_url("https://ghe.example.com/o/r/pull/42"), None);
    assert_eq!(repo_of_pr_url("garbage"), None);
    assert_eq!(repo_of_pr_url("https://github.com/o/r/pull/x"), None);
}
