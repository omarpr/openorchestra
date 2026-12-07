//! A blueprint's stages as a left-to-right graph: which column and row each
//! stage sits in, and which edges are forward, back, or loops. Pure geometry
//! in grid units; the app turns it into pixels.

use std::collections::{BTreeMap, BTreeSet};

use crate::blueprint::{Blueprint, END};
use crate::run::Run;

/// Why a stage runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rerun {
    /// The stage pauses for approval, so feedback sends it round again.
    Feedback,
    /// The run attempted the stage more than once.
    Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Forward,
    /// Points back up the graph (closes a cycle).
    Back,
    SelfLoop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodePos {
    pub stage: String,
    pub column: usize,
    pub row: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub when: Option<String>,
    pub rerun: Option<Rerun>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub nodes: Vec<NodePos>,
    pub edges: Vec<Edge>,
    pub columns: usize,
    pub rows: usize,
    /// Fix stages drawn under the stage they go back to, as (stage, parent),
    /// by [`tuck_fix_stages`]; empty from [`layout`].
    pub tucked: Vec<(String, String)>,
    /// Stages with a route to `end`, which [`Layout::edges`] leaves out: such
    /// a stage can end the run, so it is never a fix stage.
    pub ends: BTreeSet<String>,
}

/// Depth-first from the start: the pre-order of stages and the kind of each
/// route, keyed by (stage, route index).
fn classify<'a>(
    bp: &'a Blueprint,
    name: &'a str,
    stack: &mut Vec<&'a str>,
    order: &mut Vec<&'a str>,
    kinds: &mut BTreeMap<(&'a str, usize), EdgeKind>,
) {
    let Some(stage) = bp.stages.get(name) else {
        return;
    };
    order.push(name);
    stack.push(name);
    for (i, route) in stage.to.iter().enumerate() {
        let target = route.stage.as_str();
        // A route to a stage the workflow lacks (an editor's mid-edit
        // workflow, which the problems list reports) is not drawn.
        if target == END || !bp.stages.contains_key(target) {
            continue;
        }
        let kind = if target == name {
            EdgeKind::SelfLoop
        } else if stack.contains(&target) {
            EdgeKind::Back
        } else {
            EdgeKind::Forward
        };
        kinds.insert((name, i), kind);
        if kind == EdgeKind::Forward && !order.contains(&target) {
            classify(bp, target, stack, order, kinds);
        }
    }
    stack.pop();
}

