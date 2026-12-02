//! How a sidebar list (PROJECTS, TASKS) is ordered on screen: the saved
//! manual (drag) order, or by name. A name sort is applied only where the
//! list is shown; the saved manual order is never rewritten by it.

use std::cmp::Ordering;

/// A sidebar list's order, chosen in its reorder panel. Stored in prefs
/// (`projects_sort`, `tasks_sort`); absent or unknown → `Manual`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SidebarSort {
    /// The saved drag order.
    #[default]
    Manual,
    /// By name, A to Z.
    NameAsc,
    /// By name, Z to A.
    NameDesc,
}

impl SidebarSort {
    /// The choices in the order the reorder panel offers them.
    pub(crate) const ALL: [SidebarSort; 3] =
        [SidebarSort::Manual, SidebarSort::NameAsc, SidebarSort::NameDesc];

    /// The choice's label in the reorder panel.
    pub(crate) fn label(self) -> &'static str {
        match self {
            SidebarSort::Manual => "Manual",
            SidebarSort::NameAsc => "Name A→Z",
            SidebarSort::NameDesc => "Name Z→A",
        }
    }

    /// Reads `prefs.json`'s value leniently: a choice this build doesn't
    /// know (a newer build's) is `Manual`, rather than failing the whole
    /// prefs file.
    pub(crate) fn deserialize_lenient<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Self, D::Error> {
        use serde::Deserialize as _;
        Ok(serde_json::Value::deserialize(d)
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }
}

/// `items` in the order `sort` shows them: as given for `Manual`, else by
/// `name` ([`natural_cmp`]), A→Z or Z→A. Items whose names compare equal
/// keep their given order either way.
pub(crate) fn sorted_by_name<T>(
    items: &[T],
    sort: SidebarSort,
    name: impl Fn(&T) -> &str,
) -> Vec<&T> {
    let mut out: Vec<&T> = items.iter().collect();
    match sort {
        SidebarSort::Manual => {}
        SidebarSort::NameAsc => out.sort_by(|a, b| natural_cmp(name(a), name(b))),
        SidebarSort::NameDesc => out.sort_by(|a, b| natural_cmp(name(b), name(a))),
    }
    out
}

/// Compare names as a person reads them: case-insensitive, and a run of
/// digits by its number ("task 2" before "task 10"). Names equal that way
/// fall back to a plain comparison, so the order is total.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut run = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        run.push(c);
                        it.next();
                    }
                    run
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(c), Some(d)) => {
                let ord = c.to_lowercase().cmp(d.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(items: &[&str], sort: SidebarSort) -> Vec<String> {
        sorted_by_name(items, sort, |s| s)
            .into_iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn name_sort_is_natural_and_case_insensitive_both_ways() {
        let items = ["task 10", "Beta", "task 2", "alpha", "Task 1", "gamma"];
        assert_eq!(
            shown(&items, SidebarSort::NameAsc),
            ["alpha", "Beta", "gamma", "Task 1", "task 2", "task 10"]
        );
        assert_eq!(
            shown(&items, SidebarSort::NameDesc),
            ["task 10", "task 2", "Task 1", "gamma", "Beta", "alpha"]
        );
    }

    #[test]
    fn numbers_compare_by_value_with_leading_zeros_and_long_runs() {
        assert_eq!(natural_cmp("v2", "v010"), Ordering::Less);
        assert_eq!(natural_cmp("a9", "a09b"), Ordering::Less);
        assert_eq!(
            natural_cmp("x99999999999999999999999", "x100000000000000000000000"),
            Ordering::Less
        );
        assert_eq!(natural_cmp("Alpha", "alpha2"), Ordering::Less);
        assert_eq!(natural_cmp("ab", "abc"), Ordering::Less);
    }

    #[test]
    fn manual_keeps_the_given_order() {
        let items = ["zeta", "alpha", "task 10", "task 2"];
        assert_eq!(shown(&items, SidebarSort::Manual), items);
    }

    #[test]
    fn labels_are_the_panel_choices() {
        assert_eq!(
            SidebarSort::ALL.map(SidebarSort::label),
            ["Manual", "Name A→Z", "Name Z→A"]
        );
    }
}
