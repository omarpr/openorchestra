//! Reviewing and approving the verification skill: what a run asks the owner
//! to approve, the held and early approval cards, and the workspace methods
//! that hold a run for it, approve it and discard it.

use super::*;

use ::factory::{Blueprint, Run, RunState};
use super::factory::{skill_deleted_dir, skill_store};

/// What Approve skill does when the skill changed since it was shown, by
/// what the skill is now ([`::factory::skill_to_review`]).
#[derive(Debug, PartialEq)]
pub(crate) enum StaleApproval {
    /// It is approved as it is now (changed back): verify can start.
    Retry,
    /// It needs approving as it is now: the run is held for that.
    Hold(::factory::SkillReview),
    /// It could not be read: the run stays as it is.
    Stay,
}

pub(crate) fn after_stale_approval(now: std::io::Result<Option<::factory::SkillReview>>) -> StaleApproval {
    match now {
        Ok(None) => StaleApproval::Retry,
        Ok(Some(review)) => StaleApproval::Hold(review),
        Err(_) => StaleApproval::Stay,
    }
}

/// Whether run `run` waits for its verification skill's approval
/// ([`Run::hold_for_skill`]): its verify stage is held, not yet started.
pub(crate) fn held_for_skill(run: &Run) -> bool {
    run.skill_review.is_some() && matches!(run.state, RunState::NeedsYou { .. })
}

/// Whether run `run`, following `bp`, is asked for its verification
/// skill's approval up front: its workflow verifies, it has not reached
/// its verify stage yet (a later verify re-run is the hold's), and it is
/// under way (not a split idea, whose items verify, nor an item still
/// waiting its turn, whose worktree is on another item's branch).
pub(crate) fn early_skill_due(bp: &Blueprint, run: &Run) -> bool {
    if bp.question_stage.is_some() {
        return false;
    }
    let Some(verify) = bp.verify_stage() else {
        return false;
    };
    let waiting_item = run.item.is_some() && matches!(run.state, RunState::Queued { .. } | RunState::Held { .. });
    // Once verify has been reached, a later verify re-run is the hold's.
    let verify_reached = run.attempts.iter().any(|a| a.stage == verify);
    !verify_reached
        && run.is_active()
        && !matches!(run.state, RunState::Split { .. })
        && !waiting_item
        && !held_for_skill(run)
}

/// The verification skill run `run` (on `bp`, in `worktree`) would be held
/// for when its verify stage starts ([`::factory::skill_to_review`] for repo
/// `key` in `store`), while it is asked up front ([`early_skill_due`]).
pub(crate) fn early_skill_review(
    bp: &Blueprint,
    run: &Run,
    worktree: &Path,
    store: &Path,
    key: &str,
) -> std::io::Result<Option<::factory::SkillReview>> {
    if !early_skill_due(bp, run) {
        return Ok(None);
    }
    ::factory::skill_to_review(worktree, store, key)
}

/// The skill run `run` (on `bp`) asks the owner to approve: the one its
/// verify stage is held for, else the one it is asked for up front
/// ([`early_skill_review`]).
pub(crate) fn run_skill_review(
    bp: &Blueprint,
    run: &Run,
    worktree: &Path,
    store: &Path,
    key: &str,
) -> std::io::Result<Option<::factory::SkillReview>> {
    if held_for_skill(run) {
        return Ok(run.skill_review.clone());
    }
    early_skill_review(bp, run, worktree, store, key)
}

/// The most of a skill's `SKILL.md` its approval card reads and shows (the
/// kept skill stops growing at 64 KB; a repo's own can be longer).
pub(crate) const SKILL_SHOWN_MAX: usize = 64 * 1024;

