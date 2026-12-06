//! GitHub backend: shells out to the `gh` CLI and parses its `--json` output.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

use crate::issues::{repo_of_url, Issue};
use crate::runner::{CommandOutput, CommandRunner, SystemRunner};
use crate::{
    Attachment, CheckDetail, CheckRun, CheckStatus, CreatePrRequest, Forge, ForgeError, HeadChecks,
    MergeMethod, MergeMethods, MergeOutcome, PrInfo, PrReview, PrState, PrWatch, ReviewComment,
    MAX_ATTACHMENTS,
};

/// `gh`-CLI-backed [`Forge`]. Reuses the user's `gh auth login` — zero auth
/// work in the harness (§6.3).
pub struct GhCli<R: CommandRunner = SystemRunner> {
    runner: R,
    available: bool,
    /// Whether `gh pr create --help` lists `--attach`, read once.
    attach: OnceLock<bool>,
    /// Where a PR body is written for gh to read (`--body-file`), relative
    /// to the repo folder of the call; `None` passes it as `--body`.
    body_file: Option<PathBuf>,
}

impl GhCli<SystemRunner> {
    /// Probe for a usable `gh` binary (`gh --version`). A missing binary is
    /// not an error: the instance is constructed with `available() == false`
    /// and every data call returns [`ForgeError::Unavailable`] (R7).
    pub fn new() -> Self {
        Self::with_runner(SystemRunner)
    }
}

impl Default for GhCli<SystemRunner> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R: CommandRunner> GhCli<R> {
    /// Construct with a custom runner (tests inject recorded output here).
    /// Probes `gh --version` through the runner.
    pub fn with_runner(runner: R) -> Self {
        let available = matches!(
            runner.run(None, "gh", &["--version"]),
            Ok(ref out) if out.success()
        );
        GhCli {
            runner,
            available,
            attach: OnceLock::new(),
            body_file: None,
        }
    }