/// Lay out `bp` left to right. `reruns` add a labelled self-loop on each
/// named stage (unless the blueprint already routes it to itself).
pub fn layout(bp: &Blueprint, reruns: &[(String, Rerun)]) -> Layout {
    let mut order: Vec<&str> = Vec::new();
    let mut kinds: BTreeMap<(&str, usize), EdgeKind> = BTreeMap::new();
    classify(bp, &bp.start, &mut Vec::new(), &mut order, &mut kinds);

    // Stages the start never reaches, by name.
    let visited: BTreeSet<&str> = order.iter().copied().collect();
    let unreachable: Vec<&str> = bp
        .stages
        .keys()
        .map(String::as_str)
        .filter(|n| !visited.contains(n))
        .collect();

    // Edges: stages in pre-order, routes in route order. A route out of an
    // unreachable stage never goes forward: it is a loop or points back.
    let mut edges: Vec<Edge> = Vec::new();
    for name in order.iter().chain(unreachable.iter()) {
        let reachable = visited.contains(name);
        for (i, route) in bp.stages[*name].to.iter().enumerate() {
            if route.stage == END || !bp.stages.contains_key(&route.stage) {
                continue;
            }
            let kind = if reachable {
                kinds[&(*name, i)]
            } else if route.stage == *name {
                EdgeKind::SelfLoop
            } else {
                EdgeKind::Back
            };
            edges.push(Edge {
                from: name.to_string(),
                to: route.stage.clone(),
                kind,
                when: route.when.clone(),
                rerun: None,
            });
        }
    }

    // Columns: longest path over forward edges (a DAG once back edges are out).
    let mut column: BTreeMap<&str, usize> = order.iter().map(|n| (*n, 0)).collect();
    loop {
        let mut changed = false;
        for e in edges.iter().filter(|e| e.kind == EdgeKind::Forward) {
            let next = column[e.from.as_str()] + 1;
            let to = column
                .get_mut(e.to.as_str())
                .expect("forward target is reachable");
            if *to < next {
                *to = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Rows: first-visited order within a column; unreachable stages share one
    // last column, by name.
    let mut cells: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for name in &order {
        cells.entry(column[name]).or_default().push(name);
    }
    if !unreachable.is_empty() {
        let last = cells.keys().next_back().map_or(0, |c| c + 1);
        cells.insert(last, unreachable.clone());
    }
    let nodes: Vec<NodePos> = cells
        .iter()
        .flat_map(|(col, names)| {
            names.iter().enumerate().map(|(row, n)| NodePos {
                stage: n.to_string(),
                column: *col,
                row,
            })
        })
        .collect();
    let columns = cells.len();
    let rows = cells.values().map(Vec::len).max().unwrap_or(0);

    for (stage, rerun) in reruns {
        let routed_to_itself = edges
            .iter()
            .any(|e| e.from == *stage && e.kind == EdgeKind::SelfLoop && e.rerun.is_none());
        if !bp.stages.contains_key(stage) || routed_to_itself {
            continue;
        }
        edges.push(Edge {
            from: stage.clone(),
            to: stage.clone(),
            kind: EdgeKind::SelfLoop,
            when: None,
            rerun: Some(*rerun),
        });
    }

    let ends = bp
        .stages
        .iter()
        .filter(|(_, s)| s.to.iter().any(|r| r.stage == END))
        .map(|(name, _)| name.clone())
        .collect();

    Layout {
        nodes,
        edges,
        columns,
        rows,
        tucked: Vec::new(),
        ends,
    }
}

/// Draw each fix stage of `l` under the stage it goes back to: a stage the
/// start reaches (it has a route in that goes forward) whose every route out,
/// self-loops aside, goes back to one stage P moves into P's column, in the
/// rows right under P's column's first row (two under one P stack, in node
/// order). A stage already in those rows (a branch) moves down below them,
/// columns left empty close up, and [`Layout::tucked`] lists what moved. A
/// stage with no route out, one with a route to `end` ([`Layout::ends`]) or
/// one the start never reaches, stays.
pub fn tuck_fix_stages(l: &mut Layout) {
    let reached = |stage: &str| {
        l.edges
            .iter()
            .any(|e| e.to == stage && e.kind == EdgeKind::Forward)
    };
    let mut tucked: Vec<(String, String)> = Vec::new();
    for n in &l.nodes {
        let outs: Vec<&Edge> = l
            .edges
            .iter()
            .filter(|e| e.from == n.stage && e.kind != EdgeKind::SelfLoop)
            .collect();
        let Some(first) = outs.first() else {
            continue;
        };
        let parent = &first.to;
        let fix = outs
            .iter()
            .all(|e| e.kind == EdgeKind::Back && e.to == *parent);
        let parent_known = l.nodes.iter().any(|p| p.stage == *parent);
        let ends = l.ends.contains(&n.stage);
        if fix && !ends && parent_known && reached(&n.stage) {
            tucked.push((n.stage.clone(), parent.clone()));
        }
    }
    // A parent that is itself tucked keeps its fix stage where it was.
    let moved: BTreeSet<String> = tucked.iter().map(|(s, _)| s.clone()).collect();
    tucked.retain(|(_, p)| !moved.contains(p));
    if tucked.is_empty() {
        return;
    }
    let moved: BTreeSet<&str> = tucked.iter().map(|(s, _)| s.as_str()).collect();
    let at = |stage: &str| {
        l.nodes
            .iter()
            .find(|n| n.stage == stage)
            .map(|n| (n.column, n.row))
            .expect("tucked stages and parents have nodes")
    };

    // Each column's stages in their new order: its first stage, the fix
    // stages of its parents (by parent row, then node order), then the rest.
    let mut cells: BTreeMap<usize, Vec<(usize, &str)>> = BTreeMap::new();
    for n in l.nodes.iter().filter(|n| !moved.contains(n.stage.as_str())) {
        cells.entry(n.column).or_default().push((n.row, &n.stage));
    }
    let mut order: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (col, mut names) in cells {
        names.sort();
        let mut fixes: Vec<(usize, usize, &str)> = tucked
            .iter()
            .enumerate()
            .filter_map(|(i, (s, p))| {
                let (pc, pr) = at(p);
                (pc == col).then_some((pr, i, s.as_str()))
            })
            .collect();
        fixes.sort();
        let mut out: Vec<String> = Vec::new();
        let mut rest = names.into_iter().map(|(_, n)| n.to_string());
        out.extend(rest.next());
        out.extend(fixes.into_iter().map(|(_, _, s)| s.to_string()));
        out.extend(rest);
        order.insert(col, out);
    }
    let nodes: Vec<NodePos> = order
        .values()
        .enumerate()
        .flat_map(|(col, names)| {
            names.iter().enumerate().map(move |(row, n)| NodePos {
                stage: n.clone(),
                column: col,
                row,
            })
        })
        .collect();
    l.columns = order.len();
    l.rows = order.values().map(Vec::len).max().unwrap_or(0);
    l.nodes = nodes;
    l.tucked = tucked;
}

/// The reruns to draw for `bp`: `Feedback` on every stage whose approval is on
/// (the run's mark when `run` is given), and with a run, `Retry` on every other
/// stage it ran again straight after itself (an attempt whose previous attempt
/// was of the same stage: a Retry, feedback or a fresh answer). An attempt
/// reached by routing round a loop is not a rerun. One entry per stage, in the
/// blueprint's stage order, then any stage outside that order by name.
pub fn reruns_for(bp: &Blueprint, run: Option<&Run>) -> Vec<(String, Rerun)> {
    let mut names: Vec<&str> = bp.stage_order();
    let known: BTreeSet<&str> = names.iter().copied().collect();
    names.extend(
        bp.stages
            .keys()
            .map(String::as_str)
            .filter(|n| !known.contains(n)),
    );
    names
        .into_iter()
        .filter_map(|name| {
            let stage = &bp.stages[name];
            let approval = match run {
                Some(r) => r.needs_approval(stage),
                None => stage.approval,
            };
            if approval {
                return Some((name.to_string(), Rerun::Feedback));
            }
            let rerun = run.is_some_and(|r| {
                r.attempts
                    .windows(2)
                    .any(|w| w[0].stage == name && w[1].stage == name)
            });
            rerun.then(|| (name.to_string(), Rerun::Retry))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::StageAttempt;

    fn bp(stages: &[(&str, &[&str])], start: &str) -> Blueprint {
        let mut y = format!("blueprint:\n  start:\n    to: {start}\n  stages:\n");
        for (name, to) in stages {
            y.push_str(&format!("    {name}:\n      prompt: hi\n      to:\n"));
            for t in *to {
                y.push_str(&format!("        - stage: {t}\n"));
            }
        }
        Blueprint::parse(&y, &|_| Ok(String::new())).expect("test blueprint parses")
    }

    fn col_row(l: &Layout) -> Vec<(&str, usize, usize)> {
        l.nodes
            .iter()
            .map(|n| (n.stage.as_str(), n.column, n.row))
            .collect()
    }

    fn kinds(l: &Layout) -> Vec<(&str, &str, EdgeKind)> {
        l.edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.kind))
            .collect()
    }

    #[test]
    fn a_route_to_a_missing_stage_is_left_out() {
        // An editor's workflow mid-edit: the problems list reports the
        // route; the graph just goes without it.
        let mut b = bp(&[("a", &["b"]), ("b", &["end"]), ("c", &["a"])], "a");
        for from in ["a", "c"] {
            b.stages
                .get_mut(from)
                .unwrap()
                .to
                .push(crate::blueprint::Route {
                    stage: "ghost".into(),
                    when: None,
                });
        }
        let l = layout(&b, &[]);
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0), ("c", 2, 0)]);
        assert_eq!(
            kinds(&l),
            [("a", "b", EdgeKind::Forward), ("c", "a", EdgeKind::Back)]
        );
        // A start that is gone: every stage is unreachable, nothing panics.
        b.start = "ghost".into();
        let l = layout(&b, &[]);
        assert_eq!(l.nodes.len(), 3);
    }

    #[test]
    fn default_blueprint_lays_out_left_to_right() {
        let l = layout(&Blueprint::builtin(), &[]);
        assert_eq!(
            col_row(&l),
            vec![
                ("triage", 0, 0),
                ("spec", 1, 0),
                ("plan", 2, 0),
                ("implement", 3, 0),
                ("verify", 4, 0),
                ("handoff", 5, 0)
            ]
        );
        assert!(l.edges.iter().all(|e| e.kind == EdgeKind::Forward));
        assert_eq!(l.edges.len(), 8); // triage→{spec,implement,handoff}, spec→{implement,plan}, plan→implement, implement→verify, verify→handoff
        assert_eq!((l.columns, l.rows), (6, 1));
    }

    #[test]
    fn a_cycle_becomes_one_back_edge() {
        let l = layout(
            &bp(&[("a", &["b"]), ("b", &["c"]), ("c", &["a", "end"])], "a"),
            &[],
        );
        assert_eq!(col_row(&l), vec![("a", 0, 0), ("b", 1, 0), ("c", 2, 0)]);
        assert_eq!(
            kinds(&l),
            vec![
                ("a", "b", EdgeKind::Forward),
                ("b", "c", EdgeKind::Forward),
                ("c", "a", EdgeKind::Back)
            ]
        );
    }

    #[test]
    fn a_self_route_is_a_self_loop() {
        let l = layout(&bp(&[("a", &["a", "end"])], "a"), &[]);
        assert_eq!(kinds(&l), vec![("a", "a", EdgeKind::SelfLoop)]);
        assert_eq!(l.edges[0].rerun, None);
    }

    #[test]
    fn an_unreachable_stage_goes_last() {
        let l = layout(&bp(&[("a", &["end"]), ("b", &["end"])], "a"), &[]);
        assert_eq!(col_row(&l), vec![("a", 0, 0), ("b", 1, 0)]);
        assert_eq!(l.columns, 2);
    }

    #[test]
    fn one_stage() {
        let l = layout(&bp(&[("a", &["end"])], "a"), &[]);
        assert_eq!(col_row(&l), vec![("a", 0, 0)]);
        assert!(l.edges.is_empty());
        assert_eq!((l.columns, l.rows), (1, 1));
    }

    #[test]
    fn branches_stack_in_visit_order_and_longest_path_wins() {
        // a → b, c; b → d; c → d; d → end: d is column 2, b above c.
        let l = layout(
            &bp(
                &[
                    ("a", &["c", "b"]),
                    ("b", &["d"]),
                    ("c", &["d"]),
                    ("d", &["end"]),
                ],
                "a",
            ),
            &[],
        );
        assert_eq!(
            col_row(&l),
            vec![("a", 0, 0), ("c", 1, 0), ("b", 1, 1), ("d", 2, 0)]
        );
        assert_eq!((l.columns, l.rows), (3, 2));
    }

    #[test]
    fn reruns_add_labelled_self_loops() {
        let bp = Blueprint::builtin();
        assert_eq!(
            reruns_for(&bp, None),
            vec![
                ("spec".to_string(), Rerun::Feedback),
                ("plan".to_string(), Rerun::Feedback)
            ]
        );
        let l = layout(&bp, &reruns_for(&bp, None));
        assert!(l.edges.iter().any(|e| e.from == "spec"
            && e.to == "spec"
            && e.kind == EdgeKind::SelfLoop
            && e.rerun == Some(Rerun::Feedback)));
    }

    #[test]
    fn a_rerun_is_skipped_when_the_blueprint_loops_already() {
        let b = bp(&[("a", &["a", "end"])], "a");
        let l = layout(&b, &[("a".to_string(), Rerun::Retry)]);
        assert_eq!(l.edges.len(), 1);
    }

    fn attempt(stage: &str, n: u32) -> StageAttempt {
        StageAttempt {
            stage: stage.to_string(),
            attempt: n,
            started_at: String::new(),
            finished_at: None,
            inputs: BTreeMap::new(),
            result: None,
            corrections: 0,
            nudges: 0,
            tab_id: None,
            exchanges: Vec::new(),
            review_answers: Vec::new(),
            verified_change: None,
            switch: None,
        }
    }

    fn run_of(stages: &[&str], approvals: &[(&str, bool)]) -> Run {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start(
            "r",
            "t",
            "req",
            &bp,
            approvals.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            "now",
        );
        run.attempts = stages.iter().map(|s| attempt(s, 1)).collect();
        run
    }

    #[test]
    fn reruns_for_a_run_uses_its_marks_and_retries() {
        let bp = Blueprint::builtin();
        let run = run_of(&["triage", "triage", "spec"], &[]);
        assert_eq!(
            reruns_for(&bp, Some(&run)),
            vec![
                ("triage".to_string(), Rerun::Retry),
                ("spec".to_string(), Rerun::Feedback),
                ("plan".to_string(), Rerun::Feedback)
            ]
        );
        let off = run_of(&["triage"], &[("spec", false), ("implement", true)]);
        assert_eq!(
            reruns_for(&bp, Some(&off)),
            vec![
                ("implement".to_string(), Rerun::Feedback),
                ("plan".to_string(), Rerun::Feedback)
            ]
        );
    }

    use std::collections::BTreeMap;

    #[test]
    fn a_loop_round_draws_no_rerun() {
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut run = run_of(&[], &[("spec", false)]);
        run.attempts = [
            "triage",
            "implement",
            "self_review",
            "code_review_fixes",
            "self_review",
            "create_pr",
            "monitor_ci",
            "ci_fixes",
            "monitor_ci",
        ]
        .iter()
        .map(|s| attempt(s, 1))
        .collect();
        // The plan splits, so it always waits for approval and draws feedback.
        let plan = vec![("plan".to_string(), Rerun::Feedback)];
        assert_eq!(reruns_for(&bp, Some(&run)), plan);
        // A Retry straight after a stalled attempt is still drawn.
        run.attempts.push(attempt("monitor_ci", 3));
        assert_eq!(
            reruns_for(&bp, Some(&run)),
            vec![
                ("plan".to_string(), Rerun::Feedback),
                ("monitor_ci".to_string(), Rerun::Retry)
            ]
        );
    }

    #[test]
    fn a_spec_feedback_rerun_is_still_drawn() {
        let bp = Blueprint::builtin();
        let run = run_of(&["triage", "spec", "spec", "implement"], &[]);
        assert_eq!(
            reruns_for(&bp, Some(&run)),
            vec![
                ("spec".to_string(), Rerun::Feedback),
                ("plan".to_string(), Rerun::Feedback)
            ]
        );
        // With approval off, the same repeat is drawn as a rerun.
        let off = run_of(&["triage", "spec", "spec"], &[("spec", false)]);
        assert_eq!(
            reruns_for(&bp, Some(&off)),
            vec![
                ("spec".to_string(), Rerun::Retry),
                ("plan".to_string(), Rerun::Feedback)
            ]
        );
    }

    fn tucked(stages: &[(&str, &[&str])], start: &str) -> Layout {
        let b = bp(stages, start);
        let mut l = layout(&b, &reruns_for(&b, None));
        tuck_fix_stages(&mut l);
        l
    }

    #[test]
    fn ready_pr_fix_stages_tuck_under_their_parents() {
        let b = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut l = layout(&b, &reruns_for(&b, None));
        tuck_fix_stages(&mut l);
        assert_eq!(
            col_row(&l),
            vec![
                ("triage", 0, 0),
                ("spec", 1, 0),
                ("plan", 2, 0),
                ("implement", 3, 0),
                ("self_review", 4, 0),
                ("code_review_fixes", 4, 1),
                ("verify", 5, 0),
                ("sync_base", 6, 0),
                ("resolve_conflicts", 6, 1),
                ("create_pr", 7, 0),
                ("monitor_ci", 8, 0),
                ("ci_fixes", 8, 1),
                ("handoff", 9, 0),
            ]
        );
        assert_eq!((l.columns, l.rows), (10, 2));
        let p = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            l.tucked,
            vec![
                p("code_review_fixes", "self_review"),
                p("resolve_conflicts", "sync_base"),
                p("ci_fixes", "monitor_ci"),
            ]
        );
        // The routes are as they were.
        assert_eq!(l.edges, layout(&b, &reruns_for(&b, None)).edges);
    }

    #[test]
    fn an_unreachable_fixer_is_not_tucked() {
        // c goes back to a, but nothing reaches c.
        let l = tucked(&[("a", &["b"]), ("b", &["end"]), ("c", &["a"])], "a");
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0), ("c", 2, 0)]);
        assert!(l.tucked.is_empty());
    }

    #[test]
    fn a_stage_with_no_route_out_is_not_tucked() {
        let l = tucked(&[("a", &["b"]), ("b", &["end"])], "a");
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0)]);
        assert!(l.tucked.is_empty());
    }

    #[test]
    fn a_stage_that_can_end_the_run_is_not_tucked() {
        // b goes back to a, but can also end the run.
        let l = tucked(&[("a", &["b"]), ("b", &["a", "end"])], "a");
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0)]);
        assert!(l.tucked.is_empty());
    }

    #[test]
    fn a_stage_going_back_to_two_stages_is_not_tucked() {
        let l = tucked(
            &[("a", &["b"]), ("b", &["c"]), ("c", &["a", "b"])],
            "a",
        );
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0), ("c", 2, 0)]);
        assert!(l.tucked.is_empty());
    }

    #[test]
    fn two_fixers_under_one_parent_stack() {
        let l = tucked(
            &[
                ("a", &["b", "f1", "f2"]),
                ("b", &["end"]),
                ("f1", &["a", "f1"]),
                ("f2", &["a"]),
            ],
            "a",
        );
        assert_eq!(
            col_row(&l),
            [("a", 0, 0), ("f1", 0, 1), ("f2", 0, 2), ("b", 1, 0)]
        );
        assert_eq!((l.columns, l.rows), (2, 3));
        assert_eq!(l.tucked.len(), 2);
    }

    #[test]
    fn a_column_left_empty_closes_up() {
        // f sits alone in the last column until it moves under b.
        let l = tucked(&[("a", &["b"]), ("b", &["f", "end"]), ("f", &["b"])], "a");
        assert_eq!(col_row(&l), [("a", 0, 0), ("b", 1, 0), ("f", 1, 1)]);
        assert_eq!((l.columns, l.rows), (2, 2));
    }

    #[test]
    fn a_fixer_goes_above_a_branch_in_its_parents_column() {
        // a → p, q; p → f, d; q → d; f → p. p and q share a column.
        let l = tucked(
            &[
                ("a", &["p", "q"]),
                ("p", &["f", "d"]),
                ("q", &["d"]),
                ("f", &["p"]),
                ("d", &["end"]),
            ],
            "a",
        );
        assert_eq!(
            col_row(&l),
            [("a", 0, 0), ("p", 1, 0), ("f", 1, 1), ("q", 1, 2), ("d", 2, 0)]
        );
        assert_eq!((l.columns, l.rows), (3, 3));
    }

    #[test]
    fn path_pairs_consecutive_attempts() {
        let run = run_of(&["triage", "spec", "spec", "implement"], &[]);
        let p = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            run.path(),
            vec![
                p("triage", "spec"),
                p("spec", "spec"),
                p("spec", "implement")
            ]
        );
        assert!(run_of(&["triage"], &[]).path().is_empty());
    }
}
