//! Building and opening the pull request: the proof and body a run's PR
//! carries, opening or finding it, and the workspace methods that hand a
//! run over, hold it, and open its PR.

use super::*;

use ::factory::{Blueprint, ForemanJob, Run, RunState, Step};
use forge::Forge;
use std::collections::BTreeMap;
use super::factory::{
    chain_building, chain_size, closes_for, Deadlines, deliver_plan, deliver_reads, delivered_outputs, DeliverPlan,
    dismiss_held_on_disk, DiskMarkDone, expect_link, FACTORY_FOOTER_MARK, foreman_fail, handoff_note,
    handoff_request_with, held_retry_blocked, hold_at_handoff, idea_name, item_pr_base, ItemPart, last_green_commit,
    linked, live_pr, live_pr_info, mark_held_ready, mark_pr_ready, MARKED_READY_NOTE, MAX_CAPTION, no_pr_note,
    one_line, open_pr_url, Opened, plan_path, pr_link, pr_outputs, PROOF_EXTENSIONS, ReadyJob, reverify_or_hold,
    run_pr_url, stack_pr, VIDEO_EXTENSIONS, with_closes,
};
use super::factory_restack::{DeadlineRunner, deliver_goes_on, forge_error_text};

const MAX_RISK_REPORT: usize = 8000;

/// `text` cut to `max` characters, with `…` after the cut.
pub(super) fn capped(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Why proof was not attached when the GitHub CLI is too old to.
pub(crate) const CANT_ATTACH: &str = "the GitHub CLI here can't attach proof; update gh";

/// What the latest Done attempt of `bp`'s verify stage found; `None` when
/// `bp` has no verify stage or it never finished.
pub(crate) fn run_verify_outcome(run: &Run, bp: &Blueprint) -> Option<::factory::VerifyOutcome> {
    let stage = bp.verify_stage()?;
    run.attempts
        .iter()
        .rev()
        .filter(|a| a.stage == stage)
        .find_map(|a| match &a.result {
            Some(::factory::StageResult::Done { outputs, .. }) => {
                Some(::factory::verify_outcome(outputs))
            }
            _ => None,
        })
}

/// One proof file that can be attached: the path the verify stage listed,
/// its caption, and the file to upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProofItem {
    pub(crate) listed: String,
    pub(crate) caption: String,
    pub(crate) file: forge::Attachment,
}

/// The proof files of `outcome` that can be attached, and each one that
/// can't with why. A file is proof when its path, relative to `cwd`,
/// resolves (links followed) inside `cwd`'s `.harness/proof/`, names a
/// file, and has a proof extension; at most [`forge::MAX_ATTACHMENTS`],
/// each file once.
pub(super) fn checked_proof(cwd: &Path, outcome: &::factory::VerifyOutcome) -> (Vec<ProofItem>, Vec<(String, String)>) {
    let root = std::fs::canonicalize(cwd).ok();
    let folder = root.as_ref().map(|r| r.join(".harness").join("proof"));
    let mut items: Vec<ProofItem> = Vec::new();
    let mut rejected = Vec::new();
    for proof in &outcome.proof {
        let listed = one_line(proof.path.trim());
        let why = (|| {
            let rel = Path::new(&listed);
            if listed.is_empty() {
                return Err("no path given");
            }
            if rel.is_absolute() || rel.has_root() {
                return Err("not a path in the worktree");
            }
            let ext = rel
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !PROOF_EXTENSIONS.contains(&ext.as_str()) {
                return Err("not an image or video");
            }
            // gh reads `<file>#<alt>`: a `#` in the path would cut it short.
            if listed.contains('#') {
                return Err("the path has a #");
            }
            let (Some(root), Some(folder)) = (&root, &folder) else {
                return Err("the worktree is gone");
            };
            // This guards against an agent's mistakes, not a hostile agent: a
            // hard link or copy into the folder, or a swap after this check,
            // still passes.
            // Joined onto `cwd` as given, not onto the canonical root: a
            // canonical Windows root is a `\\?\` path, which takes neither
            // `/` nor `..`.
            let Ok(resolved) = std::fs::canonicalize(cwd.join(rel)) else {
                return Err("missing");
            };
            if !resolved.starts_with(folder) {
                return Err("outside .harness/proof/");
            }
            if !resolved.is_file() {
                return Err("not a file");
            }
            // Uploaded by its path relative to the worktree, gh's working
            // directory, with no link left in it: `./.harness/proof/…`, with
            // `/` on every system. The body references the same file from
            // its own folder ([`body_ref`]), so gh rewrites the reference
            // to the upload.
            let Ok(tail) = resolved.strip_prefix(root) else {
                return Err("outside .harness/proof/");
            };
            let parts: Vec<String> = tail
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let file = format!("./{}", parts.join("/"));
            if file.contains('#') {
                return Err("the path has a #");
            }
            if file.contains(|c: char| c.is_whitespace() || "()[]<>".contains(c)) {
                return Err("the path has a character a Markdown link can't hold");
            }
            let file = PathBuf::from(file);
            if items.iter().any(|i| i.file.path == file) {
                return Err("listed twice");
            }
            if items.len() >= forge::MAX_ATTACHMENTS {
                return Err("more than 50 proof files");
            }
            let caption = capped(one_line(proof.caption.trim()).trim(), MAX_CAPTION);
            let caption = if caption.is_empty() { listed.clone() } else { caption };
            let alt = if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
                String::new()
            } else {
                caption.clone()
            };
            Ok(ProofItem {
                listed: listed.clone(),
                caption,
                file: forge::Attachment { path: file, alt },
            })
        })();
        match why {
            Ok(item) => items.push(item),
            Err(why) => rejected.push((listed, why.to_string())),
        }
    }
    (items, rejected)
}

/// The proof files of `outcome` (paths relative to `cwd`) that can be
/// attached, and a `<path>: <why>` line for each one that can't
/// ([`checked_proof`]).
#[cfg(test)]
pub(crate) fn proof_files(cwd: &Path, outcome: &::factory::VerifyOutcome) -> (Vec<forge::Attachment>, Vec<String>) {
    let (items, rejected) = checked_proof(cwd, outcome);
    (
        items.into_iter().map(|i| i.file).collect(),
        rejected.into_iter().map(|(path, why)| format!("{path}: {why}")).collect(),
    )
}

/// Where the PR body is written for gh to read (`--body-file`), relative to
/// the worktree: under `.harness/`, so it is never the agent's change, and
/// off gh's command line, which has a length limit on Windows (R26).
pub(crate) const PR_BODY_FILE: &str = ".harness/pr-body.md";

/// How the PR body references a proof file attached by `file`
/// (`./.harness/proof/…`, relative to the worktree, gh's working
/// directory): relative to the body file's folder, `.harness/`, the way gh
/// reads a body file's paths, so `./proof/…`. Both name the same file, so
/// gh rewrites the reference to the upload (R13).
pub(crate) fn body_ref(file: &Path) -> String {
    let file = file.to_string_lossy();
    match file.strip_prefix("./.harness/") {
        Some(rest) => format!("./{rest}"),
        None => file.into_owned(),
    }
}

/// An attached proof file's lines in the Proof section: its caption, and
/// under it the image reference gh rewrites to the upload.
fn proof_line(item: &ProofItem) -> String {
    let alt = item
        .caption
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    format!("- {}\n  ![{alt}]({})", item.caption, body_ref(&item.file.path))
}