    /// Hand each PR body to gh as a file (`--body-file <path>`) instead of
    /// on its command line, which has a length limit on Windows: written at
    /// `path` (relative to the repo folder of the call, its folder made if
    /// missing) just before gh runs, and removed once it returns. gh reads
    /// the paths the body references relative to the file's folder, falling
    /// back to the repo folder.
    pub fn with_body_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.body_file = Some(path.into());
        self
    }

    /// The injected runner (tests assert on the exact argv it received).
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn ensure_available(&self) -> Result<(), ForgeError> {
        if self.available {
            Ok(())
        } else {
            Err(ForgeError::Unavailable)
        }
    }

    /// The pull request at `url`, read by number (`gh pr view`), or `None`
    /// when gh fails or prints something unexpected.
    fn pr_by_url(&self, repo_dir: &Path, url: &str) -> Option<PrInfo> {
        let out = self
            .run_gh(
                repo_dir,
                &[
                    "pr",
                    "view",
                    "--json",
                    "number,state,isDraft,title,url",
                    "--",
                    url,
                ],
            )
            .ok()?;
        if !out.success() {
            return None;
        }
        let pr: GhPrView = serde_json::from_str(&out.stdout).ok()?;
        Some(PrInfo {
            number: pr.number,
            state: map_pr_state(&pr.state, pr.is_draft).ok()?,
            title: pr.title,
            url: pr
                .url
                .filter(|u| u.starts_with("https://") || u.starts_with("http://")),
            attach_failed: Vec::new(),
        })
    }

    /// The arguments that hand gh `body`: `--body-file <path>` with the file
    /// written ([`Self::with_body_file`]; it is removed when the guard
    /// drops), else `--body <body>`.
    fn body_args(
        &self,
        repo_dir: &Path,
        body: &str,
    ) -> Result<(Vec<String>, Option<BodyFile>), ForgeError> {
        let Some(rel) = &self.body_file else {
            return Ok((vec!["--body".to_string(), body.to_string()], None));
        };
        let path = repo_dir.join(rel);
        // A file (or a link) left there is removed first, and the body goes
        // to a new file: never written through a link to somewhere else.
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            })
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
            })
            .and_then(|mut file| std::io::Write::write_all(&mut file, body.as_bytes()));
        if let Err(e) = written {
            return Err(ForgeError::CommandFailed {
                message: format!("could not write the PR body to {}: {e}", path.display()),
            });
        }
        Ok((
            vec![
                "--body-file".to_string(),
                rel.to_string_lossy().into_owned(),
            ],
            Some(BodyFile(path)),
        ))
    }

    /// Whether gh is signed in to github.com: it has a token for it. Not
    /// `gh auth status`, which checks every account on every host over the
    /// network and fails when any one of them does (offline, or a stale
    /// Enterprise sign-in), while this reads only gh's own config. False
    /// when gh is missing.
    pub fn authenticated(&self) -> bool {
        // The token itself is only looked at, never kept or logged.
        self.available
            && self
                .run_gh(
                    Path::new("."),
                    &["auth", "token", "--hostname", "github.com"],
                )
                .is_ok_and(|out| out.success() && !out.stdout.trim().is_empty())
    }

    /// Issues of the repo at `repo_dir`: the open ones with `label`, else
    /// those (open or closed) matching `query`, else just the open ones.
    /// Bodies are left empty; [`Self::issue_view`] reads one.
    pub fn issue_list(
        &self,
        repo_dir: &Path,
        label: Option<&str>,
        query: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Issue>, ForgeError> {
        self.ensure_available()?;
        let limit = limit.to_string();
        let mut args = vec![
            "issue",
            "list",
            "--limit",
            &limit,
            "--json",
            "number,title,url,labels,state,assignees",
        ];
        match (label, query) {
            (Some(label), _) => args.extend_from_slice(&["--state", "open", "--label", label]),
            (None, Some(query)) => args.extend_from_slice(&["--state", "all", "--search", query]),
            (None, None) => args.extend_from_slice(&["--state", "open"]),
        }
        let out = self.run_gh(repo_dir, &args)?;
        if !out.success() {
            return Err(command_failed("gh issue list", &out));
        }
        let issues: Vec<GhIssue> =
            serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
                message: format!("gh issue list output: {e}"),
            })?;
        Ok(issues.into_iter().filter_map(GhIssue::into_issue).collect())
    }

    /// Issue `number` with its body, or `None` when the repo has no such
    /// issue or the number is a pull request's (which gh may refuse, or
    /// answer with the PR's `/pull/` URL).
    pub fn issue_view(&self, repo_dir: &Path, number: u64) -> Result<Option<Issue>, ForgeError> {
        self.ensure_available()?;
        let number = number.to_string();
        let out = self.run_gh(
            repo_dir,
            &[
                "issue",
                "view",
                &number,
                "--json",
                "number,title,body,url,labels,state,assignees",
            ],
        )?;
        if !out.success() {
            let stderr = &out.stderr;
            if stderr.contains("Could not resolve to an issue")
                || stderr.contains("not found")
                || stderr.contains("pull request")
            {
                return Ok(None);
            }
            return Err(command_failed("gh issue view", &out));
        }
        let issue: GhIssue = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh issue view output: {e}"),
        })?;
        Ok(issue.into_issue())
    }

    /// Comment on issue `number` of `repo` (`owner/name`), or, without
    /// one, of the repo at `repo_dir`. Naming the repo means the comment
    /// lands on the issue even after the folder's remotes changed; the
    /// folder is then only where gh runs, and not needed to exist.
    pub fn issue_comment(
        &self,
        repo_dir: &Path,
        repo: Option<&str>,
        number: u64,
        body: &str,
    ) -> Result<(), ForgeError> {
        self.ensure_available()?;
        let number = number.to_string();
        let mut args = vec!["issue", "comment", &number];
        if let Some(repo) = repo {
            args.extend_from_slice(&["-R", repo]);
        }
        args.extend_from_slice(&["--body", body]);
        // Spawning in a folder that's gone fails before gh even runs.
        let cwd = Some(repo_dir).filter(|d| repo.is_none() || d.is_dir());
        let out = self
            .runner
            .run(cwd, "gh", &args)
            .map_err(|e| ForgeError::CommandFailed {
                message: format!("failed to spawn gh: {e}"),
            })?;
        if out.success() {
            return Ok(());
        }
        Err(command_failed("gh issue comment", &out))
    }

    /// The PR at `pr_url` with its head, checks, mergeability and reviews;
    /// `None` when it is gone.
    pub fn pr_watch(&self, repo_dir: &Path, pr_url: &str) -> Result<Option<PrWatch>, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(
            repo_dir,
            &[
                "pr",
                "view",
                "--json",
                "number,url,headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup,reviews",
                "--",
                pr_url,
            ],
        )?;
        if !out.success() {
            if is_no_pr_error(&out.stderr) || out.stderr.contains("Could not resolve to a PullRequest") {
                return Ok(None);
            }
            return Err(command_failed("gh pr view", &out));
        }
        let view: GhPrWatch = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh pr view output: {e}"),
        })?;
        Ok(Some(PrWatch {
            number: view.number,
            url: view.url,
            head: view.head_ref_oid,
            base: view.base_ref_name,
            state: map_pr_state(&view.state, view.is_draft)?,
            mergeable: view.mergeable.filter(|m| !m.is_empty()),
            checks: view
                .status_check_rollup
                .iter()
                .map(map_rollup_entry)
                .collect(),
            reviews: view
                .reviews
                .into_iter()
                .map(|r| PrReview {
                    id: r.id,
                    author: r.author.map(|a| a.login).unwrap_or_default(),
                    body: r.body,
                    state: r.state,
                })
                .collect(),
        }))
    }

    /// Every line comment on PR `number` of `repo` (`owner/name`).
    pub fn pr_review_comments(
        &self,
        repo_dir: &Path,
        repo: &str,
        number: u64,
    ) -> Result<Vec<ReviewComment>, ForgeError> {
        self.ensure_available()?;
        let path = format!("repos/{repo}/pulls/{number}/comments?per_page=100");
        let out = self.run_gh(repo_dir, &["api", "--paginate", &path])?;
        if !out.success() {
            return Err(command_failed("gh api", &out));
        }
        // `--paginate` writes one JSON array per page, back to back.
        let mut comments = Vec::new();
        for page in serde_json::Deserializer::from_str(&out.stdout).into_iter::<Vec<GhReviewComment>>()
        {
            let page = page.map_err(|e| ForgeError::Parse {
                message: format!("gh api output: {e}"),
            })?;
            comments.extend(page.into_iter().map(|c| ReviewComment {
                id: c.id,
                author: c.user.map(|u| u.login).unwrap_or_default(),
                body: c.body,
                path: c.path,
                line: c.line.or(c.original_line),
                url: c.html_url,
            }));
        }
        Ok(comments)
    }

    /// The login of the signed-in user.
    pub fn viewer_login(&self, repo_dir: &Path) -> Result<String, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(repo_dir, &["api", "user", "--jq", ".login"])?;
        if !out.success() {
            return Err(command_failed("gh api user", &out));
        }
        let login = out.stdout.trim();
        if login.is_empty() {
            return Err(ForgeError::Parse {
                message: "gh api user printed no login".into(),
            });
        }
        Ok(login.to_string())
    }

    /// The merge methods `repo` (`owner/name`) allows.
    pub fn merge_methods(&self, repo_dir: &Path, repo: &str) -> Result<MergeMethods, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(
            repo_dir,
            &[
                "repo",
                "view",
                repo,
                "--json",
                "squashMergeAllowed,mergeCommitAllowed,rebaseMergeAllowed",
            ],
        )?;
        if !out.success() {
            return Err(command_failed("gh repo view", &out));
        }
        let m: GhMergeMethods = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh repo view output: {e}"),
        })?;
        Ok(MergeMethods {
            squash: m.squash_merge_allowed,
            merge: m.merge_commit_allowed,
            rebase: m.rebase_merge_allowed,
        })
    }

    /// Merge the PR at `pr_url`, only while its head is still `head` (the
    /// commit the user was shown): GitHub refuses the merge otherwise, and
    /// that refusal is [`ForgeError::HeadMoved`]. A `head` that is not a
    /// commit id merges nothing. Any other failure carries gh's own words,
    /// which the app shows as they are.
    pub fn merge_pr(
        &self,
        repo_dir: &Path,
        pr_url: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<(), ForgeError> {
        if !is_commit_id(head) {
            return Err(ForgeError::CommandFailed {
                message: "the pull request's head commit is not known".to_string(),
            });
        }
        self.ensure_available()?;
        let out = self.run_gh(
            repo_dir,
            &["pr", "merge", method.flag(), "--match-head-commit", head, "--", pr_url],
        )?;
        if out.success() {
            return Ok(());
        }
        // Told by the head itself, not by gh's wording.
        if matches!(self.pr_head(repo_dir, pr_url), Ok(Some(now)) if now != head) {
            return Err(ForgeError::HeadMoved);
        }
        Err(ForgeError::CommandFailed {
            message: out.stderr.trim().to_string(),
        })
    }

    /// [`merge_pr`](Self::merge_pr), then read the PR back: in a repository
    /// with a merge queue, `gh pr merge` succeeding may only have queued it.
    pub fn merge_and_confirm(
        &self,
        repo_dir: &Path,
        pr_url: &str,
        method: MergeMethod,
        head: &str,
    ) -> Result<MergeOutcome, ForgeError> {
        self.merge_pr(repo_dir, pr_url, method, head)?;
        let state = self
            .pr_watch(repo_dir, pr_url)
            .ok()
            .flatten()
            .map(|w| w.state);
        Ok(MergeOutcome::from_state(state))
    }

    /// The head commit of the PR at `pr_url`, as GitHub has it now; `None`
    /// when there is no such PR.
    pub fn pr_head(&self, repo_dir: &Path, pr_url: &str) -> Result<Option<String>, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(repo_dir, &["pr", "view", "--json", "headRefOid", "--", pr_url])?;
        if !out.success() {
            if is_no_pr_error(&out.stderr) || out.stderr.contains("Could not resolve to") {
                return Ok(None);
            }
            return Err(command_failed("gh pr view", &out));
        }
        let view: GhHead = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh pr view output: {e}"),
        })?;
        Ok(Some(view.head_ref_oid))
    }

    /// Every path the PR at `pr_url` changes, as GitHub lists them: each
    /// file's path, and for a renamed one the path it had. A list GitHub
    /// cut short ([`MAX_LISTED_PR_FILES`]) is an error, as is any failed
    /// read: never a list that may miss a file.
    pub fn pr_changed_files(&self, repo_dir: &Path, pr_url: &str) -> Result<Vec<String>, ForgeError> {
        let (host, repo, number) = pr_api_parts(pr_url)?;
        self.ensure_available()?;
        let path = format!("repos/{repo}/pulls/{number}/files?per_page=100");
        let out = self.run_gh(repo_dir, &["api", "--hostname", &host, "--paginate", &path])?;
        if !out.success() {
            return Err(command_failed("gh api", &out));
        }
        let mut files = Vec::new();
        let mut listed = 0;
        for page in serde_json::Deserializer::from_str(&out.stdout).into_iter::<Vec<GhPrFile>>() {
            let page = page.map_err(|e| ForgeError::Parse {
                message: format!("gh api output: {e}"),
            })?;
            for file in page {
                listed += 1;
                files.push(file.filename);
                files.extend(file.previous_filename);
            }
        }
        if listed >= MAX_LISTED_PR_FILES {
            return Err(ForgeError::Parse {
                message: format!("the pull request changes more files than GitHub lists ({MAX_LISTED_PR_FILES})"),
            });
        }
        Ok(files)
    }

    /// Whether branch `base` of the repository of the PR at `pr_url` has
    /// GitHub Actions workflow files (`.github/workflows/*.yml` or
    /// `*.yaml`), as GitHub has the branch: never read from a local
    /// checkout. No such folder is `false`; any other failed read is an
    /// error.
    pub fn base_has_workflows(&self, repo_dir: &Path, pr_url: &str, base: &str) -> Result<bool, ForgeError> {
        let (host, repo, _) = pr_api_parts(pr_url)?;
        if base.trim().is_empty() {
            return Err(ForgeError::Parse {
                message: "the pull request names no base branch".to_string(),
            });
        }
        self.ensure_available()?;
        let path = format!("repos/{repo}/contents/.github/workflows?ref={}", query_encode(base));
        let out = self.run_gh(repo_dir, &["api", "--hostname", &host, &path])?;
        if !out.success() {
            if out.stderr.contains("HTTP 404") {
                return Ok(false);
            }
            return Err(command_failed("gh api", &out));
        }
        let listing: serde_json::Value = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh api output: {e}"),
        })?;
        // A file where the folder should be holds no workflows.
        let Some(entries) = listing.as_array() else {
            return Ok(false);
        };
        Ok(entries.iter().any(|e| {
            let name = e.get("name").and_then(|n| n.as_str()).unwrap_or_default();
            let ext = name.rsplit_once('.').map(|(_, x)| x).unwrap_or_default();
            e.get("type").and_then(|t| t.as_str()) == Some("file")
                && (ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml"))
        }))
    }

    fn run_gh(&self, repo_dir: &Path, args: &[&str]) -> Result<CommandOutput, ForgeError> {
        self.runner
            .run(Some(repo_dir), "gh", args)
            .map_err(|e| ForgeError::CommandFailed {
                message: format!("failed to spawn gh: {e}"),
            })
    }
}