/// A verification skill a run asks the owner to approve, up front or held
/// at verify, with what its approval card shows ([`skill_ask`]). Worked out
/// off the UI thread as the board is read, and kept, by run id, until the
/// next read (`FactoryState::skill_asks`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SkillAsk {
    /// The repo key the skill is approved under.
    pub key: String,
    /// The run's worktree, where a repo's own skill is looked for.
    pub worktree: PathBuf,
    pub review: ::factory::SkillReview,
    /// The fingerprint approved for the skill's source when `diff` was
    /// worked out ([`::factory::approved_fingerprint`]): an approval made
    /// since, anywhere, works the diff out again ([`ask_reusable`]).
    pub base: Option<String>,
    /// What changed since the owner last approved this source's skill;
    /// `None` shows the whole skill (no approval to compare with, or
    /// nothing to show).
    pub diff: Option<::factory::SkillDiff>,
    /// The skill's `SKILL.md`, at most [`SKILL_SHOWN_MAX`] bytes of it.
    pub text: String,
    /// `text` is cut short.
    pub cut: bool,
    /// For a repo's own skill, the other files in its folder, which its
    /// approval covers too (relative paths, `/`-separated, sorted).
    pub files: Vec<String>,
    /// Why what is shown can't be approved: it could not be read, or it is
    /// not what `review` covers (it changed while it was read). Such an ask
    /// is never offered for approval nor kept for the next read.
    pub problem: Option<String>,
}

impl SkillAsk {
    /// Whether **Approve skill** may approve `review` from this ask: what
    /// it shows is what `review`'s fingerprint covers.
    pub(crate) fn approvable(&self) -> bool {
        self.problem.is_none()
    }
}

/// What an early **Approve skill** does, given the skill the card showed
/// (`shown`) and the run's ask now (`current`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EarlyApproval {
    /// Approve `shown`, exactly.
    Approve,
    /// The ask changed since it was drawn (another skill, or one that can't
    /// be approved): nothing is approved; the card shows it as it is now.
    Changed,
    /// Nothing is asked any more (approved elsewhere, or the run moved on).
    Gone,
}

pub(crate) fn early_approval(shown: &::factory::SkillReview, current: Option<&SkillAsk>) -> EarlyApproval {
    match current {
        None => EarlyApproval::Gone,
        Some(ask) if ask.review == *shown && ask.approvable() => EarlyApproval::Approve,
        Some(_) => EarlyApproval::Changed,
    }
}

/// What the approval card shows of `review`'s skill for repo `key` in
/// `store` (the run working in `worktree`), read in one pass
/// ([`::factory::shown_skill`]): what changed since the last approval, the
/// start of its `SKILL.md` and, for a repo's own skill, its folder's other
/// files; `base` is the fingerprint approved for its source as it is worked
/// out. A diff that cannot be worked out, or that shows nothing, gives way
/// to the whole skill. A skill that can't be read, or that is not what
/// `review` covers any more, gives an ask with a `problem` and nothing to
/// approve; so does a `review` that is not the skill verify would use
/// ([`::factory::verify_skill`]), whatever path it names.
pub(crate) fn skill_ask(
    store: &Path,
    key: &str,
    worktree: &Path,
    review: ::factory::SkillReview,
    base: Option<String>,
) -> SkillAsk {
    let mut ask = SkillAsk {
        key: key.to_string(),
        worktree: worktree.to_path_buf(),
        review,
        base,
        diff: None,
        text: String::new(),
        cut: false,
        files: Vec::new(),
        problem: None,
    };
    // Only the skill verify would be handed here, found afresh in the
    // worktree or the store: a review read from a run's record names a
    // path any process could have written there.
    match ::factory::verify_skill(worktree, store, key) {
        Some((source, path)) if source == ask.review.source && path == ask.review.path => {}
        Some(_) => {
            ask.problem = Some(format!(
                "the run names {}, which is not the verification skill its verify stage would use",
                ask.review.path.display()
            ));
            return ask;
        }
        None => {
            ask.problem = Some("no verification skill is there for its verify stage now".to_string());
            return ask;
        }
    }
    // Read in one pass, so what shows is what its fingerprint covers.
    let shown = match ::factory::shown_skill(store, key, &ask.review) {
        Ok(shown) => shown,
        Err(e) => {
            log::warn!("could not read the verification skill {} ({e})", ask.review.path.display());
            ask.problem = Some(format!("could not read it ({e})"));
            return ask;
        }
    };
    if shown.fingerprint != ask.review.fingerprint {
        ask.problem = Some("it changed while it was read; it is read again shortly".to_string());
        return ask;
    }
    ask.diff = shown
        .diff
        .filter(|d| !(d.added.is_empty() && d.removed.is_empty() && d.changed_files.is_empty()));
    (ask.text, ask.cut) = head_text(&shown.text, SKILL_SHOWN_MAX);
    ask.files = shown.files;
    ask
}

