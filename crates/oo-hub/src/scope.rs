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

/// The folder a plain worktree's own files live in (its agents' audit
/// trail, its PR watch state, a helper's long request), apart from its
/// checkout: `<data_dir>/worktree-state/<repo>--<slug>`. One path segment,
/// with no `:` or separator in it, on every platform.
pub fn worktree_state_dir(data_dir: &Path, registry_id: &str) -> PathBuf {
    let mut name = String::new();
    for c in registry_id.chars() {
        match c {
            '/' | '\\' => name.push_str("--"),
            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') => name.push(c),
            _ => name.push('_'),
        }
    }
    if name.trim_matches('.').is_empty() {
        name = "_".to_string();
    }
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
        assert_eq!(
            worktree_state_dir(data, "app/fix-login"),
            PathBuf::from("/data/worktree-state/app--fix-login")
        );
        // Nothing a folder name holds escapes the one segment.
        let odd = worktree_state_dir(data, "a:b\\c/..");
        assert_eq!(odd.parent(), Some(Path::new("/data/worktree-state")));
        let name = odd.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!name.contains(':') && !name.contains('/') && !name.contains('\\'));
        assert_eq!(
            worktree_state_dir(data, ".."),
            PathBuf::from("/data/worktree-state/_")
        );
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
            PathBuf::from("/data/worktree-state/app--fix-login/audit.jsonl")
        );
    }
}