/// The most files GitHub lists for one pull request: a PR with this many
/// may have more.
pub const MAX_LISTED_PR_FILES: usize = 3000;

/// Whether `s` is a full commit id (40 or 64 hex digits).
fn is_commit_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The host, `owner/name` and number of a pull request link
/// `http(s)://<host>/<owner>/<name>/pull/<n>`, for `gh api`.
fn pr_api_parts(url: &str) -> Result<(String, String, u64), ForgeError> {
    let bad = || ForgeError::Parse {
        message: format!("not a pull request link: {url}"),
    };
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
        return Err(bad());
    }
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    let [host, owner, name, "pull", number] = parts.as_slice() else {
        return Err(bad());
    };
    let plain = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['-', '.'])
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !plain(host) || !plain(owner) || !plain(name) {
        return Err(bad());
    }
    let number = number.parse().map_err(|_| bad())?;
    Ok((host.to_ascii_lowercase(), format!("{owner}/{name}"), number))
}

/// `s` for a URL query value: every byte but an unreserved one
/// (`A-Z a-z 0-9 - . _ ~`) percent-encoded.
fn query_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn command_failed(what: &str, out: &CommandOutput) -> ForgeError {
    ForgeError::CommandFailed {
        message: format!(
            "{what} failed ({}): {}",
            os_compat::process::exit_text(out.status),
            out.stderr.trim()
        ),
    }
}

