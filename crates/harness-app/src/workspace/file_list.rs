//! The changed-files list as rows: files grouped under their directory,
//! openOrchestra's own `.harness/` files folded into one section, and which
//! groups are collapsed. Pure, so the list the panel draws and the order ↑/↓
//! walk are the same list.

use std::collections::BTreeMap;

/// The folder openOrchestra keeps its own files in (factory prompts and
/// results, proof screenshots, skills). Its files are collapsed into one
/// section at the bottom of their repo rather than mixed in with the change.
pub(crate) const HARNESS_DIR: &str = ".harness/";

/// One changed file as the list needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListFile<'a> {
    /// The project heading it sits under, in a multi-repo task.
    pub repo: Option<&'a str>,
    /// The panel's identity key for the file (`repo/path` in a task diff).
    pub key: &'a str,
    /// Path relative to its repo.
    pub path: &'a str,
    pub adds: usize,
    pub dels: usize,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ListEntry {
    /// A project heading in a multi-repo task.
    Repo(String),
    /// The `.harness/` section of a repo.
    Section(Group),
    /// A directory heading.
    Dir(Group),
    /// A file row, showing only its name.
    File {
        key: String,
        name: String,
        /// Steps of indentation: 0 at the repo root, one more under each
        /// heading.
        indent: u8,
    },
}

/// A heading that can be collapsed: a directory or the `.harness/` section.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Group {
    /// Stable id for the collapse state: `<repo>/<dir>`, or
    /// `<repo>/.harness/` for the section (`repo` empty outside a task).
    pub id: String,
    /// What the heading shows, ending in `/`. Directories inside the
    /// section are relative to `.harness/`.
    pub label: String,
    /// The full directory path in its repo, ending in `/`, for the tooltip.
    pub path: String,
    pub indent: u8,
    pub collapsed: bool,
    /// The files under it, in list order, so a collapsed heading can count
    /// them and tell whether the focused file is inside.
    pub keys: Vec<String>,
    pub adds: usize,
    pub dels: usize,
}

/// Case-insensitive, then exact, so `README.md` and `readme.md` still have a
/// fixed order.
fn path_order(a: &str, b: &str) -> std::cmp::Ordering {
    // Lowercased char by char, so sorting a large list allocates nothing.
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
        .then_with(|| a.cmp(b))
}

