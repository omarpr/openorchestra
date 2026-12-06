//! forge — PR and CI status for worktree branches, behind a [`Forge`] trait
//! (architecture §6.3). The v1 backend is [`GhCli`], which shells out to the
//! GitHub CLI:
//!
//! ```text
//! gh pr list --head <branch> --author @me --state all --json number,state,isDraft,title,url
//! gh pr checks <branch> --json name,state,bucket
//! ```
//!
//! Field names verified against the gh manual (cli.github.com/manual):
//! - `gh pr list --json` exposes `number`, `state` (`OPEN`/`CLOSED`/`MERGED`),
//!   `isDraft`, `title`, and `url`.
//! - `gh pr checks --json` exposes `bucket`, `completedAt`, `description`,
//!   `event`, `link`, `name`, `startedAt`, `state`, `workflow`; `bucket`
//!   "categorizes the state field into pass, fail, pending, skipping, or
//!   cancel". `gh pr checks` exits 8 while checks are pending and non-zero
//!   when checks fail, so exit codes are ignored whenever stdout parses.
//!
//! R7 requirements: a missing `gh` binary is detected at construction and
//! surfaced via [`Forge::available`] (callers hide badges); malformed output
//! never panics; [`Poller`] polls with jitter and per-branch backoff.

mod gh;
mod issues;
mod poller;
mod review;
mod runner;
mod watcher;

pub use gh::GhCli;
pub use issues::{
    bare_number_query, issue_brief_line, issue_file_name, issue_markdown, issue_number_query,
    issue_task_name, repo_of_url, Issue,
};
pub use poller::{BranchKey, BranchStatus, ForgeUpdate, Poller, PollerConfig};
pub use review::{
    repo_of_pr_url, MergeMethod, MergeMethods, MergeOutcome, PrReview, PrWatch, ReviewComment,
};
pub use runner::{CommandOutput, CommandRunner, SystemRunner};
pub use watcher::{PrWatcher, WatchReport, WatchTarget};

use std::path::{Path, PathBuf};

/// The most files one `gh pr create` or `gh pr edit` attaches.
pub const MAX_ATTACHMENTS: usize = 50;

/// PR lifecycle state, as shown on the sidebar PR badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

/// A pull request associated with a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    pub number: u64,
    pub state: PrState,
    pub title: String,
    pub url: Option<String>,
    /// The attachments a create sent that did not upload: gh made the PR
    /// with the others. Empty when every one uploaded (or none was sent).
    pub attach_failed: Vec<PathBuf>,
}

/// Status of a single CI check, as shown on the sidebar CI indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Pass,
    Fail,
    Running,
    Skipped,
}

/// One CI check run for a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    pub name: String,
    pub status: CheckStatus,
}

/// Errors from a forge backend. Callers treat any `Err` as "data temporarily
/// unavailable" (keep last known badges, back off); they never panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeError {
    /// Backend tooling is not installed / not usable (e.g. no `gh` binary).
    Unavailable,
    /// The command ran but failed for a reason other than "no PR found".
    CommandFailed { message: String },
    /// The command produced output we could not parse.
    Parse { message: String },
    /// The backend has no such operation.
    Unsupported,
    /// The pull request's head is no longer the commit the call was pinned
    /// to.
    HeadMoved,
}

impl std::fmt::Display for ForgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ForgeError::Unavailable => write!(f, "forge backend unavailable"),
            // The message already names the command ("gh pr create failed …").
            ForgeError::CommandFailed { message } => write!(f, "{message}"),
            ForgeError::Parse { message } => write!(f, "forge output unparsable: {message}"),
            ForgeError::Unsupported => write!(f, "not supported by this forge backend"),
            ForgeError::HeadMoved => write!(f, "the pull request changed since it was read"),
        }
    }
}

impl std::error::Error for ForgeError {}

/// A source of PR + CI data for branches. v1 ships [`GhCli`]; a direct-API or
/// multi-forge backend can replace it without UI changes (§6.3).
pub trait Forge: Send + Sync {
    /// Whether the backend can serve requests at all. When `false`, callers
    /// hide PR/CI badges entirely (R7) and should not bother polling.
    fn available(&self) -> bool;