/// Wire shape of `gh issue list|view --json number,title,body,url,labels,state,assignees`
/// (`body` only from `view`).
#[derive(Deserialize)]
struct GhIssue {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    url: String,
    #[serde(default)]
    labels: Vec<GhIssueLabel>,
    /// `OPEN` | `CLOSED`
    #[serde(default)]
    state: String,
    #[serde(default)]
    assignees: Vec<GhIssueAssignee>,
}

#[derive(Deserialize)]
struct GhIssueLabel {
    name: String,
}

#[derive(Deserialize)]
struct GhIssueAssignee {
    login: String,
}

impl GhIssue {
    /// `None` when the URL names no repository: such an issue cannot be
    /// told apart from another repo's, so it is dropped.
    fn into_issue(self) -> Option<Issue> {
        Some(Issue {
            repo: repo_of_url(&self.url)?,
            number: self.number,
            title: self.title,
            body: self.body,
            url: self.url,
            labels: self.labels.into_iter().map(|l| l.name).collect(),
            open: self.state == "OPEN",
            assignee: self.assignees.into_iter().next().map(|a| a.login),
        })
    }
}

/// A PR body written for gh to read, removed when dropped.
struct BodyFile(PathBuf);

impl Drop for BodyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Wire shape of `gh pr view --json body`.
#[derive(Deserialize)]
struct GhPrBody {
    #[serde(default)]
    body: String,
}

