//! GitHub backend: shells out to the `gh` CLI and parses its `--json` output.

use std::path::Path;

use serde::Deserialize;

use crate::runner::{CommandOutput, CommandRunner, SystemRunner};
use crate::{
    CheckDetail, CheckRun, CheckStatus, CreatePrRequest, Forge, ForgeError, HeadChecks, PrInfo,
    PrState,
};

/// `gh`-CLI-backed [`Forge`]. Reuses the user's `gh auth login` — zero auth
/// work in the harness (§6.3).
pub struct GhCli<R: CommandRunner = SystemRunner> {
    runner: R,
    available: bool,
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
        GhCli { runner, available }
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
        })
    }

    fn run_gh(&self, repo_dir: &Path, args: &[&str]) -> Result<CommandOutput, ForgeError> {
        self.runner
            .run(Some(repo_dir), "gh", args)
            .map_err(|e| ForgeError::CommandFailed {
                message: format!("failed to spawn gh: {e}"),
            })
    }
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
        }))
    }

    fn create_pr(&self, repo_dir: &Path, req: &CreatePrRequest) -> Result<PrInfo, ForgeError> {
        self.ensure_available()?;

        // Every user-supplied value goes through `--flag value` rather than
        // being interpolated, and there are no positionals at all, so a branch
        // or title beginning with `-` cannot be read as an option (the same
        // arg-injection discipline as the `--` terminators elsewhere).
        let mut args: Vec<&str> = vec![
            "pr",
            "create",
            "--head",
            &req.branch,
            "--title",
            &req.title,
            "--body",
            &req.body,
        ];
        if let Some(base) = &req.base {
            args.extend_from_slice(&["--base", base]);
        }
        if req.draft {
            args.push("--draft");
        }

        let out = self.run_gh(repo_dir, &args)?;
        if !out.success() {
            return Err(ForgeError::CommandFailed {
                message: format!(
                    "gh pr create failed ({}): {}",
                    os_compat::process::exit_text(out.status),
                    out.stderr.trim()
                ),
            });
        }

        // `gh pr create` prints the new PR's URL, not JSON. Read that PR by
        // its URL: gh looks it up by number. The branch read below filters on
        // `--author`, which sends gh through GitHub search, and search can
        // miss a PR made a second ago, failing a handoff whose PR exists.
        let created = created_pr_url(&out.stdout);
        if let Some((url, _)) = &created {
            if let Some(pr) = self.pr_by_url(repo_dir, url) {
                return Ok(pr);
            }
        }
        if let Some(pr) = self.pr_for_branch(repo_dir, &req.branch)? {
            return Ok(pr);
        }
        // gh printed the URL, so the PR exists even if neither read sees it
        // yet: describe it from the request.
        match created {
            Some((url, number)) => Ok(PrInfo {
                number,
                state: if req.draft {
                    PrState::Draft
                } else {
                    PrState::Open
                },
                title: req.title.clone(),
                url: Some(url),
            }),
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
        // (docs/m1-gh-verification.md §4): with `--json`, gh exits 0 regardless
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