/// What a run that verified puts in its PR: the verify outcome, the proof
/// files to attach, and those it can't, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrProof {
    pub(crate) outcome: ::factory::VerifyOutcome,
    pub(crate) items: Vec<ProofItem>,
    pub(crate) rejected: Vec<(String, String)>,
}

impl PrProof {
    /// `run`'s proof, its files checked in its worktree `cwd`; `None` when
    /// it has no verify outcome ([`run_verify_outcome`]).
    pub(crate) fn of(run: &Run, bp: &Blueprint, cwd: &Path) -> Option<Self> {
        let outcome = run_verify_outcome(run, bp)?;
        let (items, rejected) = checked_proof(cwd, &outcome);
        Some(PrProof { outcome, items, rejected })
    }

    /// The same proof when nothing can be attached: every file is not
    /// attached, `why`.
    pub(crate) fn unattached(&self, why: &str) -> Self {
        let mut rejected: Vec<(String, String)> = self
            .items
            .iter()
            .map(|i| (i.listed.clone(), why.to_string()))
            .collect();
        rejected.extend(self.rejected.iter().cloned());
        PrProof {
            outcome: self.outcome.clone(),
            items: Vec::new(),
            rejected,
        }
    }

    /// The files to upload.
    pub(crate) fn attachments(&self) -> Vec<forge::Attachment> {
        self.items.iter().map(|i| i.file.clone()).collect()
    }

    /// The `## Proof` section and the `## Merge risk` section (the risk
    /// report). The Proof section leads, for an app verify found broken,
    /// with `Verify found the change broken:` and each problem (with its fix
    /// when one was given); then `No UI change: <reason>` for a change with
    /// no UI, `Verify could not run the app: <reason>` for a UI change whose
    /// app would not start, or `No proof of the UI change.` for one with
    /// nothing to attach; then each attached file's caption with an inline
    /// reference to it ([`body_ref`]), and a `Not attached: <path>: <why>`
    /// line for each file left out.
    pub(crate) fn sections(&self) -> String {
        let mut lines = Vec::new();
        let outcome = &self.outcome;
        let line = |text: &str| capped(one_line(text.trim()).trim(), MAX_CAPTION);
        if outcome.works == ::factory::Works::Broken {
            if outcome.problems.is_empty() {
                lines.push("Verify found the change broken.".to_string());
            } else {
                lines.push("Verify found the change broken:".to_string());
            }
            for (problem, fix) in &outcome.problems {
                match fix.as_deref().map(line).filter(|f| !f.is_empty()) {
                    Some(fix) => lines.push(format!("- {} (fix: {fix})", line(problem))),
                    None => lines.push(format!("- {}", line(problem))),
                }
            }
        }
        let reason = one_line(outcome.ui_reason.trim());
        if !outcome.ui_change {
            lines.push(format!("No UI change: {reason}"));
        } else if outcome.works == ::factory::Works::CouldNotRun {
            lines.push(match reason.trim() {
                "" => "Verify could not run the app.".to_string(),
                reason => format!("Verify could not run the app: {reason}"),
            });
        } else if self.items.is_empty() {
            lines.push("No proof of the UI change.".to_string());
        }
        // Each file under its caption: gh replaces the reference to the
        // file it is given to attach with the upload.
        for item in &self.items {
            lines.push(proof_line(item));
        }
        for (path, why) in &self.rejected {
            lines.push(format!("- Not attached: {path}: {why}"));
        }
        let section = |heading: &str, text: &str| match text.trim() {
            "" => heading.to_string(),
            text => format!("{heading}\n\n{text}"),
        };
        format!(
            "{}\n\n{}",
            section("## Proof", &lines.join("\n")),
            section("## Merge risk", &capped(&self.outcome.risk_report, MAX_RISK_REPORT))
        )
    }

    /// The listed paths not attached when gh reports `failed` of the files
    /// it was sent: those left out first, then the failed uploads.
    fn not_attached(&self, failed: &[PathBuf]) -> Vec<String> {
        let mut paths: Vec<String> = self.rejected.iter().map(|(p, _)| p.clone()).collect();
        paths.extend(
            self.items
                .iter()
                .filter(|i| failed.contains(&i.file.path))
                .map(|i| i.listed.clone()),
        );
        paths
    }
}
/// The note for proof added to a PR the owner opened by hand, whose body
/// the factory leaves as it is (R25).
pub(crate) const KEPT_THEIR_BODY: &str = "added proof to a PR you opened; its description was left as you wrote it";

/// The note for a PR the owner opened by hand when there was no proof file
/// to add to it: nothing was changed.
pub(crate) const FOUND_THEIR_PR: &str = "found a PR you opened; its description was left as you wrote it";

/// [`open_or_find_pr`], with the PR's link and the attachments of `req`
/// that did not reach it: a create's failed uploads, or every one when the
/// create failed and the PR was found after. With `edit` (a run that
/// verified), a PR already open gets `req`'s
/// attachments ([`Forge::edit_pr_proof`]), and `req`'s body too when its
/// own body, read first, carries any factory run's footer
/// ([`FACTORY_FOOTER_MARK`], R25, R27). A PR the owner opened
/// (or whose body could not be read) keeps its body: gh appends the files
/// to it, the `kept` note saying so, and nothing is sent when there is no
/// file. An edit that fails leaves the PR as it was and the stage goes on,
/// every attachment not attached and the `note` saying why. `net`'s
/// deadlines name what was killed: a create (whose note replaces its own
/// error) or the edit.
pub(super) fn open_or_find_pr_with(
    forge: &impl Forge,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    edit: bool,
    net: &impl Deadlines,
) -> Result<Opened, String> {
    let all = || req.attach.iter().map(|a| a.path.clone()).collect::<Vec<_>>();
    let opened = |url: String, failed: Vec<PathBuf>, body_sent: bool| Opened {
        url,
        failed,
        note: None,
        kept: None,
        body_sent,
    };
    if let Some(pr) = live_pr_info(forge.pr_for_branch(cwd, &req.branch)) {
        if !edit {
            return Ok(opened(pr_link(&pr), Vec::new(), false));
        }
        let target = pr.url.clone().unwrap_or_else(|| pr.number.to_string());
        net.clear();
        let ours = forge
            .pr_body(cwd, &target)
            .inspect_err(|e| log::warn!("factory: could not read the PR's body, so it is left as it is: {e}"))
            .is_ok_and(|body| body.contains(FACTORY_FOOTER_MARK));
        // A read killed at its deadline is not the edit's.
        net.clear();
        if !ours && req.attach.is_empty() {
            return Ok(Opened {
                kept: Some(FOUND_THEIR_PR),
                ..opened(pr_link(&pr), Vec::new(), false)
            });
        }
        let body = ours.then_some(req.body.as_str());
        return Ok(match forge.edit_pr_proof(cwd, &target, body, &req.attach) {
            Ok(failed) => Opened {
                kept: (!ours).then_some(KEPT_THEIR_BODY),
                ..opened(pr_link(&pr), failed, ours)
            },
            Err(e) => {
                let why = net.note("it").unwrap_or_else(|| forge_error_text(&e));
                Opened {
                    note: Some(format!("couldn't update the PR's proof ({why})")),
                    ..opened(pr_link(&pr), all(), false)
                }
            }
        });
    }
    net.clear();
    match forge.create_pr(cwd, req) {
        Ok(pr) => Ok(opened(pr_link(&pr), pr.attach_failed, true)),
        Err(e) => {
            let note = net.note("opening the PR");
            live_pr(forge.pr_for_branch(cwd, &req.branch))
                .map(|url| opened(url, all(), false))
                .ok_or_else(|| note.unwrap_or_else(|| forge_error_text(&e)))
        }
    }
}

