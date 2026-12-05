//! What a task's PR needs from the app: reviews, line comments, the merge
//! methods a repo allows, and the one way to merge.

use crate::{CheckDetail, PrState};

/// A PR with what the watcher looks at: its head, checks, mergeability and
/// the reviews left on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrWatch {
    pub number: u64,
    pub url: String,
    pub head: String,
    pub base: String,
    pub state: PrState,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`; `None` when gh did not say.
    pub mergeable: Option<String>,
    pub checks: Vec<CheckDetail>,
    pub reviews: Vec<PrReview>,
}

/// One review (the summary a reviewer submits, not a line comment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReview {
    pub id: String,
    pub author: String,
    /// Empty when the reviewer only left line comments.
    pub body: String,
    /// `COMMENTED`, `APPROVED`, `CHANGES_REQUESTED`, `DISMISSED`, `PENDING`.
    pub state: String,
}

/// One comment on a line of the diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewComment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub path: String,
    /// The line it sits on; for an outdated comment, the line it was made on.
    pub line: Option<u64>,
    pub url: String,
}

/// The merge methods a repo allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeMethods {
    pub squash: bool,
    pub merge: bool,
    pub rebase: bool,
}

/// How to merge a PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    /// The `gh pr merge` flag.
    pub fn flag(self) -> &'static str {
        match self {
            MergeMethod::Squash => "--squash",
            MergeMethod::Merge => "--merge",
            MergeMethod::Rebase => "--rebase",
        }
    }

    /// The name GitHub gives the method on its merge button.
    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Squash => "Squash and merge",
            MergeMethod::Merge => "Create a merge commit",
            MergeMethod::Rebase => "Rebase and merge",
        }
    }
}

/// What a merge that `gh` accepted turned out to be, read back from the PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeOutcome {
    /// The PR is merged.
    Merged,
    /// The PR is still open: the repository's merge queue took it.
    Queued,
    /// The PR's state could not be read back (or was not what a merge
    /// leaves); nothing is assumed.
    Unconfirmed,
}

impl MergeOutcome {
    /// The outcome for the PR's state as read after the merge (`None`:
    /// unreadable).
    pub fn from_state(state: Option<crate::PrState>) -> Self {
        match state {
            Some(crate::PrState::Merged) => MergeOutcome::Merged,
            Some(crate::PrState::Open | crate::PrState::Draft) => MergeOutcome::Queued,
            Some(crate::PrState::Closed) | None => MergeOutcome::Unconfirmed,
        }
    }
}

/// `owner/repo` of a `https://github.com/owner/repo/pull/N` URL; anything
/// else (an issue, another host, garbage) is `None`.
pub fn repo_of_pr_url(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))?;
    let parts: Vec<&str> = rest.split('/').collect();
    let [owner, name, "pull", number] = parts.as_slice() else {
        return None;
    };
    if owner.is_empty()
        || name.is_empty()
        || number.is_empty()
        || !number.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(format!("{owner}/{name}"))
}