/// Whether `known`, an ask worked out by an earlier board read, still
/// holds for `review`'s skill for repo `key` in `worktree`, with `base` the
/// fingerprint approved for its source now: the same skill, no approval
/// since, and it read as that skill (an ask with a problem is read again).
pub(crate) fn ask_reusable(
    known: &SkillAsk,
    review: &::factory::SkillReview,
    key: &str,
    worktree: &Path,
    base: Option<&str>,
) -> bool {
    known.approvable()
        && known.review == *review
        && known.key == key
        && known.worktree == worktree
        && known.base.as_deref() == base
}

/// The first `max` bytes of `bytes` as text (a character cut in two left
/// out), and whether there was more.
pub(crate) fn head_text(bytes: &[u8], max: usize) -> (String, bool) {
    let cut = bytes.len() > max;
    let mut head = &bytes[..bytes.len().min(max)];
    if cut
        && let Err(e) = std::str::from_utf8(head)
        && e.error_len().is_none()
    {
        head = &head[..e.valid_up_to()];
    }
    (String::from_utf8_lossy(head).into_owned(), cut)
}

impl HarnessWorkspace {
    /// Hold run `run_id`'s verify stage, just started, before its agent
    /// starts: its verification skill (`review`) waits for the owner's
    /// approval ([`Self::factory_approve_skill`]).
    pub(super) fn factory_hold_for_skill(
        &mut self,
        run_id: &str,
        review: ::factory::SkillReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.factory.runs.get_mut(run_id) else {
            return;
        };
        log::info!(
            "factory run {run_id}: the {} verification skill at {} waits for approval",
            review.source,
            review.path.display()
        );
        live.run.hold_for_skill(review);
        live.idle_since = None;
        live.watch.parked();
        self.factory_parked_with(run_id, None, cx);
        cx.notify();
        self.factory_drain_queue(window, cx);
    }

    /// **Approve skill** on run `run_id`, held for its verification skill
    /// ([`Self::factory_hold_for_skill`]): the skill is approved for the
    /// repo as it was shown (`shown`, the review the card drew), and the
    /// verify stage starts again. A skill that
    /// changed since is not approved: the run is held for it as it is now.
    pub(crate) fn factory_approve_skill(
        &mut self,
        run_id: &str,
        shown: &::factory::SkillReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.factory_actionable(run_id, cx) {
            return;
        }
        let Some(review) = self.factory.runs.get(run_id).and_then(|l| l.run.skill_review.clone()) else {
            return;
        };
        // Exactly the skill drawn: the run may be held for another since.
        if review != *shown {
            self.set_error_note(format!(
                "{} changed since it was shown; read it again before approving",
                shown.path.display()
            ));
            return cx.notify();
        }
        let Some(root) = self.factory_repo_root(run_id) else {
            return self.set_error_note("the task's repository is not known".to_string());
        };
        let store = skill_store(&self.data_dir);
        let key = ::factory::repo_key(&root);
        // Only the skill verify would use there, never a path the run's
        // record names alone.
        let resolved = self
            .factory
            .runs
            .get(run_id)
            .and_then(|l| ::factory::verify_skill(&l.cwd, &store, &key));
        if resolved.is_none_or(|(source, path)| source != review.source || path != review.path) {
            self.set_error_note(format!(
                "{} is not the verification skill this run's verify stage would use",
                review.path.display()
            ));
            return cx.notify();
        }
        match ::factory::approve_skill(&store, &key, &review) {
            Ok(true) => {
                self.factory_skill_approved(&key, &review, cx);
                self.factory_retry(run_id, window, cx)
            }
            Ok(false) => {
                let changed = format!(
                    "{} changed since it was shown; read it again before approving",
                    review.path.display()
                );
                let Some(cwd) = self.factory.runs.get(run_id).map(|l| l.cwd.clone()) else {
                    return;
                };
                let now = ::factory::skill_to_review(&cwd, &store, &::factory::repo_key(&root));
                match after_stale_approval(now) {
                    StaleApproval::Retry => return self.factory_retry(run_id, window, cx),
                    StaleApproval::Hold(now) => {
                        self.set_error_note(changed);
                        if let Some(live) = self.factory.runs.get_mut(run_id) {
                            live.run.skill_review = Some(now);
                            self.save_factory_run(run_id, cx);
                        }
                    }
                    StaleApproval::Stay => self.set_error_note(changed),
                }
                cx.notify();
            }
            Err(e) => self.set_error_note(format!("could not approve {}: {e}", review.path.display())),
        }
    }