/// The PR body `body` (as GitHub has it now, after a partial upload
/// rewrote the references to the files that uploaded) with each of
/// `failed`'s files taken out of the Proof section, its caption and its
/// image reference (which would show a broken image), and named on a
/// `Not attached: <path>: <why>` line instead, at the end of the section.
/// The text is otherwise kept as it is, line endings made `\n`.
pub(super) fn without_failed_uploads(body: &str, failed: &[&ProofItem], why: &str) -> String {
    let mut lines: Vec<String> = body.lines().map(String::from).collect();
    let mut moved = Vec::new();
    for item in failed {
        let reference = format!("]({})", body_ref(&item.file.path));
        let Some(at) = lines
            .iter()
            .position(|l| l.trim_start().starts_with("![") && l.trim_end().ends_with(&reference))
        else {
            continue;
        };
        lines.remove(at);
        if at > 0 && lines[at - 1] == format!("- {}", item.caption) {
            lines.remove(at - 1);
        }
        moved.push(format!("- Not attached: {}: {why}", item.listed));
    }
    if moved.is_empty() {
        return body.to_string();
    }
    // Before the blank lines that end the Proof section.
    let risk = lines.iter().position(|l| l == "## Merge risk").unwrap_or(lines.len());
    let mut at = risk;
    while at > 0 && lines[at - 1].trim().is_empty() {
        at -= 1;
    }
    lines.splice(at..at, moved);
    let mut text = lines.join("\n");
    if body.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Why a proof file the PR create or edit could not upload is not attached.
const UPLOAD_FAILED: &str = "the upload failed";

/// What a PR job hands its run that verified, beside the request: its
/// proof, and the same request with nothing attached, for a GitHub CLI
/// that can't attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlanProof {
    pub(crate) proof: PrProof,
    pub(crate) unattached: forge::CreatePrRequest,
}

/// The PR a job opens or finds ([`PrPlan::req`]), with the proof of a run
/// that verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrPlan {
    pub(crate) req: forge::CreatePrRequest,
    pub(crate) proof: Option<PlanProof>,
}

/// The PR job's plan: the request `build` makes with `proof`, and for a
/// run that verified, the one it makes with nothing attached
/// ([`CANT_ATTACH`]). `None` when there is nothing to open.
pub(super) fn pr_plan(
    proof: Option<PrProof>,
    build: impl Fn(Option<&PrProof>) -> Result<Option<forge::CreatePrRequest>, String>,
) -> Result<Option<PrPlan>, String> {
    let Some(req) = build(proof.as_ref())? else {
        return Ok(None);
    };
    let proof = match proof {
        Some(proof) => {
            let unattached = build(Some(&proof.unattached(CANT_ATTACH)))?.unwrap_or_else(|| req.clone());
            Some(PlanProof { proof, unattached })
        }
        None => None,
    };
    Ok(Some(PrPlan { req, proof }))
}

/// What a PR job did: the PR's link, and for a run that verified, what of
/// its proof reached the PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delivered {
    pub(crate) url: String,
    pub(crate) proof: Option<ProofReport>,
}

/// How many proof files reached the PR, the listed paths of those that
/// did not, whether the GitHub CLI here could not attach at all, why the
/// proof of a PR already open (or its body after a partial upload) could
/// not be updated, if it could not, and the note for a PR the owner opened
/// whose body was left as it is ([`KEPT_THEIR_BODY`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProofReport {
    pub(crate) attached: usize,
    pub(crate) not_attached: Vec<String>,
    pub(crate) cant_attach: bool,
    pub(crate) edit_failed: Option<String>,
    pub(crate) kept: Option<&'static str>,
}

impl ProofReport {
    /// What the stage's note adds: [`CANT_ATTACH`], the failed edit and
    /// the owner's body kept.
    pub(crate) fn note(&self) -> Option<String> {
        let notes: Vec<&str> = [self.cant_attach.then_some(CANT_ATTACH), self.edit_failed.as_deref(), self.kept]
            .into_iter()
            .flatten()
            .collect();
        (!notes.is_empty()).then(|| notes.join("; "))
    }
}

/// Open `req`'s PR or update the open one ([`open_or_find_pr_with`]),
/// attaching the files of `plan`'s proof when the GitHub CLI can
/// ([`Forge::supports_attach`], asked only when there are files): when it
/// can't, the request with nothing attached goes instead, its body naming
/// each file not attached ([`CANT_ATTACH`]). When some files of a body it
/// sent did not upload, the body is edited once more without them
/// ([`rewrite_after_partial_upload`]).
pub(super) fn deliver_pr(
    forge: &impl Forge,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    plan: Option<&PlanProof>,
    net: &impl Deadlines,
) -> Result<Delivered, String> {
    let (req, proof, cant_attach) = match plan {
        Some(p) if !p.proof.items.is_empty() => {
            let can = forge.supports_attach();
            if let Some(note) = net.note("checking the GitHub CLI") {
                return Err(note);
            }
            if can {
                (req, Some(p.proof.clone()), false)
            } else {
                (&p.unattached, Some(p.proof.unattached(CANT_ATTACH)), true)
            }
        }
        Some(p) => (req, Some(p.proof.clone()), false),
        None => (req, None, false),
    };
    let Opened {
        url,
        failed,
        mut note,
        kept,
        body_sent,
    } = open_or_find_pr_with(forge, cwd, req, proof.is_some(), net)?;
    let proof = proof.map(|p| {
        let attached = p.items.iter().filter(|i| !failed.contains(&i.file.path)).count();
        // Some uploads failed, and the body names them: it goes again
        // without their references, which would show broken images, so a
        // PR that goes ready has none.
        if body_sent && attached > 0 && !failed.is_empty() {
            let failed_items: Vec<&ProofItem> = p.items.iter().filter(|i| failed.contains(&i.file.path)).collect();
            if let Err(why) = rewrite_after_partial_upload(forge, cwd, &url, &failed_items, net) {
                note.get_or_insert(format!("couldn't take the failed uploads out of the PR's description ({why})"));
            }
        }
        ProofReport {
            attached,
            not_attached: p.not_attached(&failed),
            cant_attach,
            edit_failed: note,
            kept,
        }
    });
    Ok(Delivered { url, proof })
}

/// After a partial upload to the PR at `url`: read its body as it is now
/// and, when it still references any of `failed`, edit it once with those
/// references taken out ([`without_failed_uploads`]), attaching nothing.
fn rewrite_after_partial_upload(
    forge: &impl Forge,
    cwd: &Path,
    url: &str,
    failed: &[&ProofItem],
    net: &impl Deadlines,
) -> Result<(), String> {
    let target = url.trim_start_matches('#');
    net.clear();
    let body = forge
        .pr_body(cwd, target)
        .map_err(|e| net.note("reading the PR").unwrap_or_else(|| forge_error_text(&e)))?;
    let fixed = without_failed_uploads(&body, failed, UPLOAD_FAILED);
    if fixed == body {
        return Ok(());
    }
    net.clear();
    forge
        .edit_pr_proof(cwd, target, Some(&fixed), &[])
        .map(|_| ())
        .map_err(|e| net.note("the edit").unwrap_or_else(|| forge_error_text(&e)))
}