/// Wire shape of one element of `gh pr list --head <branch> --author @me
/// --state all --json number,state,isDraft,title,url`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrView {
    number: u64,
    /// `OPEN` | `CLOSED` | `MERGED`
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    title: String,
    url: Option<String>,
}

/// Wire shape of one element of `gh pr checks --json name,state,bucket`.
#[derive(Deserialize)]
struct GhCheck {
    #[serde(default)]
    name: String,
    /// Raw state, e.g. `SUCCESS`, `FAILURE`, `IN_PROGRESS`, `QUEUED`, ...
    #[serde(default)]
    state: String,
    /// `pass` | `fail` | `pending` | `skipping` | `cancel`
    #[serde(default)]
    bucket: String,
}

/// Wire shape of `gh pr view --json headRefOid`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhHead {
    head_ref_oid: String,
}

/// One entry of `gh api repos/<o>/<r>/pulls/<n>/files`.
#[derive(Deserialize)]
struct GhPrFile {
    filename: String,
    #[serde(default)]
    previous_filename: Option<String>,
}

/// Wire shape of `gh pr view --json headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhHeadChecks {
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    base_ref_name: String,
    state: String,
    #[serde(default)]
    is_draft: bool,
    /// `MERGEABLE` | `CONFLICTING` | `UNKNOWN`
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<GhRollupEntry>,
}

/// Wire shape of `gh pr view --json number,url,headRefOid,...,reviews`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrWatch {
    number: u64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    base_ref_name: String,
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default)]
    status_check_rollup: Vec<GhRollupEntry>,
    #[serde(default)]
    reviews: Vec<GhReview>,
}