/// The list's rows in order: per repo, root files first, then directory
/// groups sorted by path, then the `.harness/` section. Inside a group, files
/// are sorted by name.
///
/// `collapsed` answers by group id: `Some` for a group the user toggled,
/// `None` for the default (the section collapsed, directories expanded).
/// Files under a collapsed heading are left out.
pub(crate) fn file_list_entries(
    files: &[ListFile<'_>],
    collapsed: &dyn Fn(&str) -> Option<bool>,
) -> Vec<ListEntry> {
    // Repos in the order they first appear, as the task lists its members.
    let mut repos: Vec<Option<&str>> = Vec::new();
    for f in files {
        if !repos.contains(&f.repo) {
            repos.push(f.repo);
        }
    }

    let mut out = Vec::new();
    for repo in repos {
        let in_repo: Vec<&ListFile> = files.iter().filter(|f| f.repo == repo).collect();
        let repo_id = repo.unwrap_or("");
        if let Some(name) = repo {
            out.push(ListEntry::Repo(name.to_string()));
        }
        let (harness, project): (Vec<&ListFile>, Vec<&ListFile>) = in_repo
            .into_iter()
            .partition(|f| f.path.starts_with(HARNESS_DIR));

        let project: Vec<(&str, &ListFile)> = project.into_iter().map(|f| (f.path, f)).collect();
        push_groups(&mut out, &project, repo_id, "", 0, collapsed);

        if harness.is_empty() {
            continue;
        }
        let id = format!("{repo_id}/{HARNESS_DIR}");
        let is_collapsed = collapsed(&id).unwrap_or(true);
        let rel: Vec<(&str, &ListFile)> = harness
            .into_iter()
            .map(|f| (&f.path[HARNESS_DIR.len()..], f))
            .collect();
        let mut ordered = Vec::new();
        push_groups(&mut ordered, &rel, repo_id, HARNESS_DIR, 1, &|_| Some(false));
        out.push(ListEntry::Section(Group {
            id,
            label: HARNESS_DIR.to_string(),
            path: HARNESS_DIR.to_string(),
            indent: 0,
            collapsed: is_collapsed,
            keys: ordered
                .iter()
                .filter_map(|e| match e {
                    ListEntry::File { key, .. } => Some(key.clone()),
                    _ => None,
                })
                .collect(),
            adds: rel.iter().map(|(_, f)| f.adds).sum(),
            dels: rel.iter().map(|(_, f)| f.dels).sum(),
        }));
        if !is_collapsed {
            push_groups(&mut out, &rel, repo_id, HARNESS_DIR, 1, collapsed);
        }
    }
    out
}

/// Root files, then one heading per directory with its files under it.
/// `files` pairs each file with its path relative to the level being drawn;
/// `prefix` is what that path is relative to, for the group ids.
fn push_groups(
    out: &mut Vec<ListEntry>,
    files: &[(&str, &ListFile<'_>)],
    repo_id: &str,
    prefix: &str,
    indent: u8,
    collapsed: &dyn Fn(&str) -> Option<bool>,
) {
    let name_of = |rel: &str| rel.rsplit_once('/').map_or(rel, |(_, n)| n).to_string();
    let mut root: Vec<&(&str, &ListFile)> = Vec::new();
    let mut dirs: BTreeMap<String, Vec<&(&str, &ListFile)>> = BTreeMap::new();
    for entry in files {
        match entry.0.rsplit_once('/') {
            Some((dir, _)) => dirs.entry(dir.to_string()).or_default().push(entry),
            None => root.push(entry),
        }
    }
    let by_name = |a: &&(&str, &ListFile), b: &&(&str, &ListFile)| {
        path_order(&name_of(a.0), &name_of(b.0)).then_with(|| path_order(a.0, b.0))
    };
    root.sort_by(by_name);
    for (rel, f) in root.iter().map(|e| (e.0, e.1)) {
        out.push(ListEntry::File {
            key: f.key.to_string(),
            name: name_of(rel),
            indent,
        });
    }
    let mut dirs: Vec<(String, Vec<&(&str, &ListFile)>)> = dirs.into_iter().collect();
    dirs.sort_by(|a, b| path_order(&a.0, &b.0));
    for (dir, mut group) in dirs {
        group.sort_by(by_name);
        let id = format!("{repo_id}/{prefix}{dir}");
        let is_collapsed = collapsed(&id).unwrap_or(false);
        out.push(ListEntry::Dir(Group {
            id,
            label: format!("{dir}/"),
            path: format!("{prefix}{dir}/"),
            indent,
            collapsed: is_collapsed,
            keys: group.iter().map(|e| e.1.key.to_string()).collect(),
            adds: group.iter().map(|e| e.1.adds).sum(),
            dels: group.iter().map(|e| e.1.dels).sum(),
        }));
        if is_collapsed {
            continue;
        }
        for (rel, f) in group.iter().map(|e| (e.0, e.1)) {
            out.push(ListEntry::File {
                key: f.key.to_string(),
                name: name_of(rel),
                indent: indent + 1,
            });
        }
    }
}

/// Every file key in list order, collapsed groups included.
pub(crate) fn file_order(files: &[ListFile<'_>]) -> Vec<String> {
    file_list_entries(files, &|_| Some(false))
        .into_iter()
        .filter_map(|e| match e {
            ListEntry::File { key, .. } => Some(key),
            _ => None,
        })
        .collect()
}

/// The file keys the list shows, in order.
pub(crate) fn visible_files(entries: &[ListEntry]) -> Vec<&str> {
    entries
        .iter()
        .filter_map(|e| match e {
            ListEntry::File { key, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect()
}

/// The file the body shows when none was picked: the first one the list
/// shows, or the first in list order when every file is under a collapsed
/// heading.
pub(crate) fn default_file(order: &[String], entries: &[ListEntry]) -> Option<String> {
    visible_files(entries)
        .first()
        .map(|k| k.to_string())
        .or_else(|| order.first().cloned())
}

/// ↑/↓: the next or previous *visible* file after `current` in list order.
/// From a file inside a collapsed group this is the nearest visible row
/// before or after the group. `None` at either end, or when nothing is
/// visible. With no current file, the first visible one.
pub(crate) fn step_file(
    order: &[String],
    visible: &[&str],
    current: Option<&str>,
    down: bool,
) -> Option<String> {
    let shown = |k: &&String| visible.contains(&k.as_str());
    let Some(pos) = current.and_then(|c| order.iter().position(|k| k == c)) else {
        return visible.first().map(|k| k.to_string());
    };
    if down {
        order[pos + 1..].iter().find(shown).cloned()
    } else {
        order[..pos].iter().rev().find(shown).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lf<'a>(repo: Option<&'a str>, key: &'a str, path: &'a str, adds: usize) -> ListFile<'a> {
        ListFile {
            repo,
            key,
            path,
            adds,
            dels: 0,
        }
    }

    /// The spec's sandbox task: one real change, a settings file and a pile
    /// of factory files, in the order git returned them.
    fn sandbox() -> Vec<ListFile<'static>> {
        vec![
            lf(None, "index.html", "index.html", 2),
            lf(None, ".harness/factory/run-1/triage-1/prompt.md", ".harness/factory/run-1/triage-1/prompt.md", 107),
            lf(None, ".claude/settings.local.json", ".claude/settings.local.json", 44),
            lf(None, ".harness/factory/run-1/spec-1/result.json", ".harness/factory/run-1/spec-1/result.json", 9),
            lf(None, ".harness/factory/run-1/spec-1/prompt.md", ".harness/factory/run-1/spec-1/prompt.md", 74),
            lf(None, ".harness/proof/after.png", ".harness/proof/after.png", 0),
            lf(None, ".harness/notes.md", ".harness/notes.md", 3),
        ]
    }

    fn keys(entries: &[ListEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                ListEntry::Repo(r) => format!("repo {r}"),
                ListEntry::Section(g) => {
                    format!("section {} {}", g.label, if g.collapsed { "▸" } else { "▾" })
                }
                ListEntry::Dir(g) => {
                    format!("dir {} {}", g.label, if g.collapsed { "▸" } else { "▾" })
                }
                ListEntry::File { name, indent, .. } => format!("{indent} {name}"),
            })
            .collect()
    }

    #[test]
    fn root_files_come_first_then_sorted_groups_then_the_collapsed_harness_section() {
        let entries = file_list_entries(&sandbox(), &|_| None);
        assert_eq!(
            keys(&entries),
            vec![
                "0 index.html",
                "dir .claude/ ▾",
                "1 settings.local.json",
                "section .harness/ ▸",
            ]
        );
        let ListEntry::Section(section) = &entries[3] else {
            panic!("expected the section last");
        };
        assert_eq!(section.keys.len(), 5, "the section still counts its files");
        assert_eq!(section.adds, 107 + 9 + 74 + 3);
        assert_eq!(section.id, "/.harness/");
    }

    #[test]
    fn an_expanded_section_groups_its_files_relative_to_harness() {
        let entries = file_list_entries(&sandbox(), &|id| (id == "/.harness/").then_some(false));
        assert_eq!(
            keys(&entries)[3..],
            [
                "section .harness/ ▾",
                "1 notes.md",
                "dir factory/run-1/spec-1/ ▾",
                "2 prompt.md",
                "2 result.json",
                "dir factory/run-1/triage-1/ ▾",
                "2 prompt.md",
                "dir proof/ ▾",
                "2 after.png",
            ]
        );
        let ListEntry::Dir(g) = &entries[5] else { panic!() };
        assert_eq!(g.id, "/.harness/factory/run-1/spec-1");
    }

    #[test]
    fn a_collapsed_directory_hides_its_files_but_keeps_its_totals() {
        let entries = file_list_entries(&sandbox(), &|id| (id == "/.claude").then_some(true));
        assert_eq!(
            keys(&entries),
            vec!["0 index.html", "dir .claude/ ▸", "section .harness/ ▸"]
        );
        let ListEntry::Dir(g) = &entries[1] else { panic!() };
        assert_eq!((g.keys.len(), g.adds), (1, 44));
    }

    #[test]
    fn groups_and_names_sort_case_insensitively() {
        let files = vec![
            lf(None, "src/b.rs", "src/b.rs", 1),
            lf(None, "Docs/x.md", "Docs/x.md", 1),
            lf(None, "src/A.rs", "src/A.rs", 1),
            lf(None, "z.txt", "z.txt", 1),
            lf(None, "B.txt", "B.txt", 1),
        ];
        assert_eq!(
            keys(&file_list_entries(&files, &|_| None)),
            vec![
                "0 B.txt",
                "0 z.txt",
                "dir Docs/ ▾",
                "1 x.md",
                "dir src/ ▾",
                "1 A.rs",
                "1 b.rs",
            ]
        );
    }

    #[test]
    fn a_multi_repo_task_nests_groups_and_a_section_in_each_repo() {
        let files = vec![
            lf(Some("web"), "web/src/app.ts", "src/app.ts", 1),
            lf(Some("api"), "api/main.rs", "main.rs", 1),
            lf(Some("web"), "web/.harness/a.md", ".harness/a.md", 1),
            lf(Some("api"), "api/.harness/b.md", ".harness/b.md", 1),
        ];
        let entries = file_list_entries(&files, &|_| None);
        assert_eq!(
            keys(&entries),
            vec![
                "repo web",
                "dir src/ ▾",
                "1 app.ts",
                "section .harness/ ▸",
                "repo api",
                "0 main.rs",
                "section .harness/ ▸",
            ]
        );
        let ListEntry::Section(g) = &entries[3] else { panic!() };
        assert_eq!(g.id, "web/.harness/");
        assert_eq!(
            file_order(&files),
            vec!["web/src/app.ts", "web/.harness/a.md", "api/main.rs", "api/.harness/b.md"]
        );
    }

    #[test]
    fn up_and_down_walk_visible_files_in_list_order() {
        let files = sandbox();
        let order = file_order(&files);
        let entries = file_list_entries(&files, &|_| None);
        let visible = visible_files(&entries);
        assert_eq!(visible, vec!["index.html", ".claude/settings.local.json"]);
        let step = |from: Option<&str>, down| step_file(&order, &visible, from, down);
        assert_eq!(step(Some("index.html"), true).as_deref(), Some(".claude/settings.local.json"));
        // The collapsed section's files are skipped: nothing below.
        assert_eq!(step(Some(".claude/settings.local.json"), true), None);
        assert_eq!(step(Some("index.html"), false), None);
        // From a file inside a collapsed group, the nearest visible row.
        assert_eq!(
            step(Some(".harness/proof/after.png"), false).as_deref(),
            Some(".claude/settings.local.json")
        );
        assert_eq!(step(None, true).as_deref(), Some("index.html"));
    }

    #[test]
    fn the_default_file_is_the_first_visible_one() {
        let files = sandbox();
        let order = file_order(&files);
        let entries = file_list_entries(&files, &|_| None);
        // Git returned index.html first here, but a factory file would also
        // lose to it: the section is collapsed.
        assert_eq!(default_file(&order, &entries).as_deref(), Some("index.html"));

        let only_harness = vec![lf(None, ".harness/a.md", ".harness/a.md", 1)];
        let order = file_order(&only_harness);
        let entries = file_list_entries(&only_harness, &|_| None);
        assert_eq!(default_file(&order, &entries).as_deref(), Some(".harness/a.md"));
    }
}
