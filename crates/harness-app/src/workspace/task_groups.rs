//! How the Tasks panel groups its tasks: multi-project tasks first, with no
//! card, then a card per project holding the tasks that have only that
//! project. Pure, so the order is tested without a window.

use crate::data::TaskView;
use crate::workspace::sidebar_sort::{SidebarSort, natural_cmp, sorted_by_name};

/// Which group a task belongs to in the Tasks panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupKey {
    /// Tasks with two or more projects (and, defensively, none): listed
    /// above the cards, unframed.
    Multi,
    /// Tasks whose only project is this repo.
    Project(String),
}

impl GroupKey {
    /// The group a task goes in: its one project, else `Multi`.
    pub(crate) fn of(task: &TaskView) -> GroupKey {
        match task.members.as_slice() {
            [only] => GroupKey::Project(only.repo.clone()),
            _ => GroupKey::Multi,
        }
    }
}

/// One group of the Tasks panel and its tasks, in the order shown.
pub(crate) struct TaskGroup<'a> {
    pub(crate) key: GroupKey,
    pub(crate) tasks: Vec<&'a TaskView>,
}

/// `tasks` grouped for the Tasks panel. Within a group the tasks keep the
/// order `sort` gives the whole list ([`sorted_by_name`]: the saved manual
/// order or by name). The `Multi` group comes first when it has any task,
/// then the projects in `repo_order` (the Projects panel's order), then
/// projects missing from it (archived or removed) by name. Projects with no
/// task get no group.
pub(crate) fn group_tasks<'a>(
    tasks: &'a [TaskView],
    repo_order: &[&str],
    sort: SidebarSort,
) -> Vec<TaskGroup<'a>> {
    let mut multi: Vec<&TaskView> = Vec::new();
    let mut projects: Vec<TaskGroup<'a>> = Vec::new();
    for task in sorted_by_name(tasks, sort, |t| &t.name) {
        match GroupKey::of(task) {
            GroupKey::Multi => multi.push(task),
            key => match projects.iter_mut().find(|g| g.key == key) {
                Some(group) => group.tasks.push(task),
                None => projects.push(TaskGroup {
                    key,
                    tasks: vec![task],
                }),
            },
        }
    }
    let rank = |key: &GroupKey| match key {
        GroupKey::Project(name) => repo_order.iter().position(|r| r == name),
        GroupKey::Multi => None,
    };
    projects.sort_by(|a, b| match (rank(&a.key), rank(&b.key)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => natural_cmp(a.name(), b.name()),
    });
    let mut out = Vec::with_capacity(projects.len() + 1);
    if !multi.is_empty() {
        out.push(TaskGroup {
            key: GroupKey::Multi,
            tasks: multi,
        });
    }
    out.extend(projects);
    out
}

impl TaskGroup<'_> {
    /// The project's name, or "" for the multi-project group.
    pub(crate) fn name(&self) -> &str {
        match &self.key {
            GroupKey::Project(name) => name,
            GroupKey::Multi => "",
        }
    }
}

/// The project whose card to unfold when task `new_task` is selected after
/// `old_task`: its one project, only while `grouped`, and only when it is a
/// different task. Re-selecting the same task (restarting its agent,
/// opening its members) or moving between its members unfolds nothing, so
/// a card folded over the selected task stays folded. `None` for a
/// multi-project task (no card) or one not in `tasks`.
pub(crate) fn card_to_unfold(
    tasks: &[TaskView],
    old_task: Option<&str>,
    new_task: &str,
    grouped: bool,
) -> Option<String> {
    if !grouped || old_task == Some(new_task) {
        return None;
    }
    match GroupKey::of(tasks.iter().find(|t| t.id == new_task)?) {
        GroupKey::Project(repo) => Some(repo),
        GroupKey::Multi => None,
    }
}