#[derive(Deserialize)]
struct GhReview {
    #[serde(default)]
    id: String,
    #[serde(default)]
    author: Option<GhLogin>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct GhLogin {
    #[serde(default)]
    login: String,
}

/// One entry of `GET repos/{repo}/pulls/{n}/comments`.
#[derive(Deserialize)]
struct GhReviewComment {
    id: u64,
    #[serde(default)]
    user: Option<GhLogin>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    path: String,
    /// Null once the commented line is outdated.
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    original_line: Option<u64>,
    #[serde(default)]
    html_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhMergeMethods {
    #[serde(default)]
    squash_merge_allowed: bool,
    #[serde(default)]
    merge_commit_allowed: bool,
    #[serde(default)]
    rebase_merge_allowed: bool,
}

/// One `statusCheckRollup` entry: a `CheckRun` or a `StatusContext`. Fields
/// of the other kind are simply absent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhRollupEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    conclusion: String,
    #[serde(default)]
    details_url: Option<String>,
    #[serde(default)]
    context: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    target_url: Option<String>,
}

/// A COMPLETED CheckRun's conclusion. Anything unknown or empty is a failure:
/// never Running, which would wait out the whole CI timeout.
fn map_conclusion(conclusion: &str) -> CheckStatus {
    match conclusion {
        "SUCCESS" => CheckStatus::Pass,
        "SKIPPED" | "NEUTRAL" | "STALE" => CheckStatus::Skipped,
        _ => CheckStatus::Fail,
    }
}

/// A StatusContext's state; `PENDING`/`EXPECTED` are still running.
fn map_context_state(state: &str) -> CheckStatus {
    match state {
        "SUCCESS" => CheckStatus::Pass,
        "FAILURE" | "ERROR" => CheckStatus::Fail,
        _ => CheckStatus::Running,
    }
}

fn map_rollup_entry(e: &GhRollupEntry) -> CheckDetail {
    let non_empty = |u: &Option<String>| u.clone().filter(|u| !u.is_empty());
    if e.context.is_empty() {
        // A CheckRun still queued or in progress is running whatever its
        // (empty) conclusion says.
        let status = if e.status == "COMPLETED" {
            map_conclusion(&e.conclusion)
        } else {
            CheckStatus::Running
        };
        CheckDetail {
            name: e.name.clone(),
            status,
            url: non_empty(&e.details_url),
        }
    } else {
        CheckDetail {
            name: e.context.clone(),
            status: map_context_state(&e.state),
            url: non_empty(&e.target_url),
        }
    }
}

/// The pull request URL `gh pr create` prints as its last line, with its
/// number: only an `http(s)://…/pull/<n>` URL counts.
fn created_pr_url(stdout: &str) -> Option<(String, u64)> {
    let line = stdout.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    if !(line.starts_with("https://") || line.starts_with("http://")) {
        return None;
    }
    let (_, tail) = line.rsplit_once("/pull/")?;
    let number = tail.parse().ok()?;
    Some((line.to_string(), number))
}

/// The `--attach` arguments for `attach`: `<path>#<alt>`, or the bare path
/// when `alt` is empty, for the first [`MAX_ATTACHMENTS`]. Alt text is put
/// on one line, without `#` or `,`: how gh splits a value holding them is
/// not known.
fn attach_args(attach: &[Attachment]) -> Vec<String> {
    attach
        .iter()
        .take(MAX_ATTACHMENTS)
        .flat_map(|a| {
            let alt: String = a
                .alt
                .chars()
                .filter(|c| *c != '#' && *c != ',')
                .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                .collect();
            let alt = alt.trim();
            let path = a.path.to_string_lossy();
            let value = if alt.is_empty() {
                path.into_owned()
            } else {
                format!("{path}#{alt}")
            };
            ["--attach".to_string(), value]
        })
        .collect()
}

/// The attachments past [`MAX_ATTACHMENTS`], which are never sent.
fn over_the_cap(attach: &[Attachment]) -> Vec<PathBuf> {
    attach
        .iter()
        .skip(MAX_ATTACHMENTS)
        .map(|a| a.path.clone())
        .collect()
}

/// The attachments that did not upload when gh made or updated the PR but
/// exited non-zero: those of the sent ones whose path or file name gh's
/// `stderr` names, or all of them when it names none (gh's wording is not
/// relied on), with every one past the cap.
fn failed_uploads(attach: &[Attachment], stderr: &str) -> Vec<PathBuf> {
    let sent = &attach[..attach.len().min(MAX_ATTACHMENTS)];
    let named: Vec<PathBuf> = sent
        .iter()
        .filter(|a| {
            let path = a.path.to_string_lossy();
            let name = a.path.file_name().map(|n| n.to_string_lossy());
            stderr.contains(path.as_ref())
                || name.is_some_and(|n| !n.is_empty() && stderr.contains(n.as_ref()))
        })
        .map(|a| a.path.clone())
        .collect();
    let mut failed = if named.is_empty() {
        sent.iter().map(|a| a.path.clone()).collect()
    } else {
        named
    };
    failed.extend(over_the_cap(attach));
    failed
}

/// gh's stderr when a branch has no PR (`gh pr checks`):
/// `no pull requests found for branch "<name>"`.
///
/// Still needed for `pr checks`; `pr for_branch` no longer relies on it, since
/// `pr list` reports "none" as an empty array.
fn is_no_pr_error(stderr: &str) -> bool {
    stderr.contains("no pull requests found")
}

/// gh's stderr when a PR exists but has no checks:
/// `no checks reported on the '<branch>' branch`.
fn is_no_checks_error(stderr: &str) -> bool {
    stderr.contains("no checks reported")
}

fn map_pr_state(state: &str, is_draft: bool) -> Result<PrState, ForgeError> {
    match state {
        "OPEN" if is_draft => Ok(PrState::Draft),
        "OPEN" => Ok(PrState::Open),
        "MERGED" => Ok(PrState::Merged),
        "CLOSED" => Ok(PrState::Closed),
        other => Err(ForgeError::Parse {
            message: format!("unknown PR state {other:?}"),
        }),
    }
}

fn map_check(check: &GhCheck) -> CheckStatus {
    match check.bucket.as_str() {
        "pass" => CheckStatus::Pass,
        "fail" | "cancel" => CheckStatus::Fail,
        "pending" => CheckStatus::Running,
        "skipping" => CheckStatus::Skipped,
        // Unknown bucket (format drift, R7): fall back to the raw state.
        _ => match check.state.as_str() {
            "SUCCESS" | "COMPLETED" => CheckStatus::Pass,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "ACTION_REQUIRED" | "CANCELLED"
            | "STARTUP_FAILURE" => CheckStatus::Fail,
            "SKIPPED" | "NEUTRAL" => CheckStatus::Skipped,
            _ => CheckStatus::Running,
        },
    }
}

impl<R: CommandRunner> Forge for GhCli<R> {
    fn available(&self) -> bool {
        self.available
    }

    fn pr_for_branch(&self, repo_dir: &Path, branch: &str) -> Result<Option<PrInfo>, ForgeError> {
        self.ensure_available()?;
        // `gh pr list --head` rather than `gh pr view <branch>`: the latter
        // only resolves PRs whose head branch lives in the *base* repo, so a
        // fork-pushed worktree branch silently shows no badge (M1 §5, verified
        // against gh 2.95.0). `--author @me` keeps the list to the signed-in
        // user, including a pull request they opened from a fork, and leaves
        // out anyone else's pull request on the same head. `pr list` reports
        // "no PR" as an empty array on exit 0, so the fragile stderr-string
        // match goes away too. `--state all` stays: a merged or closed pull
        // request is still returned for outcome labeling. The sidebar poller
        // is what hides those from the badge.
        let out = self.run_gh(
            repo_dir,
            &[
                "pr",
                "list",
                "--head",
                branch,
                "--author",
                "@me",
                "--state",
                "all",
                "--json",
                "number,state,isDraft,title,url",
            ],
        )?;

        if !out.success() {
            if is_no_pr_error(&out.stderr) {
                return Ok(None);
            }
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr list failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }

        let prs: Vec<GhPrView> =
            serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
                message: format!("gh pr list output: {e}"),
            })?;