    /// **Approve skill** on the card that asks for run `run_id`'s
    /// verification skill up front (`FactoryState::skill_asks`), before its
    /// verify stage: the skill is approved for the repo exactly as the card
    /// drew it (`shown`, [`early_approval`]), and that is all: the run keeps going, and its verify starts without
    /// stopping while the skill stays as it is. Nothing of the run changes,
    /// so this needs no hold on it. A skill that changed since it was shown
    /// is not approved: the card asks for it as it is now.
    pub(crate) fn factory_approve_early_skill(
        &mut self,
        run_id: &str,
        shown: &::factory::SkillReview,
        cx: &mut Context<Self>,
    ) {
        // Exactly the skill drawn: a board read may have replaced the ask
        // between the frame and the click.
        let current = self.factory.skill_asks.get(run_id);
        match early_approval(shown, current) {
            EarlyApproval::Approve => {}
            EarlyApproval::Gone => return cx.notify(),
            EarlyApproval::Changed => {
                self.set_error_note(format!(
                    "{} changed since it was shown; read it again before approving",
                    shown.path.display()
                ));
                self.reload_factory_board(cx);
                return cx.notify();
            }
        }
        let Some(ask) = current.cloned() else {
            return;
        };
        let store = skill_store(&self.data_dir);
        match ::factory::approve_skill(&store, &ask.key, &ask.review) {
            Ok(true) => self.factory_skill_approved(&ask.key, &ask.review, cx),
            Ok(false) => {
                let changed = format!(
                    "{} changed since it was shown; read it again before approving",
                    ask.review.path.display()
                );
                match after_stale_approval(::factory::skill_to_review(&ask.worktree, &store, &ask.key)) {
                    // Approved as it is now: nothing left to ask.
                    StaleApproval::Retry => {
                        self.factory.skill_asks.remove(run_id);
                    }
                    StaleApproval::Hold(now) => {
                        self.set_error_note(changed);
                        let base = ::factory::approved_fingerprint(&store, &ask.key, &now.source).ok().flatten();
                        let now = skill_ask(&store, &ask.key, &ask.worktree, now, base);
                        self.factory.skill_asks.insert(run_id.to_string(), now);
                    }
                    StaleApproval::Stay => self.set_error_note(changed),
                }
                // The run panes show the card as it now is once the board
                // is read again.
                self.reload_factory_board(cx);
            }
            Err(e) => self.set_error_note(format!("could not approve {}: {e}", ask.review.path.display())),
        }
        cx.notify();
    }

    /// `review`'s skill was just approved for repo `key`: no run of the
    /// repo asks for it any more (one approval covers the repo), not even
    /// from a board read begun before it.
    fn factory_skill_approved(&mut self, key: &str, review: &::factory::SkillReview, cx: &mut App) {
        let approved = (key.to_string(), review.source.clone(), review.fingerprint.clone());
        self.factory
            .skill_asks
            .retain(|_, a| (a.key.as_str(), &a.review.source, &a.review.fingerprint) != (key, &approved.1, &approved.2));
        self.factory.skills_approved.insert(approved);
        self.reload_factory_board(cx);
    }

    /// The verify record's **Discard skill**: move the skill kept for repo
    /// `key` aside ([`::factory::discard_skill`]), so the next verify run
    /// drafts it again.
    pub(crate) fn factory_discard_skill(&mut self, key: &str, cx: &mut Context<Self>) {
        let deleted = skill_deleted_dir(&self.data_dir);
        match ::factory::discard_skill(&skill_store(&self.data_dir), key, &deleted) {
            Ok(()) => self.set_note(format!(
                "The kept verification skill was moved to {}; the next verify run drafts it again.",
                deleted.display()
            )),
            Err(e) => self.set_error_note(format!("Could not discard the verification skill: {e}")),
        }
        cx.notify();
    }
}