/// Push `cwd`'s branch `req.branch` to the default remote, then open its
/// draft PR (or find the one open, and with `proof` update it), all with
/// `runner`, whose deadlines `net` reports: a push or a `gh` call killed at
/// its deadline fails the stage with a note naming it.
pub(super) fn push_and_open<R>(
    runner: &R,
    net: &DeadlineRunner,
    cwd: &Path,
    req: &forge::CreatePrRequest,
    proof: Option<&PlanProof>,
) -> Result<Delivered, String>
where
    R: worktrees::CommandRunner + forge::CommandRunner + Clone,
{
    let git = GitWorktrees::new(runner.clone());
    let remote = git
        .default_remote(cwd)
        .ok_or_else(|| "the repository has no remote to push to".to_string())?;
    let _ = net.timed_out();
    git.push(cwd, Some((remote.as_str(), req.branch.as_str())))
        .map_err(|e| net.timed_out_note("the push").unwrap_or_else(|| e.to_string()))?;
    // Building the client probes `gh --version`; one that hangs there
    // leaves every later call "unavailable", so say what hung.
    let forge = GhCli::with_runner(runner.clone()).with_body_file(PR_BODY_FILE);
    if let Some(note) = net.timed_out_note("checking the GitHub CLI") {
        return Err(note);
    }
    // Only a create (or edit) that was itself killed is told as a deadline.
    deliver_pr(&forge, cwd, req, proof, net)
}

/// The commit at `cwd`'s HEAD (`git rev-parse HEAD`), read with `runner`.
pub(super) fn head_commit(runner: &impl worktrees::CommandRunner, cwd: &Path) -> Result<String, String> {
    let head = runner
        .run(Some(cwd), "git", &["rev-parse", "HEAD"])
        .map_err(|e| e.to_string())?;
    let commit = head.stdout.trim().to_string();
    if head.status != Some(0) || commit.is_empty() {
        return Err(format!("git rev-parse HEAD failed: {}", head.stderr.trim()));
    }
    Ok(commit)
}

/// The change `cwd`'s branch makes on `base`: an id of
/// `git diff <merge-base HEAD base> HEAD`, so a rebase onto a moved base
/// that leaves the change as it was keeps its id, and any commit that
/// changes what the branch does gives a new one. `git patch-id --stable`
/// reads its diff from stdin, which the runner can't give, so the id is
/// its equivalent made here: the diff with no context lines (`-U0`), binary
/// files in full, every `index` line left out and each hunk header cut to
/// `@@` (its line numbers move with the base), hashed with 64-bit FNV-1a,
/// which is the same on every build and platform (the id is saved with
/// the run). Read with `runner`.
pub(crate) fn change_id(
    runner: &impl worktrees::CommandRunner,
    cwd: &Path,
    base: &str,
) -> Result<String, String> {
    let git = |what: &str, args: &[&str]| -> Result<String, String> {
        let out = runner.run(Some(cwd), "git", args).map_err(|e| e.to_string())?;
        if out.status != Some(0) {
            return Err(format!("git {what} failed: {}", out.stderr.trim()));
        }
        Ok(out.stdout)
    };
    if !worktrees::is_safe_ref(base) {
        return Err(format!("refusing to compare with a base named {base:?}"));
    }
    let fork = git("merge-base", &["merge-base", "HEAD", base])?.trim().to_string();
    if fork.is_empty() {
        return Err(format!("git merge-base found nothing in common with {base}"));
    }
    let diff = git(
        "diff",
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--binary",
            "-U0",
            &fork,
            "HEAD",
            "--",
        ],
    )?;
    Ok(change_hash(&diff))
}

/// [`change_id`]'s hash of `diff`.
fn change_hash(diff: &str) -> String {
    let hash = diff
        .lines()
        .filter(|l| !l.starts_with("index "))
        .map(|l| if l.starts_with("@@") { "@@" } else { l })
        .flat_map(|l| l.bytes().chain(std::iter::once(b'\n')))
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{hash:016x}")
}

impl HarnessWorkspace {
    /// The draft PR `run_id` would open (see [`handoff_request`]); an item's
    /// is based on the branch below it and says where it sits in the stack
    /// ([`stack_pr`]). A run that verified carries its proof
    /// ([`PrProof::of`], checked in its worktree), and the same request with
    /// nothing attached, for a GitHub CLI that can't attach.
    fn factory_pr_request(&self, run_id: &str) -> Result<Option<PrPlan>, String> {
        let Some(live) = self.factory.runs.get(run_id) else {
            return Ok(None);
        };
        let member = self.factory_member(run_id);
        let proof = PrProof::of(&live.run, &live.blueprint, &live.cwd);
        let part = self.factory_item_part(run_id);
        let tasks_root = self.data_dir.join("tasks");
        let issue = worktrees::read_task_github(&tasks_root, &live.task_slug);
        let linear = worktrees::read_task_linear(&tasks_root, &live.task_slug).is_some();
        let closes = closes_for(part.as_ref().map(|(p, _)| p), linear, issue.as_ref());
        let build = |proof: Option<&PrProof>| -> Result<Option<forge::CreatePrRequest>, String> {
            let req = handoff_request_with(&live.run, member, proof)?;
            Ok(match (req, &part) {
                (Some(req), Some((part, base))) => Some(stack_pr(req, part, base.clone())),
                (Some(req), None) => Some(match closes {
                    Some(issue) => with_closes(req, issue),
                    None => req,
                }),
                (None, _) => None,
            })
        };
        pr_plan(proof, build)
    }

    /// Where item run `run_id` sits in its stack, for its PR, and the base
    /// its PR goes on; `None` for a run that is not an item.
    fn factory_item_part(&self, run_id: &str) -> Option<(ItemPart, Option<String>)> {
        let live = self.factory.runs.get(run_id)?;
        let m = self.factory_member(run_id)?;
        let (k, idea_id) = (live.run.item?, live.run.parent.as_deref()?);
        let idea = self.factory.runs.get(idea_id).map(|l| &l.run);
        let items = self.factory_chain_items(idea_id);
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let part = ItemPart {
            k,
            n: chain_size(idea, items.len()),
            idea: idea_name(&task, live.run.idea_request.as_deref()),
            below: items
                .iter()
                .find(|r| r.item == Some(k - 1))
                .and_then(run_pr_url),
            plan_path: idea.and_then(plan_path),
        };
        Some((part, item_pr_base(&m.branch, k)))
    }

    /// Whether task `task_id`'s chain is building ([`chain_building`]): the
    /// Push button leaves its branches to the factory meanwhile.
    pub(crate) fn factory_task_building(&self, task_id: &str) -> bool {
        let runs: Vec<&Run> = self.factory.runs.values().map(|l| &l.run).collect();
        chain_building(&runs, task_id)
    }

    /// The item runs of idea `idea` loaded here, in plan order (copies).
    pub(super) fn factory_chain_items(&self, idea: &str) -> Vec<Run> {
        let mut items: Vec<Run> = self
            .factory
            .runs
            .values()
            .filter(|l| l.run.parent.as_deref() == Some(idea))
            .map(|l| l.run.clone())
            .collect();
        items.sort_by_key(|r| r.item);
        items
    }