    /// The signed-in user's pull request for `branch`.
    ///
    /// An open pull request wins when the branch has several. When every one
    /// of that user's pull requests is merged or closed, the most recent is
    /// returned so outcome labeling can still tell those apart. `None` means
    /// that user has no pull request on the branch. Someone else's does not
    /// count. The sidebar poller drops merged and closed results; they are
    /// not a badge.
    fn pr_for_branch(&self, repo_dir: &Path, branch: &str) -> Result<Option<PrInfo>, ForgeError>;

    /// CI check runs for `branch`'s PR. A branch with a PR but no configured
    /// checks yields `Ok(vec![])`.
    fn checks_for_branch(&self, repo_dir: &Path, branch: &str)
        -> Result<Vec<CheckRun>, ForgeError>;

    /// Open a pull request for `branch` (§12 cross-cutting, D3-adjacent).
    ///
    /// The only *mutating* forge call, so it is deliberately explicit rather
    /// than something a poller could ever trigger: creating a PR is
    /// outward-facing and must stay a thing the user asked for.
    fn create_pr(&self, repo_dir: &Path, req: &CreatePrRequest) -> Result<PrInfo, ForgeError>;

    /// The PR at `pr_url`: its head commit, state and every check on that head.
    /// Read by URL, not branch: finding a PR by branch goes through GitHub
    /// search, which misses a new PR for seconds. `None` means no such PR.
    fn pr_head_checks(
        &self,
        _repo_dir: &Path,
        _pr_url: &str,
    ) -> Result<Option<HeadChecks>, ForgeError> {
        Err(ForgeError::Unavailable)
    }

    /// The log of the failed steps of Actions run `run_id`.
    fn failed_log(&self, _repo_dir: &Path, _run_id: u64) -> Result<String, ForgeError> {
        Err(ForgeError::Unavailable)
    }

    /// Take the PR at `pr_url` out of draft.
    fn mark_ready(&self, _repo_dir: &Path, _pr_url: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Unavailable)
    }

    /// Point the PR at `pr_url` at a different base branch.
    fn edit_pr_base(&self, _repo_dir: &Path, _pr_url: &str, _base: &str) -> Result<(), ForgeError> {
        Err(ForgeError::Unavailable)
    }

    /// Update the PR at `pr_url`: replace its body with `body`, when given
    /// (without one the PR keeps its body, and the attachments are appended
    /// to it), and attach `attach` (at most [`MAX_ATTACHMENTS`]). The PR is
    /// updated even when some uploads fail: those files are returned. With
    /// neither a body nor anything to attach there is nothing to do.
    fn edit_pr_proof(
        &self,
        _repo_dir: &Path,
        _pr_url: &str,
        _body: Option<&str>,
        _attach: &[Attachment],
    ) -> Result<Vec<PathBuf>, ForgeError> {
        Err(ForgeError::Unsupported)
    }

    /// The body of the PR at `pr_url`, as it is now.
    fn pr_body(&self, _repo_dir: &Path, _pr_url: &str) -> Result<String, ForgeError> {
        Err(ForgeError::Unsupported)
    }

    /// Whether this backend can attach files to a PR it creates or edits.
    fn supports_attach(&self) -> bool {
        false
    }
}

/// A file to upload with a PR (an image or a video), shown with `alt` as
/// its alt text. An empty `alt` sends none (a video takes none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub path: PathBuf,
    pub alt: String,
}

/// A PR's head commit with the state of every check reported on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadChecks {
    pub head: String,
    /// The branch the PR is based on (`baseRefName`): the default branch,
    /// or for a stacked PR the branch below it. Empty when gh did not say.
    pub base: String,
    pub state: PrState,
    /// Whether GitHub can merge the PR: `MERGEABLE`, `CONFLICTING` or
    /// `UNKNOWN` (still computing); `None` when gh did not say.
    pub mergeable: Option<String>,
    pub checks: Vec<CheckDetail>,
}

/// One check on a PR's head, with where to read more about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckDetail {
    pub name: String,
    pub status: CheckStatus,
    pub url: Option<String>,
}

/// A request to open a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreatePrRequest {
    pub branch: String,
    pub title: String,
    pub body: String,
    /// Base branch; `None` lets gh pick the repo's default.
    pub base: Option<String>,
    pub draft: bool,
    /// Files to upload with it (at most [`MAX_ATTACHMENTS`]; any past that
    /// are not sent and count as failed).
    pub attach: Vec<Attachment>,
}
