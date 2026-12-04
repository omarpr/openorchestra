//! A project's plain worktree (no task) as a scope of its own.
//!
//! The PR watcher, the merge dialog and `oo` were built around tasks: they
//! key their state by a task id (or slug) and a member's worktree id. A
//! plain worktree takes part under its scope id, `worktree:<registry id>`
//! ([`::oo_hub::worktree_scope_id`]), as a one-member task would, while
//! everything that is a task's own (broker, factory, brief, unified diff)
//! still sees no task: `Resolved::task_id` stays `None`, and its pane key
//! stays its registry id. These helpers turn a scope back into what each
//! caller needs.

use super::{HarnessWorkspace, Selection};
pub(crate) use ::oo_hub::{scope_worktree_id, worktree_scope_id};

/// The scope a worktree row stands for: its task's id, or for a plain
/// worktree its own scope id.
pub(crate) fn row_scope(task_id: Option<&str>, worktree_id: &str) -> String {
    match task_id {
        Some(t) => t.to_string(),
        None => worktree_scope_id(worktree_id),
    }
}

/// Where a click on a scope member's chip lands: the plain worktree, or the
/// task focused on that member.
pub(crate) fn scope_selection(scope: &str, worktree_id: &str) -> Selection {
    match scope_worktree_id(scope) {
        Some(id) => Selection::Worktree(id.to_string()),
        None => Selection::Task {
            task_id: scope.to_string(),
            member_id: Some(worktree_id.to_string()),
        },
    }
}

/// The pane key of a scope's member: a plain worktree's is its registry id
/// (as it always was), a task member's `task:<id>:member:<worktree id>`.
pub(crate) fn scope_pane_key(scope: &str, worktree_id: &str) -> String {
    match scope_worktree_id(scope) {
        Some(id) => id.to_string(),
        None => a2a_broker::task_member_pane_key(scope, worktree_id),
    }
}

/// The id Archive / Delete (`request_end`) takes for a scope: a plain
/// worktree's registry id, or the task's id.
pub(crate) fn scope_end_id(scope: &str) -> String {
    scope_worktree_id(scope).unwrap_or(scope).to_string()
}

/// A real task's id can be listed in the hub: never one in the plain
/// worktrees' namespace (no task id has the `:` it starts with; one read
/// from a hand-edited file is left out rather than confused with a
/// worktree).
pub(crate) fn task_id_listable(task_id: &str) -> bool {
    !task_id.starts_with(::oo_hub::WORKTREE_SCOPE_PREFIX)
}

/// `(scope, worktree id)` an agent launched in pane `key` acts for in
/// `oo`, or `None` when it gets no identity (`excluded`: a factory stage or
/// a review chat; or a main checkout). A task pane's key says it; any other
/// key is a plain worktree's registry id when `plain(key)` says it names an
/// active plain worktree.
pub(crate) fn oo_scope_for(
    key: &str,
    excluded: bool,
    plain: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    if excluded {
        return None;
    }
    if let Some((t, w)) = a2a_broker::parse_task_member_pane_key(key) {
        return Some((t.to_string(), w.to_string()));
    }
    plain(key).then(|| (worktree_scope_id(key), key.to_string()))
}

impl HarnessWorkspace {
    /// The active plain worktree registered as `id`: one no task owns, not
    /// archived, and of a project in the sidebar (its row is there to show
    /// what `oo`, the PR watcher and Merge do for it).
    pub(crate) fn plain_worktree(&self, id: &str) -> Option<&worktrees::WorktreeEntry> {
        self.manager
            .registry
            .get(id)
            .filter(|e| self.is_listed_plain_worktree(e))
    }

    /// `e` is an active plain worktree of a project in the sidebar.
    pub(crate) fn is_listed_plain_worktree(&self, e: &worktrees::WorktreeEntry) -> bool {
        !e.archived && e.task_id.is_none() && self.repo_roots.contains(&e.repo_root)
    }

