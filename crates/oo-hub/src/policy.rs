//! Spawn policy: who may spawn, how many helpers, and when the user is asked.
//! Pure decisions; the hub supplies the facts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::tokens::Identity;

/// The user's answer on a spawn card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnAnswer {
    AllowOnce,
    /// Allow, and don't ask again for spawns into this task (the caller's
    /// own task only; on a cross-task card it acts as `AllowOnce`).
    AlwaysForTask,
    Deny,
}

/// What to do with a spawn request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnDecision {
    Refuse(String),
    /// The user chose "Always allow this kind for this task" earlier.
    Allow,
    AskUser,
}

/// Checked in this order: helper role, cap, then the always-allow choice.
/// `always_allowed` is the flag for the *target* task; it counts only when
/// the target is the caller's own task.
pub fn decide_spawn(
    caller: &Identity,
    target_task_id: &str,
    target_task_name: &str,
    live_helpers: usize,
    max_helpers: usize,
    always_allowed: bool,
) -> SpawnDecision {
    if caller.is_helper() {
        return SpawnDecision::Refuse("helpers can't spawn".into());
    }
    if let Some(reason) = cap_reached(target_task_name, live_helpers, max_helpers) {
        return SpawnDecision::Refuse(reason);
    }
    if always_allowed && caller.task_id == target_task_id {
        SpawnDecision::Allow
    } else {
        SpawnDecision::AskUser
    }
}

/// `Some(reason)` when the target task already runs `max` helpers.
pub fn cap_reached(task_name: &str, live_helpers: usize, max: usize) -> Option<String> {
    (live_helpers >= max).then(|| format!("{task_name} already has {max} helpers"))
}

/// Whether an answer turns on "always allow" for the target task: only an
/// `AlwaysForTask` answer to a spawn into the caller's own task.
pub fn sets_always(answer: SpawnAnswer, caller_task_id: &str, target_task_id: &str) -> bool {
    answer == SpawnAnswer::AlwaysForTask && caller_task_id == target_task_id
}

/// Tasks whose spawns the user said to always allow. Lives as long as the
/// task (cleared when it is archived or deleted).
#[derive(Debug, Default)]
pub struct Policy {
    grants: BTreeSet<SpawnGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SpawnGrant {
    pub task_id: String,
    pub created_at: String,
    pub kind: String,
}

impl SpawnGrant {
    /// The grant with its kind lowercased: the app matches agent kinds in
    /// any case, so a grant must too.
    fn normal(&self) -> SpawnGrant {
        SpawnGrant {
            kind: self.kind.to_ascii_lowercase(),
            ..self.clone()
        }
    }
}

impl Policy {
    pub fn allows(&self, grant: &SpawnGrant) -> bool {
        self.grants.contains(&grant.normal())
    }
    /// Kept with its kind lowercased (saved grants too, when loaded).
    pub fn remember(&mut self, grant: SpawnGrant) {
        self.grants.insert(grant.normal());
    }
    pub fn grants(&self) -> Vec<SpawnGrant> {
        self.grants.iter().cloned().collect()
    }
    pub fn has_grants(&self, task: &crate::TaskInfo) -> bool {
        self.grants
            .iter()
            .any(|g| g.task_id == task.task_id && g.created_at == task.created_at)
    }
    pub fn forget_task(&mut self, task_id: &str) {
        self.grants.retain(|g| g.task_id != task_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::Role;

    fn caller(role: Role) -> Identity {
        Identity {
            task_id: "a".into(),
            worktree_id: "w".into(),
            tab_id: "t".into(),
            role,
        }
    }

    #[test]
    fn order_is_helper_then_cap_then_policy() {
        let helper = caller(Role::Helper {
            of_tab: "x".into(),
            of_task: "a".into(),
        });
        assert_eq!(
            decide_spawn(&helper, "a", "A", 9, 3, true),
            SpawnDecision::Refuse("helpers can't spawn".into())
        );
        let agent = caller(Role::Agent);
        assert_eq!(
            decide_spawn(&agent, "a", "A", 3, 3, true),
            SpawnDecision::Refuse("A already has 3 helpers".into())
        );
        assert_eq!(
            decide_spawn(&agent, "a", "A", 2, 3, true),
            SpawnDecision::Allow
        );
        assert_eq!(
            decide_spawn(&agent, "a", "A", 2, 3, false),
            SpawnDecision::AskUser
        );
        // Another task's flag never skips the card.
        assert_eq!(
            decide_spawn(&agent, "b", "B", 0, 3, true),
            SpawnDecision::AskUser
        );
    }

    #[test]
    fn grants_match_the_kind_in_any_case() {
        let grant = |kind: &str| SpawnGrant {
            task_id: "a".into(),
            created_at: "1".into(),
            kind: kind.into(),
        };
        let mut policy = Policy::default();
        policy.remember(grant("Codex"));
        assert!(policy.allows(&grant("codex")));
        assert!(policy.allows(&grant("CODEX")));
        assert!(!policy.allows(&grant("claude")));
        assert_eq!(policy.grants(), vec![grant("codex")]);
    }

    #[test]
    fn always_is_set_for_own_task_only() {
        assert!(sets_always(SpawnAnswer::AlwaysForTask, "a", "a"));
        assert!(!sets_always(SpawnAnswer::AlwaysForTask, "a", "b"));
        assert!(!sets_always(SpawnAnswer::AllowOnce, "a", "a"));
    }
}
