//! Hub task ids for a project's plain worktree (one with no task).
//!
//! A plain worktree is its own one-member scope in the hub: its agents
//! list, ask and spawn as a task's do, under the task id
//! `worktree:<registry id>`. Real task ids are slugs (`[a-z0-9-]`), so they
//! never carry the `:` this namespace starts with; hosts still drop any task
//! whose id does, so the two can never be confused.

use std::path::{Path, PathBuf};

/// What every plain worktree's hub task id starts with.
pub const WORKTREE_SCOPE_PREFIX: &str = "worktree:";

/// The hub task id of the plain worktree registered as `registry_id`.
pub fn worktree_scope_id(registry_id: &str) -> String {
    format!("{WORKTREE_SCOPE_PREFIX}{registry_id}")
}

/// The registry id behind a plain worktree's hub task id; `None` for a
/// task's id.
pub fn scope_worktree_id(task_id: &str) -> Option<&str> {
    task_id
        .strip_prefix(WORKTREE_SCOPE_PREFIX)
        .filter(|id| !id.is_empty())
}

/// What to call hub task `task_id` to an agent or the user: `worktree`
/// for a plain worktree's scope, else `task`.
pub fn scope_noun(task_id: &str) -> &'static str {
    if scope_worktree_id(task_id).is_some() {
        "worktree"
    } else {
        "task"
    }
}

/// Longest readable part of a [`worktree_state_dir`] name, in bytes: with
/// `-` and 8 hex digits the name is at most 255 bytes, the usual file-name
/// limit, so every name that fit before keeps its folder.
const READABLE_MAX: usize = 255 - 9;

/// The folder a plain worktree's own files live in (its agents' audit
/// trail, its PR watch state, a helper's long request), apart from its
/// checkout: `<data_dir>/worktree-state/<repo>--<slug>-<hash>`. One path
/// segment, with no `:` or separator in it, on every platform. The readable
/// part can read alike for two ids (`my app` and `my_app`, or a `--` that a
/// `/` also becomes), so the first 8 hex digits of the whole id's SHA-256
/// keep each worktree's folder its own. The readable part is cut short
/// enough that the name fits the usual 255-byte file-name limit however
/// long the repo's folder name is.
pub fn worktree_state_dir(data_dir: &Path, registry_id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let mut name = String::new();
    for c in registry_id.chars() {
        match c {
            '/' | '\\' => name.push_str("--"),
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') => name.push(c),
            _ => name.push('_'),
        }
    }
    // Never a dot file, `.` or `..`. All ASCII by now, so any byte index
    // is a char boundary.
    let name = name.trim_start_matches('.');
    let name = &name[..name.len().min(READABLE_MAX)];
    let digest = Sha256::digest(registry_id.as_bytes());
    let hash: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    let name = if name.is_empty() {
        hash
    } else {
        format!("{name}-{hash}")
    };
    data_dir.join("worktree-state").join(name)
}

/// Where the audit trail of hub task `task_id` (slug `slug`) is written: a
/// task's `<data_dir>/tasks/<slug>/a2a/audit.jsonl`, a plain worktree's
/// `audit.jsonl` in its [`worktree_state_dir`].
pub fn audit_path(data_dir: &Path, task_id: &str, slug: &str) -> PathBuf {
    match scope_worktree_id(task_id) {
        Some(id) => worktree_state_dir(data_dir, id).join("audit.jsonl"),
        None => data_dir
            .join("tasks")
            .join(slug)
            .join("a2a")
            .join("audit.jsonl"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_scope_round_trips_and_a_task_id_is_not_one() {
        let id = worktree_scope_id("app/fix-login");
        assert_eq!(id, "worktree:app/fix-login");
        assert_eq!(scope_worktree_id(&id), Some("app/fix-login"));
        assert_eq!(scope_worktree_id("fix-login"), None);
        assert_eq!(scope_worktree_id("app--fix-login"), None);
        assert_eq!(scope_worktree_id("worktree:"), None);
    }

    #[test]
    fn a_worktree_state_dir_is_one_safe_segment() {
        let data = Path::new("/data");
        let dir = worktree_state_dir(data, "app/fix-login");
        assert_eq!(dir.parent(), Some(Path::new("/data/worktree-state")));
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        // Readable, then a short hash of the whole id.
        let (readable, hash) = name.rsplit_once('-').unwrap();
        assert_eq!(readable, "app--fix-login");
        assert_eq!(hash.len(), 8);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        // Stable.
        assert_eq!(worktree_state_dir(data, "app/fix-login"), dir);
        // Nothing a folder name holds escapes the one segment.
        for odd in ["a:b\\c/..", "..", ""] {
            let d = worktree_state_dir(data, odd);
            assert_eq!(
                d.parent(),
                Some(Path::new("/data/worktree-state")),
                "{odd:?}"
            );
            let name = d.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                !name.contains(':') && !name.contains('/') && !name.contains('\\'),
                "{name:?}"
            );
            assert!(!name.starts_with('.'), "{name:?}");
        }
    }

    /// A very long repo folder name still gives a name a file system takes;
    /// ids that differ only past the cut keep their own folders.
    #[test]
    fn a_long_id_gives_a_bounded_name() {
        let data = Path::new("/data");
        let readable = |id: &str| {
            let name = worktree_state_dir(data, id)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            name.rsplit_once('-').unwrap().0.to_string()
        };
        // At the limit: kept whole.
        let at = format!("{}/x", "r".repeat(READABLE_MAX - 3));
        assert_eq!(
            readable(&at),
            format!("{}--x", "r".repeat(READABLE_MAX - 3))
        );
        // Past it: cut to the limit.
        let long = format!("{}/fix", "r".repeat(300));
        assert_eq!(readable(&long), "r".repeat(READABLE_MAX));
        let name = worktree_state_dir(data, &long);
        assert_eq!(name.file_name().unwrap().len(), 255);
        let other = format!("{}/fiy", "r".repeat(300));
        assert_ne!(name, worktree_state_dir(data, &other));
    }

    /// Ids that read the same once sanitized (`my app` / `my_app`, or a
    /// `--` that a `/` also becomes) still get folders of their own.
    #[test]
    fn ids_that_sanitize_alike_get_different_folders() {
        let data = Path::new("/data");
        for (a, b) in [
            ("my app/x", "my_app/x"),
            ("a--b/c", "a/b--c"),
            ("a/b", "a\\b"),
        ] {
            assert_ne!(
                worktree_state_dir(data, a),
                worktree_state_dir(data, b),
                "{a} vs {b}"
            );
        }
    }

    #[test]
    fn audit_goes_to_the_task_folder_or_the_worktree_state() {
        let data = Path::new("/data");
        assert_eq!(
            audit_path(data, "fix-login", "fix-login"),
            PathBuf::from("/data/tasks/fix-login/a2a/audit.jsonl")
        );
        assert_eq!(
            audit_path(data, "worktree:app/fix-login", "worktree:app/fix-login"),
            worktree_state_dir(data, "app/fix-login").join("audit.jsonl")
        );
        assert!(!audit_path(data, "worktree:app/fix-login", "x").starts_with("/data/tasks"));
    }
}