    /// The active plain worktree whose scope is `scope`; `None` for a
    /// task's id.
    pub(crate) fn plain_worktree_of_scope(&self, scope: &str) -> Option<&worktrees::WorktreeEntry> {
        self.plain_worktree(scope_worktree_id(scope)?)
    }

    /// The branch a plain worktree's row shows: the live one the status
    /// pass last read, else the registry's.
    pub(crate) fn plain_worktree_branch(&self, entry: &worktrees::WorktreeEntry) -> String {
        self.data
            .repos
            .iter()
            .flat_map(|r| &r.worktrees)
            .find(|w| w.id == entry.id)
            .map_or_else(|| entry.branch.clone(), |w| w.branch.clone())
    }

    /// The folder a scope's member works in: a task member's worktree, or
    /// the plain worktree's.
    pub(crate) fn scope_member_root(&self, scope: &str, worktree_id: &str) -> Option<std::path::PathBuf> {
        if scope_worktree_id(scope).is_some() {
            return self
                .plain_worktree_of_scope(scope)
                .filter(|e| e.id == worktree_id)
                .map(|e| e.path.clone());
        }
        self.task_store
            .get(scope)
            .and_then(|t| t.members.iter().find(|m| m.worktree_id == worktree_id))
            .map(|m| m.path.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_row_is_its_own_scope_and_a_task_row_its_task() {
        assert_eq!(row_scope(None, "app/x"), "worktree:app/x");
        assert_eq!(row_scope(Some("fix"), "app/x"), "fix");
        assert_eq!(
            scope_selection("worktree:app/x", "app/x"),
            Selection::Worktree("app/x".into())
        );
        assert_eq!(
            scope_selection("fix", "app/x"),
            Selection::Task {
                task_id: "fix".into(),
                member_id: Some("app/x".into()),
            }
        );
        assert_eq!(scope_pane_key("worktree:app/x", "app/x"), "app/x");
        assert_eq!(
            scope_pane_key("fix", "app/x"),
            a2a_broker::task_member_pane_key("fix", "app/x")
        );
        assert_eq!(scope_end_id("worktree:app/x"), "app/x");
        assert_eq!(scope_end_id("fix"), "fix");
    }

    /// No task id a task can be given (a name's slug, the legacy
    /// `<repo>--<slug>` fallback) is in the plain worktrees' namespace, and
    /// a task id that somehow is gets left out of the hub.
    #[test]
    fn plain_worktree_scopes_cannot_collide_with_task_ids() {
        for name in [
            "worktree:app/x",
            "Worktree: app",
            "worktree",
            "worktree:",
            "a:b",
            "fix login",
            "  ",
            "Ünïcödé",
        ] {
            let id = worktrees::Task::id_for(&worktrees::task_name_slug(name));
            assert!(task_id_listable(&id), "{name:?} → {id:?}");
            assert!(scope_worktree_id(&id).is_none(), "{name:?} → {id:?}");
            let legacy = worktrees::WorktreeEntry::id_for("app", &id).replace('/', "--");
            assert!(task_id_listable(&legacy), "{legacy:?}");
        }
        assert!(!task_id_listable("worktree:app/x"));
        assert_ne!(worktree_scope_id("app/x"), "app/x");
    }

    #[test]
    fn a_plain_worktree_agent_gets_its_own_scope() {
        let plain = |k: &str| k == "app/x";
        assert_eq!(
            oo_scope_for("app/x", false, plain),
            Some(("worktree:app/x".into(), "app/x".into()))
        );
        // A factory stage or a review chat there gets none.
        assert_eq!(oo_scope_for("app/x", true, plain), None);
        // A main checkout, or a key the registry doesn't hold as plain.
        assert_eq!(oo_scope_for("main:app", false, plain), None);
        assert_eq!(oo_scope_for("app/y", false, plain), None);
        // A task member's key is the task's, whatever `plain` says.
        let key = a2a_broker::task_member_pane_key("fix", "app/x");
        assert_eq!(
            oo_scope_for(&key, false, |_| true),
            Some(("fix".into(), "app/x".into()))
        );
    }
}