    /// Put back `items` (from [`Self::factory_chain_items`], changed by a
    /// chain rule) and save each one that changed and that this instance
    /// drives.
    pub(super) fn factory_put_chain_items(&mut self, items: Vec<Run>, cx: &mut App) {
        for item in items {
            let id = item.id.clone();
            let Some(live) = self.factory.runs.get_mut(&id).filter(|l| l.held()) else {
                continue;
            };
            if live.run == item {
                continue;
            }
            live.run = item;
            self.save_factory_run(&id, cx);
        }
    }

    /// A `deliver` stage (Request to PR's `handoff`): a run with nothing to
    /// open (an answer or an unclear request) just ends, its answer shown; a
    /// PR an `open_pr` stage opened is marked ready after a green watch, or
    /// else left a draft; with no PR yet, the task's branch is pushed and a
    /// draft PR opened from the implement stage's title and body.
    /// The worktree's commit is read first, off the UI thread: a PR is
    /// marked ready only for the commit CI passed on.
    pub(super) fn run_factory_deliver(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        // The branch's change is read only where the hold rule can verify
        // again: a workflow with a verify stage and a PR opened mid-run.
        let bp = &live.blueprint;
        let verifies = bp.verify_stage().is_some()
            && bp.stages.values().any(|s| s.does == Some(ForemanJob::OpenPr));
        let base = live.run.base.clone();
        // The open PR's files are read only where it could be marked ready.
        let pr = open_pr_url(&live.run, &live.blueprint);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        cx.spawn_in(window, async move |view, cx| {
            // Outer: the worktree's git link; inner: the reads themselves.
            let read = cx
                .background_spawn(async move {
                    let link = expect_link(repo_root.as_deref(), &cwd, git_config)?;
                    let runner = linked(&link, hardened);
                    deliver_reads(&link, &runner, &cwd, verifies, base.as_deref(), pr.as_deref())
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Stopped or marked done meanwhile: nothing is pushed.
                if ws
                    .factory
                    .runs
                    .get(&run_id)
                    .is_some_and(|l| deliver_goes_on(&l.run, attempts))
                {
                    let (head, change, workflows) = match read {
                        Ok(read) => read,
                        Err(note) => return ws.fail_factory_run(&run_id, &note, window, cx),
                    };
                    let head = head
                        .inspect_err(|e| log::warn!("factory deliver: {e}"))
                        .ok();
                    let change = change
                        .and_then(|c| c.inspect_err(|e| log::warn!("factory deliver: {e}")).ok());
                    ws.factory_deliver(&run_id, head.as_deref(), change.as_deref(), workflows, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// [`Self::run_factory_deliver`] once the worktree's commit `head` and,
    /// for a workflow with a verify stage, the branch's `change` are read,
    /// and for an open PR whether it changes CI `workflows` (`None`: not
    /// read).
    fn factory_deliver(
        &mut self,
        run_id: &str,
        head: Option<&str>,
        change: Option<&str>,
        workflows: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let plan = deliver_plan(&live.run, &live.blueprint, head, change, workflows);
        let no_pr = no_pr_note(&live.run, &task);
        let cwd = live.cwd.clone();
        match plan {
            DeliverPlan::Reverify => {
                let url = open_pr_url(&live.run, &live.blueprint).unwrap_or_default();
                let now = super::now_stamp();
                let Some(live) = self.factory.runs.get_mut(run_id) else {
                    return;
                };
                match reverify_or_hold(&mut live.run, &live.blueprint, &now) {
                    Ok(step) => {
                        self.set_note(format!("‘{task}’: the branch changed after verify; verifying again."));
                        self.save_factory_run(run_id, cx);
                        self.apply_factory_step(run_id, step, window, cx);
                    }
                    Err(reason) => self.factory_hold(run_id, &url, reason, window, cx),
                }
            }
            DeliverPlan::Hold { url, reason } => self.factory_hold(run_id, &url, reason, window, cx),
            DeliverPlan::NoPr => {
                if let Some(note) = no_pr {
                    self.set_note(note);
                }
                self.finish_factory_handoff(run_id, Ok(None), window, cx);
            }
            DeliverPlan::OpenDraft => match self.factory_pr_request(run_id) {
                Ok(Some(plan)) => self.push_and_open_pr(run_id, plan, window, cx),
                other => self.finish_factory_handoff(run_id, other.map(|_| None), window, cx),
            },
            DeliverPlan::LeaveDraft { url, note } => {
                self.set_note(format!("‘{task}’: {note}: {url}"));
                let mut outputs = pr_outputs(Some(url.as_str()), false);
                outputs.insert("note".to_string(), serde_json::json!(note));
                self.finish_factory_job(run_id, None, Ok(outputs), window, cx);
            }
            DeliverPlan::MarkReady(url) => {
                let attempts = live.run.attempts.len();
                // Only the commit CI passed on is marked ready (`deliver_plan`
                // gives this plan only with one).
                let green = last_green_commit(&live.run, &live.blueprint).flatten().unwrap_or_default();
                let repo_root = self.factory_repo_root(run_id);
                let job = ReadyJob {
                    repo_root: repo_root.clone(),
                    git_config: self.factory_git_config(run_id),
                    hardened: self.factory_hardened(run_id),
                    green: Some(green),
                };
                let run_id = run_id.to_string();
                cx.spawn_in(window, async move |view, cx| {
                    let ready_url = url.clone();
                    let result = cx
                        .background_spawn(async move { mark_pr_ready(job, &cwd, &ready_url) })
                        .await;
                    view.update_in(cx, |ws, window, cx| {
                        if result.is_ok()
                            && let Some(root) = &repo_root
                        {
                            ws.refresh_forge_repo(root);
                        }
                        if !ws.factory_on_attempts(&run_id, attempts) {
                            return;
                        }
                        let result = result.map(|()| {
                            ws.set_note(format!("‘{task}’: PR marked ready for review: {url}"));
                            ws.linear_queue(&run_id, ::linear::Event::PrReady(url.clone()));
                            pr_outputs(Some(url.as_str()), true)
                        });
                        ws.finish_factory_job(&run_id, None, result, window, cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// Hold `run_id` at its handoff for `reason`, its PR `url` left a
    /// draft: the handoff attempt records the PR first ([`::factory::Run::hold`]
    /// keeps it), the run completes held, and the owner is told as for a
    /// run that needs them, with the reason. Being completed, its idea's
    /// chain goes on past it, and its slot is free.
    fn factory_hold(
        &mut self,
        run_id: &str,
        url: &str,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = self.factory_task(run_id).map(|(name, _)| name).unwrap_or_default();
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        if hold_at_handoff(&mut live.run, url, reason, &now) != Step::Finish {
            self.save_factory_run(run_id, cx);
            return;
        }
        self.save_factory_run(run_id, cx);
        self.factory_alert_note(run_id, reason);
        self.factory_chain_finished(run_id, cx);
        // After the chain's own note ("every item … is built"): the hold is
        // the news.
        self.set_note(format!("‘{task}’: {reason}; the PR stays a draft: {url}"));
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// A held run's **Mark ready**: off the UI thread, take its PR out of
    /// draft with gh; then its handoff records it ready, noting it was you
    /// ([`mark_held_ready`]), and the hold is cleared. A failure leaves the
    /// run held, with the note why.
    pub(crate) fn factory_mark_held_ready(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) || !self.factory_actionable(run_id, cx) {
            return;
        }
        let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
        let Some(live) = self
            .factory
            .runs
            .get(run_id)
            .filter(|l| l.held() && l.run.state == RunState::Completed && l.run.held.is_some())
        else {
            return;
        };
        let Some(url) = factory_board::pr_url(Some(&live.blueprint), &live.run) else {
            self.set_error_note(format!("‘{task}’: the run recorded no PR to mark ready"));
            cx.notify();
            return;
        };
        let cwd = live.cwd.clone();
        let repo_root = self.factory_repo_root(run_id);
        // The owner's own call on a held PR: no head to wait for.
        let job = ReadyJob {
            repo_root: repo_root.clone(),
            git_config: self.factory_git_config(run_id),
            hardened: self.factory_hardened(run_id),
            green: None,
        };
        let run_id = run_id.to_string();
        // Until gh returns, Mark ready, Dismiss and Retry wait (and show so).
        self.factory.marking_ready.insert(run_id.clone());
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let ready_url = url.clone();
            let result = cx
                .background_spawn(async move { mark_pr_ready(job, &cwd, &ready_url) })
                .await;
            view.update_in(cx, |ws, _, cx| {
                ws.factory.marking_ready.remove(&run_id);
                match result {
                    Ok(()) => {
                        if let Some(root) = &repo_root {
                            ws.refresh_forge_repo(root);
                        }
                        let marked = ws
                            .factory
                            .runs
                            .get_mut(&run_id)
                            .filter(|l| l.held())
                            .is_some_and(|l| mark_held_ready(&mut l.run, &l.blueprint));
                        if marked {
                            ws.save_factory_run(&run_id, cx);
                            ws.linear_queue(&run_id, ::linear::Event::PrReady(url.clone()));
                            ws.set_note(format!("‘{task}’: PR {MARKED_READY_NOTE}: {url}"));
                        } else {
                            ws.set_note(format!(
                                "‘{task}’: the PR was marked ready, but the run had moved on and was left as it is: {url}"
                            ));
                        }
                    }
                    Err(note) => ws.set_error_note(format!("‘{task}’: could not mark the PR ready: {note}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A held run's **Dismiss**: the hold is cleared and its PR stays the
    /// draft (or closed PR) it is. A run already loaded here is cleared in
    /// place when this instance holds it; any other (including an archived
    /// task's run or an item of a built idea) is cleared on disk under its
    /// lease ([`dismiss_held_on_disk`]), touching no worktree, tab, chain
    /// or queue.
    pub(crate) fn factory_dismiss_held(&mut self, run_id: &str, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) {
            return;
        }
        // Loaded here: never lease a second time (this instance holds it,
        // or knows another instance does).
        if let Some(live) = self.factory.runs.get_mut(run_id) {
            if !live.held() {
                let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
                self.set_error_note(format!(
                    "‘{task}’: another openOrchestra instance is running this run."
                ));
                cx.notify();
                return;
            }
            if live.run.state != RunState::Completed || live.run.held.is_none() {
                return;
            }
            live.run.release_hold();
            self.save_factory_run(run_id, cx);
            cx.notify();
            return;
        }
        let Some(e) = self.factory_board.iter().find(|e| e.run.id == run_id) else {
            return;
        };
        let slug = e.task_slug.clone();
        let task = e.task_name.clone();
        let runs_dir = ::factory::runs_dir(&self.data_dir.join("tasks"), &slug);
        match dismiss_held_on_disk(&runs_dir, run_id) {
            Ok(DiskMarkDone::Marked | DiskMarkDone::Unchanged) => {}
            Ok(DiskMarkDone::Elsewhere) => {
                self.set_error_note(format!(
                    "‘{task}’: another openOrchestra instance is running this run."
                ));
                cx.notify();
                return;
            }
            Err(e) => log::warn!("could not dismiss held factory run {run_id}: {e}"),
        }
        self.factory_load.drop_archived(&mut self.factory_archived, &slug);
        self.reload_factory_board(cx);
        cx.notify();
    }

    /// Whether a **Mark ready** of held run `run_id` has not returned yet:
    /// its held actions wait for it.
    pub(crate) fn factory_marking_ready(&self, run_id: &str) -> bool {
        self.factory.marking_ready.contains(run_id)
    }

    /// Why held run `run`'s **Retry** waits ([`held_retry_blocked`]), over
    /// its task's runs: those loaded here as they are now, the rest as the
    /// board read them.
    pub(crate) fn factory_held_retry_blocked(&self, run: &Run) -> Option<&'static str> {
        let mut runs: Vec<&Run> = self
            .factory
            .runs
            .values()
            .map(|l| &l.run)
            .filter(|r| r.task_id == run.task_id)
            .collect();
        runs.extend(
            self.factory_board
                .iter()
                .filter(|e| e.task_id == run.task_id && !self.factory.runs.contains_key(&e.run.id))
                .map(|e| &e.run),
        );
        held_retry_blocked(&runs, run)
    }

    /// A held run's **Retry**: the hold is cleared and its verify stage
    /// runs again ([`::factory::Run::retry_held`]), through the queue like
    /// any launch. Refused, with the note why, for an item while another
    /// run of its idea builds.
    pub(crate) fn factory_retry_held(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.factory_marking_ready(run_id) || !self.factory_actionable(run_id, cx) {
            return;
        }
        // A run a later run replaced is not verified again (no Retry is
        // offered for it either).
        let offered = self
            .factory_board
            .iter()
            .find(|e| e.run.id == run_id)
            .is_some_and(factory_board::held_retry_offered);
        if !offered {
            return;
        }
        let blocked = self
            .factory
            .runs
            .get(run_id)
            .and_then(|l| self.factory_held_retry_blocked(&l.run));
        if let Some(why) = blocked {
            let task = self.factory_task(run_id).map(|(n, _)| n).unwrap_or_default();
            self.set_error_note(format!("‘{task}’: {why}"));
            cx.notify();
            return;
        }
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id).filter(|l| l.held()) else {
            return;
        };
        let step = live.run.retry_held(&live.blueprint, &now);
        if step == Step::Park {
            return;
        }
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// An `open_pr` stage: push the task's branch and open a draft PR, or
    /// take the one already open for it.
    pub(super) fn run_factory_open_pr(&mut self, run_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.factory_pr_request(run_id) {
            Ok(Some(plan)) => self.push_and_open_pr(run_id, plan, window, cx),
            Ok(None) => self.finish_factory_handoff(
                run_id,
                Err("no stage gave a PR title and body to open the PR with".to_string()),
                window,
                cx,
            ),
            Err(reason) => self.finish_factory_handoff(run_id, Err(reason), window, cx),
        }
    }

    /// Push the task's branch and open `plan`'s draft PR (or take the one
    /// already open, updating a verified run's proof on it), off the UI
    /// thread; the stage ends with the PR's url and what proof reached it.
    fn push_and_open_pr(
        &mut self,
        run_id: &str,
        plan: PrPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        let task_id = live.run.task_id.clone();
        // The push reads the worktree's HEAD: until it returns, the worktree
        // stays this run's, and a chain's next item (or a Restack) waits
        // ([`queued_waits_on_jobs`]), even should the run end meanwhile.
        self.factory.worktree_jobs.begin(&task_id);
        let repo_root = self.factory_repo_root(run_id);
        let git_config = self.factory_git_config(run_id);
        let hardened = self.factory_hardened(run_id);
        let run_id = run_id.to_string();
        let link_root = repo_root.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let link = expect_link(link_root.as_deref(), &cwd, git_config)?;
                    link.guard(|| {
                        let runner = linked(&link, hardened);
                        push_and_open(&runner, runner.inner(), &cwd, &plan.req, plan.proof.as_ref())
                    })
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                // Returned, whatever became of the run.
                ws.factory.worktree_jobs.end(&task_id);
                cx.notify();
                if let (true, Some(root)) = (result.is_ok(), &repo_root) {
                    ws.refresh_forge_repo(root);
                }
                // Stopped and retried meanwhile: the new attempt has its own
                // push, and this result must not end a later stage.
                if !ws.factory_on_attempts(&run_id, attempts) {
                    return;
                }
                ws.finish_factory_handoff(&run_id, result.map(Some), window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Record a PR stage's outcome: the PR's url (with what proof reached
    /// it, for a run that verified), no outputs for a run with no PR, or
    /// the error text.
    fn finish_factory_handoff(
        &mut self,
        run_id: &str,
        outcome: Result<Option<Delivered>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stopped = self
            .factory
            .runs
            .get(run_id)
            .is_some_and(|l| l.run.is_stopped());
        if let Ok(Some(done)) = &outcome {
            self.linear_queue(run_id, ::linear::Event::PrOpened(done.url.clone()));
        }
        if let (Ok(Some(done)), Some((task, _))) = (&outcome, self.factory_task(run_id)) {
            let note = handoff_note(&task, &done.url, stopped);
            self.set_note(match done.proof.as_ref().and_then(ProofReport::note) {
                Some(more) => format!("{note}; {more}"),
                None => note,
            });
        }
        let result = outcome.map(|done| done.map(|d| delivered_outputs(&d)).unwrap_or_default());
        self.finish_factory_job(run_id, None, result, window, cx);
    }

    /// End `run_id`'s running foreman stage: Done with `outcome` (the route
    /// it picks) and these outputs, or failed for the error text.
    pub(super) fn finish_factory_job(
        &mut self,
        run_id: &str,
        outcome: Option<&str>,
        result: Result<BTreeMap<String, serde_json::Value>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = super::now_stamp();
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        let step = match result {
            Ok(outputs) => live.run.foreman_done(&live.blueprint, outcome, outputs, &now),
            Err(reason) => foreman_fail(&mut live.run, &live.cwd, &reason, &now),
        };
        self.save_factory_run(run_id, cx);
        self.apply_factory_step(run_id, step, window, cx);
    }

    /// Run a `write_report` foreman stage: save the previous stage's report to
    /// a `.md` or `.txt` file under `~/.openorchestra/reports/<repo>/` without
    /// pushing or opening a pull request.
    pub(super) fn run_factory_write_report(
        &mut self,
        run_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get(run_id) else {
            return;
        };
        let cwd = live.cwd.clone();
        let attempts = live.run.attempts.len();
        let stage_prompt = live
            .run
            .current()
            .and_then(|a| live.blueprint.stage(&a.stage))
            .map(|s| s.prompt.clone())
            .unwrap_or_default();
        let prev_outputs = live
            .run
            .attempts
            .iter()
            .rev()
            .find_map(|a| match &a.result {
                Some(::factory::StageResult::Done { outputs, .. }) if !outputs.is_empty() => {
                    Some(outputs.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        let task_name = self
            .factory_task(run_id)
            .map(|(name, _)| name)
            .unwrap_or_default();
        let repo_name = self
            .factory_repo_root(run_id)
            .and_then(|r| r.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "general".to_string());
        let data_dir = self.data_dir.clone();
        let run_id_owned = run_id.to_string();
        let date_prefix = chrono::Local::now().format("%Y-%m-%d").to_string();
        cx.spawn_in(window, async move |view, cx| {
            let run_id_for_bg = run_id_owned.clone();
            let saved = cx
                .background_spawn(async move {
                    write_factory_report(
                        &data_dir,
                        &cwd,
                        &repo_name,
                        &task_name,
                        &run_id_for_bg,
                        &stage_prompt,
                        &prev_outputs,
                        &date_prefix,
                    )
                })
                .await;
            view.update_in(cx, |ws, window, cx| {
                if !ws.factory_on_attempts(&run_id_owned, attempts) {
                    return;
                }
                let result = saved.map(|saved| {
                    if let Some((task, _)) = ws.factory_task(&run_id_owned) {
                        ws.set_note(format!("‘{task}’: report saved to {}", saved.path.display()));
                    }
                    let mut outputs = BTreeMap::new();
                    outputs.insert(
                        "report_path".to_string(),
                        serde_json::json!(saved.path.display().to_string()),
                    );
                    outputs.insert("file_name".to_string(), serde_json::json!(saved.file_name));
                    outputs.insert(
                        "report".to_string(),
                        serde_json::json!(capped(&saved.content, MAX_REPORT_OUTPUT_CHARS)),
                    );
                    outputs
                });
                ws.finish_factory_job(&run_id_owned, None, result, window, cx);
            })
            .ok();
        })
        .detach();
    }
}

const MAX_REPORT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_REPORT_OUTPUT_CHARS: usize = 128 * 1024;

pub(super) struct SavedReport {
    pub(super) path: PathBuf,
    pub(super) file_name: String,
    pub(super) content: String,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_factory_report(
    data_dir: &Path,
    cwd: &Path,
    repo_name: &str,
    task_name: &str,
    run_id: &str,
    stage_prompt: &str,
    outputs: &BTreeMap<String, serde_json::Value>,
    date_prefix: &str,
) -> Result<SavedReport, String> {
    let str_output = |key: &str| -> Option<String> {
        outputs.get(key).and_then(|v| match v {
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        })
    };

    let explicit_filename = str_output("filename");
    let explicit_report_path = str_output("report_path");
    let plain_text = is_plain_text_report(
        str_output("format").as_deref(),
        explicit_filename.as_deref().or(explicit_report_path.as_deref()),
        stage_prompt,
    );
    let ext = if plain_text { "txt" } else { "md" };

    let mut content = ["report", "markdown", "content", "body", "answer", "summary"]
        .into_iter()
        .find_map(&str_output);

    if content.is_none()
        && let Some(rel) = explicit_report_path.as_deref()
    {
        content = Some(read_worktree_report(cwd, rel)?);
    }

    let content = match content {
        Some(text) => text,
        None => format_outputs_as_report(outputs, plain_text)
            .ok_or_else(|| "No report content was produced by the previous stage.".to_string())?,
    };

    let title = str_output("title").or_else(|| {
        let trimmed = task_name.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    });

    let mut final_body = if !plain_text
        && !content.trim_start().starts_with("# ")
        && let Some(title) = title
    {
        format!("# {title}\n\n{content}")
    } else {
        content
    };
    if !final_body.ends_with('\n') {
        final_body.push('\n');
    }

    let repo_dir = sanitize_segment(repo_name, "general", 48);
    let requested_stem = explicit_filename
        .as_deref()
        .or_else(|| {
            explicit_report_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
        })
        .map(strip_report_ext)
        .map(|s| sanitize_segment(s, "", 64))
        .filter(|s| !s.is_empty());

    let base_stem = requested_stem.unwrap_or_else(|| {
        let tail = sanitize_segment(task_name, "", 48);
        let tail = if tail.is_empty() {
            sanitize_segment(run_id, "report", 48)
        } else {
            tail
        };
        format!("{date_prefix}-{tail}")
    });

    let folder = data_dir.join("reports").join(repo_dir);
    let (file_name, path) = unique_report_path(&folder, &base_stem, run_id, ext);
    crate::state_files::write_private(&path, final_body.as_bytes())
        .map_err(|e| format!("Could not write report file {}: {e}", path.display()))?;
    Ok(SavedReport {
        path,
        file_name,
        content: final_body,
    })
}

fn is_plain_text_report(format: Option<&str>, filename: Option<&str>, prompt: &str) -> bool {
    if let Some(fmt) = format {
        let lower = fmt.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "txt" | "text" | "plain" | "plain-text" | "plaintext") {
            return true;
        }
        if matches!(lower.as_str(), "md" | "markdown") {
            return false;
        }
    }
    if let Some(name) = filename {
        let lower = name.trim().to_ascii_lowercase();
        if lower.ends_with(".txt") {
            return true;
        }
        if lower.ends_with(".md") || lower.ends_with(".markdown") {
            return false;
        }
    }
    let prompt_lower = prompt.to_ascii_lowercase();
    prompt_lower.contains(".txt") && !prompt_lower.contains(".md")
}

fn strip_report_ext(name: &str) -> &str {
    let trimmed = name.trim();
    for suffix in [".md", ".MD", ".markdown", ".txt", ".TXT"] {
        if let Some(stem) = trimmed.strip_suffix(suffix) {
            return stem;
        }
    }
    trimmed
}

fn sanitize_segment(raw: &str, fallback: &str, max_len: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches(['-', '_']);
    let reserved = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
        "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    if trimmed.is_empty() || reserved.contains(&trimmed) {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_report_path(folder: &Path, base_stem: &str, run_id: &str, ext: &str) -> (String, PathBuf) {
    let first_name = format!("{base_stem}.{ext}");
    let first_path = folder.join(&first_name);
    if !first_path.exists() {
        return (first_name, first_path);
    }
    let run_suffix = sanitize_segment(run_id, "run", 24);
    let with_run_name = format!("{base_stem}-{run_suffix}.{ext}");
    let with_run_path = folder.join(&with_run_name);
    if !with_run_path.exists() {
        return (with_run_name, with_run_path);
    }
    for n in 2..1000 {
        let name = format!("{base_stem}-{run_suffix}-{n}.{ext}");
        let path = folder.join(&name);
        if !path.exists() {
            return (name, path);
        }
    }
    (with_run_name, with_run_path)
}

fn read_worktree_report(cwd: &Path, rel: &str) -> Result<String, String> {
    let rel_path = Path::new(rel.trim());
    if rel.trim().is_empty() || rel_path.is_absolute() || rel_path.has_root() {
        return Err("Report path must be relative to the worktree.".to_string());
    }
    let root = std::fs::canonicalize(cwd)
        .map_err(|e| format!("Could not resolve worktree for report_path: {e}"))?;
    let target = std::fs::canonicalize(cwd.join(rel_path))
        .map_err(|e| format!("Could not find report_path ‘{rel}’: {e}"))?;
    if !target.starts_with(&root) {
        return Err(format!("report_path ‘{rel}’ points outside the worktree."));
    }
    let mut file = os_compat::fs::open_regular(&target)
        .map_err(|e| format!("Could not read report_path ‘{rel}’: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("Could not inspect report_path ‘{rel}’: {e}"))?
        .len();
    if len > MAX_REPORT_FILE_BYTES {
        return Err(format!("report_path ‘{rel}’ exceeds the 2 MiB report limit."));
    }
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut file, &mut buf)
        .map_err(|e| format!("Could not read report_path ‘{rel}’: {e}"))?;
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        return Err(format!("report_path ‘{rel}’ is empty."));
    }
    Ok(trimmed.to_string())
}

fn format_outputs_as_report(
    outputs: &BTreeMap<String, serde_json::Value>,
    plain_text: bool,
) -> Option<String> {
    let skip = ["title", "filename", "format", "report_path"];
    let mut sections = Vec::new();
    for (key, value) in outputs {
        if skip.contains(&key.as_str()) {
            continue;
        }
        let text = match value {
            serde_json::Value::String(s) => s.trim().to_string(),
            serde_json::Value::Null => String::new(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        if text.is_empty() {
            continue;
        }
        let label = key.replace('_', " ");
        let mut chars = label.chars();
        let heading = match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => key.clone(),
        };
        if plain_text {
            sections.push(format!("{heading}\n{text}"));
        } else {
            sections.push(format!("## {heading}\n\n{text}"));
        }
    }
    (!sections.is_empty()).then(|| sections.join("\n\n"))
}

#[cfg(test)]
mod write_report_tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), serde_json::json!(v)))
            .collect()
    }

    #[test]
    fn writes_markdown_report_with_title_and_deduplicates_same_day_runs() {
        let data = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let outputs = map(&[
            ("title", "Daily Audit"),
            ("report", "## Findings\n- All green."),
        ]);
        let first = write_factory_report(
            data.path(),
            cwd.path(),
            "omar-harness",
            "Daily Audit",
            "schedule-1-1",
            "",
            &outputs,
            "2026-12-09",
        )
        .unwrap();
        assert_eq!(first.file_name, "2026-12-09-daily-audit.md");
        assert!(first.path.starts_with(data.path().join("reports").join("omar-harness")));
        let body = std::fs::read_to_string(&first.path).unwrap();
        assert_eq!(body, "# Daily Audit\n\n## Findings\n- All green.\n");

        let second = write_factory_report(
            data.path(),
            cwd.path(),
            "omar-harness",
            "Daily Audit",
            "schedule-1-2",
            "",
            &outputs,
            "2026-12-09",
        )
        .unwrap();
        assert_eq!(second.file_name, "2026-12-09-daily-audit-schedule-1-2.md");
        assert!(second.path.is_file());
    }

    #[test]
    fn writes_plain_text_report_without_markdown_heading() {
        let data = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let outputs = map(&[
            ("filename", "daily-summary.txt"),
            ("format", "txt"),
            ("report", "Service healthy.\nNo alerts."),
        ]);
        let saved = write_factory_report(
            data.path(),
            cwd.path(),
            "my-repo",
            "Health",
            "r1",
            "",
            &outputs,
            "2026-12-09",
        )
        .unwrap();
        assert_eq!(saved.file_name, "daily-summary.txt");
        let body = std::fs::read_to_string(&saved.path).unwrap();
        assert_eq!(body, "Service healthy.\nNo alerts.\n");
    }

    #[test]
    fn reads_in_worktree_report_path_and_blocks_escapes() {
        let data = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let cwd = parent.path().join("worktree");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("draft.md"), "# Draft\n\nContents").unwrap();
        std::fs::write(parent.path().join("secret.md"), "secret").unwrap();

        let saved = write_factory_report(
            data.path(),
            &cwd,
            "repo",
            "Report",
            "r1",
            "",
            &map(&[("report_path", "draft.md")]),
            "2026-12-09",
        )
        .unwrap();
        assert_eq!(saved.file_name, "draft.md");
        assert_eq!(std::fs::read_to_string(&saved.path).unwrap(), "# Draft\n\nContents\n");

        let escape = write_factory_report(
            data.path(),
            &cwd,
            "repo",
            "Report",
            "r2",
            "",
            &map(&[("report_path", "../secret.md")]),
            "2026-12-09",
        );
        assert!(escape.is_err());
    }
}