        // A branch can carry several PRs over its life (reopened, or closed then
        // superseded). Prefer a live one — that is what the badge is about —
        // and otherwise the most recent, which is the highest number.
        let Some(chosen) = prs
            .iter()
            .find(|pr| pr.state == "OPEN")
            .or_else(|| prs.iter().max_by_key(|pr| pr.number))
        else {
            return Ok(None);
        };

        Ok(Some(PrInfo {
            number: chosen.number,
            state: map_pr_state(&chosen.state, chosen.is_draft)?,
            title: chosen.title.clone(),
            url: chosen
                .url
                .clone()
                .filter(|url| url.starts_with("https://") || url.starts_with("http://")),
            attach_failed: Vec::new(),
        }))
    }

    fn create_pr(&self, repo_dir: &Path, req: &CreatePrRequest) -> Result<PrInfo, ForgeError> {
        self.ensure_available()?;

        // Every user-supplied value goes through `--flag value` rather than
        // being interpolated, and there are no positionals at all, so a branch
        // or title beginning with `-` cannot be read as an option (the same
        // arg-injection discipline as the `--` terminators elsewhere).
        let attach = attach_args(&req.attach);
        let (body, body_file) = self.body_args(repo_dir, &req.body)?;
        let mut args: Vec<&str> =
            vec!["pr", "create", "--head", &req.branch, "--title", &req.title];
        args.extend(body.iter().map(String::as_str));
        if let Some(base) = &req.base {
            args.extend_from_slice(&["--base", base]);
        }
        if req.draft {
            args.push("--draft");
        }
        args.extend(attach.iter().map(String::as_str));

        let out = self.run_gh(repo_dir, &args);
        drop(body_file);
        let out = out?;
        // Some attachments failed to upload: gh still made the PR, exits
        // non-zero and prints its URL. The PR is kept.
        let created = created_pr_url(&out.stdout);
        let partial = !out.success() && !req.attach.is_empty() && created.is_some();
        if !out.success() && !partial {
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr create failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }
        let attach_failed = if partial {
            failed_uploads(&req.attach, &out.stderr)
        } else {
            over_the_cap(&req.attach)
        };
        let with_failed = |pr: PrInfo| PrInfo {
            attach_failed: attach_failed.clone(),
            ..pr
        };

        // `gh pr create` prints the new PR's URL, not JSON. Read that PR by
        // its URL: gh looks it up by number. The branch read below filters on
        // `--author`, which sends gh through GitHub search, and search can
        // miss a PR made a second ago, failing a handoff whose PR exists.
        if let Some((url, _)) = &created {
            if let Some(pr) = self.pr_by_url(repo_dir, url) {
                return Ok(with_failed(pr));
            }
        }
        // A partial upload printed the URL: the PR is the one it names, not
        // whatever a lagging search finds.
        if !partial {
            if let Some(pr) = self.pr_for_branch(repo_dir, &req.branch)? {
                return Ok(with_failed(pr));
            }
        }
        // gh printed the URL, so the PR exists even if neither read sees it
        // yet: describe it from the request.
        match created {
            Some((url, number)) => Ok(with_failed(PrInfo {
                number,
                state: if req.draft {
                    PrState::Draft
                } else {
                    PrState::Open
                },
                title: req.title.clone(),
                url: Some(url),
                attach_failed: Vec::new(),
            })),
            None => Err(ForgeError::Parse {
                message: format!(
                    "gh pr create succeeded but no PR is visible for {:?}",
                    req.branch
                ),
            }),
        }
    }

    fn checks_for_branch(
        &self,
        repo_dir: &Path,
        branch: &str,
    ) -> Result<Vec<CheckRun>, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(
            repo_dir,
            &["pr", "checks", "--json", "name,state,bucket", "--", branch],
        )?;

        // Parse stdout first whenever it is JSON. Verified against gh 2.95.0
        // (docs/archive/m1-gh-verification.md §4): with `--json`, gh exits 0 regardless
        // of check outcome — its 1-means-failing / 8-means-pending convention
        // applies to the *human* output only. So the status tells us nothing
        // about the checks, and a non-zero status here means a real error.
        if let Ok(checks) = serde_json::from_str::<Vec<GhCheck>>(&out.stdout) {
            return Ok(checks
                .iter()
                .map(|c| CheckRun {
                    name: c.name.clone(),
                    status: map_check(c),
                })
                .collect());
        }

        if is_no_pr_error(&out.stderr) || is_no_checks_error(&out.stderr) {
            return Ok(Vec::new());
        }

        if !out.success() {
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr checks failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }

        Err(ForgeError::Parse {
            message: "gh pr checks output was not a JSON array".to_string(),
        })
    }

    fn pr_head_checks(
        &self,
        repo_dir: &Path,
        pr_url: &str,
    ) -> Result<Option<HeadChecks>, ForgeError> {
        self.ensure_available()?;
        // By URL (gh looks it up by number), after `--`: a branch lookup goes
        // through GitHub search and misses a PR made seconds ago.
        let out = self.run_gh(
            repo_dir,
            &[
                "pr",
                "view",
                "--json",
                "headRefOid,baseRefName,state,isDraft,mergeable,statusCheckRollup",
                "--",
                pr_url,
            ],
        )?;
        if !out.success() {
            if is_no_pr_error(&out.stderr) || out.stderr.contains("Could not resolve to") {
                return Ok(None);
            }
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr view failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }
        let view: GhHeadChecks =
            serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
                message: format!("gh pr view output: {e}"),
            })?;
        Ok(Some(HeadChecks {
            head: view.head_ref_oid,
            base: view.base_ref_name,
            state: map_pr_state(&view.state, view.is_draft)?,
            mergeable: view.mergeable.filter(|m| !m.is_empty()),
            checks: view
                .status_check_rollup
                .iter()
                .map(map_rollup_entry)
                .collect(),
        }))
    }

    fn failed_log(&self, repo_dir: &Path, run_id: u64) -> Result<String, ForgeError> {
        self.ensure_available()?;
        let id = run_id.to_string();
        let out = self.run_gh(repo_dir, &["run", "view", &id, "--log-failed"])?;
        if !out.success() {
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh run view failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }
        Ok(out.stdout)
    }

    fn mark_ready(&self, repo_dir: &Path, pr_url: &str) -> Result<(), ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(repo_dir, &["pr", "ready", "--", pr_url])?;
        if out.success() {
            return Ok(());
        }
        Err(ForgeError::CommandFailed {
            message: format!(
                "gh pr ready failed ({}): {}",
                os_compat::process::exit_text(out.status),
                out.stderr.trim()
            ),
        })
    }

    fn edit_pr_proof(
        &self,
        repo_dir: &Path,
        pr_url: &str,
        body: Option<&str>,
        attach: &[Attachment],
    ) -> Result<Vec<PathBuf>, ForgeError> {
        self.ensure_available()?;
        if body.is_none() && attach.is_empty() {
            return Ok(Vec::new());
        }
        // The body as `create_pr` hands it (a file, when one is set: the
        // runner has no stdin to feed `--body-file -`); none keeps the PR's
        // own, gh appending the attachments. The URL comes after `--`.
        let attach_args = attach_args(attach);
        let (body_args, body_file) = match body {
            Some(body) => self.body_args(repo_dir, body)?,
            None => (Vec::new(), None),
        };
        let mut args: Vec<&str> = vec!["pr", "edit"];
        args.extend(body_args.iter().map(String::as_str));
        args.extend(attach_args.iter().map(String::as_str));
        args.extend_from_slice(&["--", pr_url]);
        let out = self.run_gh(repo_dir, &args);
        drop(body_file);
        let out = out?;
        if out.success() {
            return Ok(over_the_cap(attach));
        }
        // Some uploads failed: gh still updated the PR and printed its URL.
        if !attach.is_empty() && created_pr_url(&out.stdout).is_some() {
            return Ok(failed_uploads(attach, &out.stderr));
        }
        Err(ForgeError::CommandFailed {
            message: format!(
                "gh pr edit failed ({}): {}",
                os_compat::process::exit_text(out.status),
                out.stderr.trim()
            ),
        })
    }

    fn pr_body(&self, repo_dir: &Path, pr_url: &str) -> Result<String, ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(repo_dir, &["pr", "view", "--json", "body", "--", pr_url])?;
        if !out.success() {
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr view failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }
        let view: GhPrBody = serde_json::from_str(&out.stdout).map_err(|e| ForgeError::Parse {
            message: format!("gh pr view output: {e}"),
        })?;
        Ok(view.body)
    }

    fn supports_attach(&self) -> bool {
        *self.attach.get_or_init(|| {
            self.available
                && self
                    .runner
                    .run(None, "gh", &["pr", "create", "--help"])
                    .is_ok_and(|out| {
                        out.stdout.contains("--attach") || out.stderr.contains("--attach")
                    })
        })
    }

    fn edit_pr_base(&self, repo_dir: &Path, pr_url: &str, base: &str) -> Result<(), ForgeError> {
        self.ensure_available()?;
        let out = self.run_gh(repo_dir, &["pr", "edit", "--base", base, "--", pr_url])?;
        if out.success() {
            return Ok(());
        }
        Err(ForgeError::CommandFailed {
            message: format!(
                "gh pr edit failed ({}): {}",
                os_compat::process::exit_text(out.status),
                out.stderr.trim()
            ),
        })
    }
}