/// A project card's two-letter mark: the first letters of the name's first
/// two words (split on `-`, `_`, `.` and spaces), or a one-word name's first
/// two letters, upper-cased. `omar-harness` → `OH`, `website` → `WE`.
pub(crate) fn project_monogram(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c == '-' || c == '_' || c == '.' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => String::new(),
        [one] => one.chars().take(2).collect(),
        [first, second, ..] => first.chars().take(1).chain(second.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::TaskMemberView;

    fn member(repo: &str) -> TaskMemberView {
        TaskMemberView {
            worktree_id: format!("wt-{repo}"),
            repo: repo.to_string(),
            repo_root: None,
            branch: "main".to_string(),
            path: std::path::PathBuf::from(format!("/tmp/{repo}")),
            ahead: 0,
            behind: 0,
            dirty: 0,
            is_home: true,
        }
    }

    fn task(name: &str, repos: &[&str]) -> TaskView {
        TaskView {
            id: format!("id-{name}"),
            name: name.to_string(),
            initials: "AB".to_string(),
            color: 0,
            members: repos.iter().map(|r| member(r)).collect(),
            dirty: 0,
        }
    }

    fn shown(groups: &[TaskGroup<'_>]) -> Vec<(GroupKey, Vec<String>)> {
        groups
            .iter()
            .map(|g| (g.key.clone(), g.tasks.iter().map(|t| t.name.clone()).collect()))
            .collect()
    }

    fn project(name: &str) -> GroupKey {
        GroupKey::Project(name.to_string())
    }

    #[test]
    fn tasks_in_one_project_make_one_group() {
        let tasks = [
            task("OO-1", &["omar-harness"]),
            task("OO-7", &["omar-harness"]),
            task("OO-8", &["omar-harness"]),
        ];
        let groups = group_tasks(&tasks, &["omar-harness"], SidebarSort::Manual);
        assert_eq!(
            shown(&groups),
            [(project("omar-harness"), vec!["OO-1".into(), "OO-7".into(), "OO-8".into()])]
        );
    }

    #[test]
    fn groups_follow_the_projects_order_then_unknown_projects_by_name() {
        let tasks = [
            task("a", &["zeta-gone"]),
            task("b", &["website"]),
            task("c", &["omar-harness"]),
            task("d", &["alpha-gone"]),
        ];
        let groups = group_tasks(&tasks, &["website", "omar-harness"], SidebarSort::Manual);
        let keys: Vec<GroupKey> = groups.iter().map(|g| g.key.clone()).collect();
        assert_eq!(
            keys,
            [project("website"), project("omar-harness"), project("alpha-gone"), project("zeta-gone")]
        );
        // Change the Projects order and the groups follow.
        let groups = group_tasks(&tasks, &["omar-harness", "website"], SidebarSort::Manual);
        assert_eq!(groups[0].key, project("omar-harness"));
    }

    #[test]
    fn multi_project_tasks_come_first_and_projects_without_tasks_get_no_group() {
        let tasks = [
            task("one", &["website"]),
            task("both", &["website", "omar-harness"]),
            task("none", &[]),
        ];
        let groups = group_tasks(&tasks, &["omar-harness", "website"], SidebarSort::Manual);
        assert_eq!(
            shown(&groups),
            [
                (GroupKey::Multi, vec!["both".into(), "none".into()]),
                (project("website"), vec!["one".into()]),
            ]
        );
    }

    #[test]
    fn a_group_keeps_the_manual_order_or_sorts_by_name() {
        let tasks = [
            task("task 10", &["web"]),
            task("multi b", &["web", "api"]),
            task("task 2", &["web"]),
            task("multi a", &["web", "api"]),
        ];
        let manual = group_tasks(&tasks, &["web"], SidebarSort::Manual);
        assert_eq!(
            shown(&manual),
            [
                (GroupKey::Multi, vec!["multi b".into(), "multi a".into()]),
                (project("web"), vec!["task 10".into(), "task 2".into()]),
            ]
        );
        let asc = group_tasks(&tasks, &["web"], SidebarSort::NameAsc);
        assert_eq!(
            shown(&asc),
            [
                (GroupKey::Multi, vec!["multi a".into(), "multi b".into()]),
                (project("web"), vec!["task 2".into(), "task 10".into()]),
            ]
        );
        let desc = group_tasks(&tasks, &["web"], SidebarSort::NameDesc);
        assert_eq!(desc[1].tasks[0].name, "task 10");
    }

    #[test]
    fn selecting_a_different_task_unfolds_its_card_only_while_grouped() {
        let tasks = [task("a", &["web"]), task("b", &["api"]), task("m", &["web", "api"])];
        // Another task, by any route (a click, cycling, a notification).
        assert_eq!(card_to_unfold(&tasks, Some("id-b"), "id-a", true).as_deref(), Some("web"));
        assert_eq!(card_to_unfold(&tasks, None, "id-a", true).as_deref(), Some("web"));
        // The same task again (restarting its agent): its card stays folded.
        assert_eq!(card_to_unfold(&tasks, Some("id-a"), "id-a", true), None);
        // Grouping off: the saved fold is left alone.
        assert_eq!(card_to_unfold(&tasks, Some("id-b"), "id-a", false), None);
        // A multi-project task has no card; an unknown task has nothing.
        assert_eq!(card_to_unfold(&tasks, Some("id-a"), "id-m", true), None);
        assert_eq!(card_to_unfold(&tasks, Some("id-a"), "id-gone", true), None);
    }

    #[test]
    fn monograms_are_word_initials_or_a_word_s_first_two_letters() {
        assert_eq!(project_monogram("omar-harness"), "OH");
        assert_eq!(project_monogram("website"), "WE");
        assert_eq!(project_monogram("a"), "A");
        assert_eq!(project_monogram("my_cool.app"), "MC");
        assert_eq!(project_monogram("my cool app"), "MC");
        assert_eq!(project_monogram("--x"), "X");
        assert_eq!(project_monogram(""), "");
    }
}
