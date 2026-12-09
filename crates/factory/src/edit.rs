//! Editing operations on a `Blueprint`, the problems the editor shows, and
//! the naming rules for saved workflows. Pure: no files, no clock.

use crate::blueprint::{
    field_line, is_field_name, is_plain_stage_name, job_routes_ok, plain_model_value,
    problem_empty_key, problem_max_rounds, problem_not_on_foreman, problem_plain_key,
    problem_second_verifier, problem_takes_one_route, problem_watch_ci_routes, split_problem,
    sync_base_routes_problem, two_verifiers, Blueprint, BlueprintError, ForemanJob, Permissions,
    Route, Stage, END,
};

const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const CODEX_EFFORTS: [&str; 5] = ["minimal", "low", "medium", "high", "xhigh"];
const PI_EFFORTS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
/// `agy --effort` (1.5.25).
const AGY_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// `muse --reasoning-effort` (1.4.25).
const MUSE_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// Who runs a stage: an agent, or the app itself (a foreman job).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Worker {
    Agent,
    App,
}

/// One thing wrong with the workflow; `stage` is None for the workflow itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub stage: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Problems {
    /// Block saving.
    pub errors: Vec<Problem>,
    pub warnings: Vec<Problem>,
}

/// The worker a new agent stage gets: an existing agent stage's, else builder.
fn agent_worker(bp: &Blueprint, except: Option<&str>) -> String {
    bp.stages
        .values()
        .find(|s| !bp.is_foreman(s) && Some(s.name.as_str()) != except)
        .map(|s| s.worker.clone())
        .unwrap_or_else(|| "builder".to_string())
}

/// Whether a stage's routes are set by its job, not by hand: an app stage
/// whose job routes on its outcomes (Watch CI's green and red).
pub fn routes_fixed(bp: &Blueprint, stage: &Stage) -> bool {
    bp.is_foreman(stage)
        && !stage
            .does
            .unwrap_or(ForemanJob::Deliver)
            .outcomes()
            .is_empty()
}

/// Add an agent stage named `stage_N` (lowest free N), ending the workflow;
/// with `after`, that stage gets a route to it, unless its routes are
/// fixed ([`routes_fixed`]). Returns the new name.
pub fn add_stage(bp: &mut Blueprint, after: Option<&str>) -> String {
    let name = (1..)
        .map(|n| format!("stage_{n}"))
        .find(|n| !bp.stages.contains_key(n))
        .expect("unbounded range");
    let worker = agent_worker(bp, None);
    bp.stages.insert(
        name.clone(),
        Stage {
            name: name.clone(),
            worker,
            approval: false,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prompt: String::new(),
            to: vec![Route {
                stage: END.to_string(),
                when: None,
            }],
            about: None,
            agent: None,
            model: None,
            effort: None,
            max_rounds: None,
            does: None,
            split: None,
            verifies: false,
        },
    );
    let linked = after.filter(|a| bp.stage(a).is_some_and(|s| !routes_fixed(bp, s)));
    if let Some(from) = linked.and_then(|a| bp.stages.get_mut(a)) {
        from.to.push(Route {
            stage: name.clone(),
            when: None,
        });
    }
    name
}

/// Remove a stage and every route to it. When it was the start, the start
/// moves to the first remaining stage of the old order; that name is returned.
pub fn delete_stage(bp: &mut Blueprint, name: &str) -> Option<String> {
    let old_order: Vec<String> = bp.stage_order().iter().map(|s| s.to_string()).collect();
    bp.stages.remove(name);
    if bp.question_stage.as_deref() == Some(name) {
        bp.question_stage = None;
    }
    for s in bp.stages.values_mut() {
        s.to.retain(|r| r.stage != name);
        if s.split.as_deref() == Some(name) {
            s.split = None;
        }
    }
    if bp.start != name {
        return None;
    }
    let next = old_order
        .into_iter()
        .find(|s| bp.stages.contains_key(s))
        .or_else(|| bp.stages.keys().next().cloned())?;
    bp.start = next.clone();
    Some(next)
}

/// Rename a stage: its key, its name, every route to it and the start.
pub fn rename_stage(bp: &mut Blueprint, from: &str, to: &str) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    if !is_plain_stage_name(to) {
        return Err(BlueprintError::BadStageName(to.to_string()).to_string());
    }
    // Prompt files are named after stages, and macOS and Windows file names
    // ignore case, so no two stages may differ only by it.
    if let Some(taken) = bp
        .stages
        .keys()
        .find(|k| k.as_str() != from && k.eq_ignore_ascii_case(to))
    {
        return Err(format!("a stage called ‘{taken}’ already exists"));
    }
    if let Some(mut stage) = bp.stages.remove(from) {
        stage.name = to.to_string();
        bp.stages.insert(to.to_string(), stage);
    }
    for s in bp.stages.values_mut() {
        for r in &mut s.to {
            if r.stage == from {
                r.stage = to.to_string();
            }
        }
        if s.split.as_deref() == Some(from) {
            s.split = Some(to.to_string());
        }
    }
    if bp.start == from {
        bp.start = to.to_string();
    }
    if bp.question_stage.as_deref() == Some(from) {
        bp.question_stage = Some(to.to_string());
    }
    Ok(())
}

/// Switch a stage between an agent and the app, clearing what the other
/// worker rejects so the stage still parses.
pub fn set_worker(bp: &mut Blueprint, stage: &str, w: Worker) {
    let agent = agent_worker(bp, Some(stage));
    let foreman = bp.worker.clone();
    let Some(s) = bp.stages.get_mut(stage) else {
        return;
    };
    match w {
        Worker::App => {
            s.worker = foreman;
            s.agent = None;
            s.model = None;
            s.effort = None;
            s.max_rounds = None;
            s.split = None;
            s.verifies = false;
            // The job takes one plain route, as `set_job` leaves it.
            set_job(bp, stage, ForemanJob::Deliver);
        }
        Worker::Agent => {
            if foreman != s.worker {
                return;
            }
            s.worker = agent;
            s.does = None;
        }
    }
}

/// Choose a foreman stage's job and fit its routes to it.
pub fn set_job(bp: &mut Blueprint, stage: &str, job: ForemanJob) {
    let Some(s) = bp.stages.get_mut(stage) else {
        return;
    };
    let route_to = |s: &Stage, i: usize| {
        s.to.get(i)
            .map(|r| r.stage.clone())
            .unwrap_or_else(|| END.to_string())
    };
    s.to = match job {
        ForemanJob::WatchCi => vec![
            Route {
                stage: route_to(s, 0),
                when: Some("green".to_string()),
            },
            Route {
                stage: route_to(s, 1),
                when: Some("red".to_string()),
            },
        ],
        ForemanJob::Deliver
        | ForemanJob::OpenPr
        | ForemanJob::SyncBase
        | ForemanJob::WriteReport => {
            let keep =
                s.to.iter()
                    .find(|r| r.when.is_none())
                    .map(|r| r.stage.clone())
                    .unwrap_or_else(|| route_to(s, 0));
            vec![Route {
                stage: keep,
                when: None,
            }]
        }
    };
    s.does = Some(job);
}

/// Set the workflow's permission level.
pub fn set_permissions(bp: &mut Blueprint, permissions: Permissions) {
    bp.permissions = permissions;
}

/// Set (or clear) the stage a split stage's items start at.
pub fn set_split(bp: &mut Blueprint, stage: &str, target: Option<&str>) {
    if let Some(s) = bp.stages.get_mut(stage) {
        s.split = target.map(str::to_string);
    }
}

/// The effort levels an agent accepts; `None` and `other` take the union
/// of Claude Code's, Codex's and pi's (the agents those can be). OpenCode
/// and Kimi have no effort flag: none.
pub fn effort_levels(agent: Option<&str>) -> Vec<&'static str> {
    match agent {
        Some("claude-code") => CLAUDE_EFFORTS.to_vec(),
        Some("codex") => CODEX_EFFORTS.to_vec(),
        Some("pi") => PI_EFFORTS.to_vec(),
        Some("antigravity") => AGY_EFFORTS.to_vec(),
        Some("muse") => MUSE_EFFORTS.to_vec(),
        Some("opencode" | "kimi") => Vec::new(),
        _ => {
            let mut all: Vec<&'static str> = Vec::new();
            for e in CLAUDE_EFFORTS
                .iter()
                .chain(&CODEX_EFFORTS)
                .chain(&PI_EFFORTS)
            {
                if !all.contains(e) {
                    all.push(e);
                }
            }
            all
        }
    }
}

/// The error of a workflow the loader reads back as another one.
pub const NOT_LOADED_BACK: &str = "this workflow would not load back as edited";

/// Device names Windows reserves, whatever the extension.
const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Whether Windows refuses `name` as a file name: a reserved device name,
/// ignoring case, with or without an extension.
fn windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    WINDOWS_RESERVED
        .iter()
        .any(|r| r.eq_ignore_ascii_case(stem))
}

fn reserved_problem(stage: Option<&str>, name: &str) -> Problem {
    Problem {
        stage: stage.map(str::to_string),
        text: format!("‘{name}’ is a reserved file name on Windows"),
    }
}

/// `bp` as written and read back, where that only tidies it: each stage
/// named by its key, an app stage's job given (Deliver when none is), an
/// agent stage's Deliver dropped, About and field descriptions trimmed (an
/// empty About unset).
fn as_read_back(bp: &Blueprint) -> Blueprint {
    let mut out = bp.clone();
    for (key, s) in &mut out.stages {
        let foreman = s.worker == bp.worker;
        s.name = key.clone();
        s.does = if foreman {
            Some(s.does.unwrap_or(ForemanJob::Deliver))
        } else {
            s.does.filter(|j| *j != ForemanJob::Deliver)
        };
        s.about = s
            .about
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string);
        for f in s.inputs.iter_mut().chain(&mut s.outputs) {
            f.description = f.description.trim().to_string();
        }
    }
    out
}

/// `bp` written as its folder and read back by the loader: the error the
/// loader gives, or [`NOT_LOADED_BACK`] (naming the first stage that reads
/// back otherwise) when what it reads is not `bp` up to tidying.
pub fn load_back(bp: &Blueprint) -> Result<Blueprint, Problem> {
    let read = Blueprint::from_folder(&bp.to_folder()).map_err(|e| {
        let stage = match &e {
            BlueprintError::BadStageKey { stage, .. }
            | BlueprintError::UnknownTarget { stage, .. }
            | BlueprintError::NoRoute(stage)
            | BlueprintError::BadField { stage, .. }
            | BlueprintError::Prompt { stage, .. } => Some(stage.clone()),
            BlueprintError::BadStageName(n) => Some(n.clone()),
            _ => None,
        };
        Problem {
            stage,
            text: e.to_string(),
        }
    })?;
    let edited = as_read_back(bp);
    if read == edited {
        return Ok(read);
    }
    let stage = edited
        .stages
        .keys()
        .chain(read.stages.keys())
        .find(|k| edited.stages.get(*k) != read.stages.get(*k))
        .cloned();
    Err(Problem {
        stage,
        text: NOT_LOADED_BACK.to_string(),
    })
}

/// Everything wrong with the workflow, saved in the folder `folder` (none
/// for the legacy file). Errors use the loader's own messages.
pub fn problems(bp: &Blueprint, other_names: &[&str], folder: Option<&str>) -> Problems {
    let mut out = Problems::default();
    if let Some(folder) = folder.filter(|f| windows_reserved(f)) {
        out.errors.push(reserved_problem(None, folder));
    }
    let name = bp.name.trim();
    if name.is_empty() {
        out.errors.push(Problem {
            stage: None,
            text: "the workflow needs a name".to_string(),
        });
    } else if other_names.contains(&name) {
        out.errors.push(Problem {
            stage: None,
            text: format!("another workflow is called ‘{name}’"),
        });
    }
    for (key, s) in &bp.stages {
        // Prompt files are named after stages.
        if is_plain_stage_name(key) && windows_reserved(key) {
            out.errors.push(reserved_problem(Some(key), key));
        }
        let mut err = |e: BlueprintError| {
            out.errors.push(Problem {
                stage: Some(key.clone()),
                text: e.to_string(),
            })
        };
        let bad = |problem: String| BlueprintError::BadStageKey {
            stage: key.clone(),
            problem,
        };
        if !is_plain_stage_name(key) {
            err(BlueprintError::BadStageName(key.clone()));
        }
        for r in &s.to {
            if r.stage != END && !bp.stages.contains_key(&r.stage) {
                err(BlueprintError::UnknownTarget {
                    stage: key.clone(),
                    target: r.stage.clone(),
                });
            }
        }
        if s.to.is_empty() {
            err(BlueprintError::NoRoute(key.clone()));
        }
        // The loader rejects a bad name only on a block's first line; on a
        // later one it reads the line as the description above, so saving
        // would silently change the workflow.
        for f in s.inputs.iter().chain(&s.outputs) {
            if !is_field_name(&f.name) {
                err(BlueprintError::BadField {
                    stage: key.clone(),
                    line: field_line(f).trim().to_string(),
                });
            }
        }
        if bp.is_foreman(s) {
            match s.does.unwrap_or(ForemanJob::Deliver) {
                ForemanJob::WatchCi => {
                    let whens: Vec<_> = s.to.iter().map(|r| r.when.as_deref()).collect();
                    if !(whens.len() == 2
                        && whens.contains(&Some("green"))
                        && whens.contains(&Some("red")))
                    {
                        err(bad(problem_watch_ci_routes()));
                    }
                }
                // `Deliver` is not written, so the loader lets it branch.
                job @ (ForemanJob::OpenPr | ForemanJob::WriteReport)
                    if !job_routes_ok(job, &s.to) =>
                {
                    err(bad(problem_takes_one_route(job)))
                }
                ForemanJob::SyncBase => {
                    let target =
                        |t: &str| bp.stage(t).map(|t| (!bp.is_foreman(t), t.to.as_slice()));
                    if let Some(p) = sync_base_routes_problem(key, &s.to, target) {
                        err(bad(p))
                    }
                }
                _ => {}
            }
        }
        if s.max_rounds == Some(0) {
            err(bad(problem_max_rounds()));
        }
        if let Some(target) = &s.split {
            let target_is_agent = bp.stage(target).is_some_and(|t| !bp.is_foreman(t));
            let has_items = s.outputs.iter().any(|f| f.name == "items");
            if let Some(p) = split_problem(target, s.approval, has_items, target_is_agent) {
                err(bad(p));
            }
        }
        for (k, v) in [("model", &s.model), ("effort", &s.effort)] {
            if v.as_deref().is_some_and(|v| v.trim().is_empty()) {
                err(bad(problem_empty_key(k)));
            } else if v.as_deref().is_some_and(|v| !plain_model_value(v)) {
                err(bad(problem_plain_key(k)));
            }
        }
        if s.verifies && bp.is_foreman(s) {
            err(bad(problem_not_on_foreman("verifies")));
        }
    }
    let verifiers = bp.stages.iter().map(|(k, s)| (k.as_str(), s.verifies));
    if let Some((first, second)) = two_verifiers(verifiers) {
        out.errors.push(Problem {
            stage: Some(second.to_string()),
            text: BlueprintError::BadStageKey {
                stage: second.to_string(),
                problem: problem_second_verifier(first),
            }
            .to_string(),
        });
    }
    let keys: Vec<&String> = bp.stages.keys().collect();
    for (i, b) in keys.iter().enumerate() {
        if let Some(a) = keys[..i].iter().find(|a| a.eq_ignore_ascii_case(b)) {
            out.errors.push(Problem {
                stage: Some(b.to_string()),
                text: format!("stages ‘{a}’ and ‘{b}’ differ only by letter case"),
            });
        }
    }
    if out.errors.is_empty() {
        if let Err(problem) = load_back(bp) {
            out.errors.push(problem);
        }
    }
    let order = bp.stage_order();
    for key in bp.stages.keys() {
        if !order.contains(&key.as_str()) {
            out.warnings.push(Problem {
                stage: Some(key.clone()),
                text: "not reachable from the start".to_string(),
            });
        }
    }
    let reaches_end = order
        .iter()
        .filter(|name| bp.question_stage.as_deref() != Some(**name))
        .filter_map(|n| bp.stage(n))
        .any(|s| s.to.iter().any(|r| r.stage == END));
    if !reaches_end {
        out.warnings.push(Problem {
            stage: None,
            text: "no path from the start to the end".to_string(),
        });
    }
    for (key, s) in &bp.stages {
        let Some(e) = s.effort.as_deref().filter(|e| !e.trim().is_empty()) else {
            continue;
        };
        if bp.is_foreman(s) {
            continue;
        }
        if !effort_levels(s.agent.as_deref()).contains(&e) {
            let who = s.agent.as_deref().unwrap_or("the task's agent");
            out.warnings.push(Problem {
                stage: Some(key.clone()),
                text: format!("effort ‘{e}’ is not one of {who}'s levels"),
            });
        }
    }
    out
}

/// The folder a workflow is saved in: lowercase, anything outside
/// `[a-z0-9_-]` becomes `-`, runs of `-` collapse, `-wf` after a name
/// Windows reserves; `-2`, `-3`, … when taken.
pub fn folder_name(name: &str, existing: &[&str]) -> String {
    let mut base = String::new();
    for c in name.to_lowercase().chars() {
        let c = if c.is_ascii_alphanumeric() || c == '_' {
            c
        } else {
            '-'
        };
        if c == '-' && base.ends_with('-') {
            continue;
        }
        base.push(c);
    }
    let base = base.trim_matches('-');
    let base = if base.is_empty() {
        "workflow".to_string()
    } else if windows_reserved(base) {
        format!("{base}-wf")
    } else {
        base.to_string()
    };
    let base = base.as_str();
    if !existing.contains(&base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !existing.contains(&c.as_str()))
        .expect("unbounded range")
}

/// `<name> (copy)`, then `<name> (copy 2)`, …
pub fn copy_name(name: &str, existing: &[&str]) -> String {
    let first = format!("{name} (copy)");
    if !existing.contains(&first.as_str()) {
        return first;
    }
    (2..)
        .map(|n| format!("{name} (copy {n})"))
        .find(|c| !existing.contains(&c.as_str()))
        .expect("unbounded range")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blueprint::Field;

    fn no_files(_: &str) -> std::io::Result<String> {
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "none"))
    }

    fn sample() -> Blueprint {
        let yaml = "blueprint:
  name: Sample
  start:
    to: build
  stages:
    build:
      worker: builder
      agent: codex
      effort: high
      prompt: hi
      to: pr
    pr:
      does: open_pr
      to: watch
    watch:
      does: watch_ci
      to:
        - { stage: done, when: green }
        - { stage: build, when: red }
    done:
      does: deliver
      to: end
";
        Blueprint::parse(yaml, &no_files).unwrap()
    }

    fn reparses(bp: &Blueprint) -> Blueprint {
        Blueprint::from_folder(&bp.to_folder()).unwrap()
    }

    #[test]
    fn add_stage_names_stage_n_and_links_from_the_selected_stage() {
        let mut bp = sample();
        let a = add_stage(&mut bp, Some("build"));
        assert_eq!(a, "stage_1");
        let s = bp.stage("stage_1").unwrap();
        assert_eq!(s.worker, "builder");
        assert_eq!(s.prompt, "");
        assert_eq!(
            s.to,
            vec![Route {
                stage: END.into(),
                when: None
            }]
        );
        assert_eq!(
            bp.stage("build").unwrap().to.last().unwrap().stage,
            "stage_1"
        );
        let b = add_stage(&mut bp, None);
        assert_eq!(b, "stage_2");
        bp.stages.remove("stage_1");
        assert_eq!(add_stage(&mut bp, None), "stage_1");
        let mut lone = sample();
        lone.stages.retain(|k, _| k == "pr" || k == "done");
        lone.stages.get_mut("pr").unwrap().to[0].stage = "done".into();
        assert_eq!(bp_worker_of(&mut lone), "builder");
    }

    fn bp_worker_of(bp: &mut Blueprint) -> String {
        let n = add_stage(bp, None);
        bp.stage(&n).unwrap().worker.clone()
    }

    #[test]
    fn delete_stage_drops_routes_to_it_and_moves_the_start() {
        let mut bp = sample();
        assert_eq!(delete_stage(&mut bp, "watch"), None);
        assert!(bp.stage("watch").is_none());
        assert!(bp
            .stages
            .values()
            .all(|s| s.to.iter().all(|r| r.stage != "watch")));
        let mut bp = sample();
        assert_eq!(delete_stage(&mut bp, "build"), Some("pr".to_string()));
        assert_eq!(bp.start, "pr");
    }

    #[test]
    fn rename_rewrites_routes_and_start() {
        let mut bp = sample();
        rename_stage(&mut bp, "build", "make").unwrap();
        assert_eq!(bp.start, "make");
        assert_eq!(bp.stage("make").unwrap().name, "make");
        assert!(bp.stage("build").is_none());
        assert_eq!(bp.stage("watch").unwrap().to[1].stage, "make");
        assert_eq!(reparses(&bp).stage_order(), bp.stage_order());
    }

    #[test]
    fn worker_switch_clears_fields_the_other_worker_rejects() {
        let mut bp = sample();
        {
            let s = bp.stages.get_mut("build").unwrap();
            s.model = Some("m".into());
            s.max_rounds = Some(3);
        }
        set_worker(&mut bp, "build", Worker::App);
        let s = bp.stage("build").unwrap();
        assert!(s.agent.is_none() && s.model.is_none() && s.effort.is_none());
        assert!(s.max_rounds.is_none());
        assert_eq!(s.does, Some(ForemanJob::Deliver));
        assert_eq!(s.worker, bp.worker);
        reparses(&bp);
        set_worker(&mut bp, "build", Worker::Agent);
        let s = bp.stage("build").unwrap();
        assert!(s.does.is_none());
        assert_ne!(s.worker, bp.worker);
        reparses(&bp);
    }

    #[test]
    fn watch_ci_job_gets_green_and_red_routes() {
        let mut bp = sample();
        set_job(&mut bp, "pr", ForemanJob::WatchCi);
        let s = bp.stage("pr").unwrap();
        assert_eq!(s.does, Some(ForemanJob::WatchCi));
        assert_eq!(
            s.to,
            vec![
                Route {
                    stage: "watch".into(),
                    when: Some("green".into())
                },
                Route {
                    stage: END.into(),
                    when: Some("red".into())
                },
            ]
        );
        reparses(&bp);
        set_job(&mut bp, "pr", ForemanJob::Deliver);
        let s = bp.stage("pr").unwrap();
        assert_eq!(
            s.to,
            vec![Route {
                stage: "watch".into(),
                when: None
            }]
        );
        reparses(&bp);
    }

    #[test]
    fn problems_list_every_error_with_its_stage() {
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().to[0].stage = "nowhere".into();
        bp.stages.get_mut("pr").unwrap().to.clear();
        let p = problems(&bp, &[], None);
        assert_eq!(p.errors.len(), 2);
        assert_eq!(p.errors[0].stage.as_deref(), Some("build"));
        assert!(p.errors[0].text.contains("nowhere"));
        assert_eq!(p.errors[1].stage.as_deref(), Some("pr"));
        assert!(p.errors[1].text.contains("no route"));
        assert!(problems(&sample(), &[], None).errors.is_empty());
    }

    #[test]
    fn name_must_differ_from_every_other_workflow() {
        let mut bp = sample();
        bp.name = "  ".into();
        let p = problems(&bp, &[], None);
        assert_eq!(p.errors[0].text, "the workflow needs a name");
        assert_eq!(p.errors[0].stage, None);
        bp.name = "Request to PR".into();
        let p = problems(&bp, &["Other", "Request to PR"], None);
        assert_eq!(
            p.errors[0].text,
            "another workflow is called ‘Request to PR’"
        );
        assert!(problems(&bp, &["Other"], None).errors.is_empty());
    }

    #[test]
    fn unreachable_stage_is_a_warning_not_an_error() {
        let mut bp = sample();
        let n = add_stage(&mut bp, None);
        let p = problems(&bp, &[], None);
        assert!(p.errors.is_empty());
        assert_eq!(p.warnings.len(), 1);
        assert_eq!(p.warnings[0].stage.as_deref(), Some(n.as_str()));
        assert_eq!(p.warnings[0].text, "not reachable from the start");
        let mut bp = sample();
        bp.stages.get_mut("done").unwrap().to[0].stage = "build".into();
        let p = problems(&bp, &[], None);
        assert!(p.errors.is_empty());
        assert!(p
            .warnings
            .iter()
            .any(|w| w.text == "no path from the start to the end"));
    }

    #[test]
    fn effort_outside_the_agents_levels_warns() {
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().effort = Some("max".into());
        let p = problems(&bp, &[], None);
        assert_eq!(p.warnings.len(), 1);
        assert_eq!(
            p.warnings[0].text,
            "effort ‘max’ is not one of codex's levels"
        );
        assert_eq!(p.warnings[0].stage.as_deref(), Some("build"));
    }

    #[test]
    fn effort_levels_per_agent() {
        assert_eq!(
            effort_levels(Some("claude-code")),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            effort_levels(Some("codex")),
            ["minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            effort_levels(Some("pi")),
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            effort_levels(Some("antigravity")),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            effort_levels(Some("muse")),
            ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"]
        );
        assert!(effort_levels(Some("opencode")).is_empty());
        assert!(effort_levels(Some("kimi")).is_empty());
        let union = ["low", "medium", "high", "xhigh", "max", "minimal", "off"];
        assert_eq!(effort_levels(None), union);
        assert_eq!(effort_levels(Some("other")), union);
    }

    #[test]
    fn folder_and_copy_names() {
        assert_eq!(folder_name("Ready PR (mine)", &[]), "ready-pr-mine");
        assert_eq!(
            folder_name("Ready PR (mine)", &["ready-pr-mine"]),
            "ready-pr-mine-2"
        );
        assert_eq!(folder_name("a b", &["a-b", "a-b-2"]), "a-b-3");
        assert_eq!(copy_name("X", &[]), "X (copy)");
        assert_eq!(copy_name("X", &["X (copy)"]), "X (copy 2)");
        assert_eq!(copy_name("X", &["X (copy)", "X (copy 2)"]), "X (copy 3)");
    }

    #[test]
    fn rename_may_change_only_the_case_of_the_stage_itself() {
        let mut bp = sample();
        rename_stage(&mut bp, "build", "Build").unwrap();
        assert_eq!(bp.start, "Build");
        assert!(bp.stage("build").is_none());
        assert_eq!(reparses(&bp).stage_order(), bp.stage_order());
        let before = bp.clone();
        let e = rename_stage(&mut bp, "Build", "PR").unwrap_err();
        assert_eq!(e, "a stage called ‘pr’ already exists");
        assert_eq!(bp, before);
    }

    #[test]
    fn stages_that_differ_only_by_case_are_an_error() {
        let mut bp = sample();
        let mut twin = bp.stage("build").unwrap().clone();
        twin.name = "Build".into();
        bp.stages.insert("Build".into(), twin);
        let p = problems(&bp, &[], None);
        assert_eq!(
            p.errors,
            [Problem {
                stage: Some("build".into()),
                text: "stages ‘Build’ and ‘build’ differ only by letter case".into(),
            }]
        );
    }

    #[test]
    fn rename_refuses_a_taken_or_unplain_name() {
        let mut bp = sample();
        let before = bp.clone();
        assert!(rename_stage(&mut bp, "build", "pr").is_err());
        assert!(rename_stage(&mut bp, "build", "end").is_err());
        assert!(rename_stage(&mut bp, "build", "a b").is_err());
        assert_eq!(bp, before);
    }

    #[test]
    fn agent_to_agent_keeps_the_worker() {
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().worker = "reviewer".into();
        set_worker(&mut bp, "build", Worker::Agent);
        assert_eq!(bp.stage("build").unwrap().worker, "reviewer");
    }

    #[test]
    fn set_job_open_pr_keeps_the_plain_route() {
        let mut bp = sample();
        set_job(&mut bp, "watch", ForemanJob::OpenPr);
        let s = bp.stage("watch").unwrap();
        assert_eq!(s.does, Some(ForemanJob::OpenPr));
        assert_eq!(
            s.to,
            vec![Route {
                stage: "done".into(),
                when: None
            }]
        );
        reparses(&bp);
    }

    #[test]
    fn deleting_a_missing_stage_changes_nothing() {
        let mut bp = sample();
        let before = bp.clone();
        assert_eq!(delete_stage(&mut bp, "nope"), None);
        assert_eq!(bp, before);
    }

    #[test]
    fn fallback_errors_name_their_stage() {
        let mut bp = sample();
        bp.start = "ghost".into();
        let p = problems(&bp, &[], None);
        assert_eq!(p.errors.len(), 1);
        assert_eq!(p.errors[0].stage, None);
        // An error only the loader sees: a stage key the editor checks miss.
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().agent = Some("nope".into());
        let p = problems(&bp, &[], None);
        assert_eq!(p.errors[0].stage.as_deref(), Some("build"));
    }

    #[test]
    fn editor_messages_equal_the_loaders() {
        type Edit = fn(&mut Blueprint);
        let cases: Vec<(&str, Edit)> = vec![
            ("watch", |b| {
                b.stages.get_mut("watch").unwrap().to.pop();
            }),
            ("pr", |b| {
                b.stages.get_mut("pr").unwrap().to.push(Route {
                    stage: "end".into(),
                    when: None,
                })
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().max_rounds = Some(0)
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().model = Some(" ".into())
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().effort = Some("".into())
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().model = Some("a b".into())
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().effort = Some("-x".into())
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().inputs = vec![Field {
                    name: "Goal".into(),
                    description: "what to build".into(),
                }]
            }),
            ("build", |b| {
                b.stages.get_mut("build").unwrap().outputs = vec![Field {
                    name: "".into(),
                    description: "".into(),
                }]
            }),
        ];
        for (stage, edit) in cases {
            let mut bp = sample();
            edit(&mut bp);
            let p = problems(&bp, &[], None);
            assert_eq!(p.errors.len(), 1, "{stage}");
            assert_eq!(p.errors[0].stage.as_deref(), Some(stage));
            let loader = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap_err();
            assert_eq!(p.errors[0].text, loader.to_string());
        }
    }

    #[test]
    fn a_model_or_effort_that_is_not_plain_is_an_error_beside_others() {
        let mut bp = sample();
        let build = bp.stages.get_mut("build").unwrap();
        build.max_rounds = Some(0);
        build.model = Some("m;x".into());
        build.effort = Some("high$".into());
        let p = problems(&bp, &[], None);
        let texts: Vec<&str> = p.errors.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(p.errors.len(), 3, "{texts:?}");
        assert!(p.errors.iter().all(|e| e.stage.as_deref() == Some("build")), "{p:?}");
        for key in ["model", "effort"] {
            let want = BlueprintError::BadStageKey {
                stage: "build".into(),
                problem: problem_plain_key(key),
            }
            .to_string();
            assert!(texts.contains(&want.as_str()), "{key}: {texts:?}");
        }
        // A plain value with every allowed character is fine.
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().model = Some("openai/gpt-5.1_x:y[1m]@2026".into());
        assert!(problems(&bp, &[], None).errors.is_empty());
    }

    #[test]
    fn a_bad_field_name_on_a_later_row_is_an_error() {
        let field = |name: &str| Field {
            name: name.into(),
            description: "d".into(),
        };
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().outputs = vec![field("summary"), field("Notes")];
        // The loader reads `Notes: d` as more of `summary`'s description.
        let read = reparses(&bp);
        assert_eq!(read.stage("build").unwrap().outputs.len(), 1);
        let p = problems(&bp, &[], None);
        assert_eq!(p.errors.len(), 1, "{p:?}");
        assert_eq!(p.errors[0].stage.as_deref(), Some("build"));
        assert_eq!(
            p.errors[0].text,
            BlueprintError::BadField {
                stage: "build".into(),
                line: "Notes: d".into()
            }
            .to_string()
        );
        // A name the loader reads back is fine.
        bp.stages.get_mut("build").unwrap().outputs[1].name = "_notes_2".into();
        assert!(problems(&bp, &[], None).errors.is_empty());
        assert_eq!(reparses(&bp).stage("build").unwrap().outputs.len(), 2);
    }

    #[test]
    fn a_workflow_that_would_not_load_back_as_edited_is_an_error() {
        // A newline in a field's description: the loader reads the second
        // line as a field of its own.
        let mut bp = sample();
        bp.stages.get_mut("build").unwrap().outputs = vec![Field {
            name: "summary".into(),
            description: "what was done\nnotes: and more".into(),
        }];
        assert!(Blueprint::from_folder(&bp.to_folder()).is_ok());
        let p = problems(&bp, &[], None);
        assert_eq!(
            p.errors,
            [Problem {
                stage: Some("build".into()),
                text: NOT_LOADED_BACK.into(),
            }]
        );
        assert_eq!(
            NOT_LOADED_BACK,
            "this workflow would not load back as edited"
        );
        assert_eq!(load_back(&bp).unwrap_err(), p.errors[0]);

        // What the file form only tidies is no difference: an app stage
        // without a job (Deliver), an About with spaces round it.
        let mut bp = sample();
        bp.stages.get_mut("done").unwrap().does = None;
        bp.stages.get_mut("build").unwrap().about = Some("Builds it. ".into());
        bp.stages.get_mut("pr").unwrap().about = Some("  ".into());
        bp.stages.get_mut("build").unwrap().outputs = vec![Field {
            name: "summary".into(),
            description: " padded ".into(),
        }];
        assert!(problems(&bp, &[], None).errors.is_empty());
        let read = load_back(&bp).unwrap();
        assert_eq!(read.stage("done").unwrap().does, Some(ForemanJob::Deliver));
        assert_eq!(
            read.stage("build").unwrap().about.as_deref(),
            Some("Builds it.")
        );
    }

    #[test]
    fn add_stage_after_a_fixed_route_job_adds_it_unlinked() {
        let mut bp = sample();
        let before = bp.stage("watch").unwrap().to.clone();
        let n = add_stage(&mut bp, Some("watch"));
        assert!(bp.stage(&n).is_some());
        assert_eq!(bp.stage("watch").unwrap().to, before);
        assert!(problems(&bp, &[], None).errors.is_empty());
        assert!(routes_fixed(&bp, bp.stage("watch").unwrap()));
        for free in ["build", "pr", "done"] {
            assert!(!routes_fixed(&bp, bp.stage(free).unwrap()), "{free}");
        }
    }

    #[test]
    fn windows_reserved_names_are_an_error() {
        for name in [
            "con", "CON", "Aux", "nul", "prn", "com1", "COM9", "lpt1", "Lpt9",
        ] {
            let mut bp = sample();
            rename_stage(&mut bp, "build", name).unwrap();
            let p = problems(&bp, &[], None);
            assert_eq!(
                p.errors,
                [Problem {
                    stage: Some(name.into()),
                    text: format!("‘{name}’ is a reserved file name on Windows"),
                }],
                "{name}"
            );
        }
        for fine in ["console", "com10", "lpt", "com0", "nul_2"] {
            let mut bp = sample();
            rename_stage(&mut bp, "build", fine).unwrap();
            assert!(problems(&bp, &[], None).errors.is_empty(), "{fine}");
        }
        for folder in ["aux", "Con.d", "nul.txt", "com3.x.y"] {
            assert_eq!(
                problems(&sample(), &[], Some(folder)).errors,
                [Problem {
                    stage: None,
                    text: format!("‘{folder}’ is a reserved file name on Windows"),
                }],
                "{folder}"
            );
        }
        assert!(problems(&sample(), &[], Some("my-con")).errors.is_empty());
        assert_eq!(folder_name("CON", &[]), "con-wf");
        assert_eq!(folder_name("lpt1", &["lpt1-wf"]), "lpt1-wf-2");
        assert_eq!(folder_name("Nul!", &[]), "nul-wf");
        assert_eq!(folder_name("console", &[]), "console");
    }

    #[test]
    fn a_branching_deliver_stage_is_not_an_editor_error() {
        let mut bp = sample();
        bp.stages.get_mut("done").unwrap().to = vec![
            Route {
                stage: "end".into(),
                when: Some("a".into()),
            },
            Route {
                stage: "build".into(),
                when: Some("b".into()),
            },
        ];
        assert!(Blueprint::parse(&bp.to_yaml(), &no_files).is_ok());
        assert!(problems(&bp, &[], None).errors.is_empty());
    }

    #[test]
    fn sync_base_job_keeps_one_plain_route() {
        let mut bp = sample();
        set_job(&mut bp, "watch", ForemanJob::SyncBase);
        let s = bp.stage("watch").unwrap();
        assert_eq!(s.does, Some(ForemanJob::SyncBase));
        assert_eq!(
            s.to,
            vec![Route {
                stage: "done".into(),
                when: None
            }]
        );
        assert!(!routes_fixed(&bp, s));
        assert_eq!(reparses(&bp), bp);
        assert!(problems(&bp, &[], None).errors.is_empty());
    }

    #[test]
    fn set_split_follows_renames_and_deletes_and_clears_with_the_worker() {
        let mut bp = sample();
        let b = bp.stages.get_mut("build").unwrap();
        b.approval = true;
        b.outputs = vec![Field {
            name: "items".into(),
            description: "pieces".into(),
        }];
        add_stage(&mut bp, None);
        set_split(&mut bp, "build", Some("stage_1"));
        assert!(problems(&bp, &[], None).errors.is_empty());
        assert_eq!(reparses(&bp), bp);
        rename_stage(&mut bp, "stage_1", "impl").unwrap();
        assert_eq!(bp.stage("build").unwrap().split.as_deref(), Some("impl"));
        delete_stage(&mut bp, "impl");
        assert_eq!(bp.stage("build").unwrap().split, None);
        set_split(&mut bp, "build", Some("build"));
        set_worker(&mut bp, "build", Worker::App);
        assert_eq!(bp.stage("build").unwrap().split, None);
        set_split(&mut bp, "build", None);
    }

    #[test]
    fn editor_split_messages_equal_the_loaders() {
        type Edit = fn(&mut Blueprint);
        let cases: Vec<(&str, Edit)> = vec![
            ("build", |b| {
                let s = b.stages.get_mut("build").unwrap();
                s.approval = false;
                s.outputs = vec![Field {
                    name: "items".into(),
                    description: "".into(),
                }];
                s.split = Some("build".into());
            }),
            ("build", |b| {
                let s = b.stages.get_mut("build").unwrap();
                s.approval = true;
                s.split = Some("build".into());
            }),
            ("build", |b| {
                let s = b.stages.get_mut("build").unwrap();
                s.approval = true;
                s.outputs = vec![Field {
                    name: "items".into(),
                    description: "".into(),
                }];
                s.split = Some("pr".into());
            }),
            ("build", |b| {
                let s = b.stages.get_mut("build").unwrap();
                s.approval = true;
                s.outputs = vec![Field {
                    name: "items".into(),
                    description: "".into(),
                }];
                s.split = Some("nope".into());
            }),
            ("pr", |b| {
                b.stages.get_mut("pr").unwrap().to.push(Route {
                    stage: "end".into(),
                    when: None,
                });
                b.stages.get_mut("pr").unwrap().does = Some(ForemanJob::SyncBase);
            }),
        ];
        for (stage, edit) in cases {
            let mut bp = sample();
            edit(&mut bp);
            let p = problems(&bp, &[], None);
            assert_eq!(p.errors.len(), 1, "{stage}: {:?}", p.errors);
            assert_eq!(p.errors[0].stage.as_deref(), Some(stage));
            let loader = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap_err();
            assert_eq!(p.errors[0].text, loader.to_string());
        }
    }

    #[test]
    fn set_permissions_sets_the_level_and_it_reads_back() {
        let mut bp = sample();
        assert_eq!(bp.permissions, Permissions::Guarded);
        set_permissions(&mut bp, Permissions::Unattended);
        assert_eq!(reparses(&bp).permissions, Permissions::Unattended);
        assert!(problems(&bp, &[], None).errors.is_empty());
    }

    #[test]
    fn sync_base_conflict_routes_are_checked_as_the_loader_does() {
        type Edit = fn(&mut Blueprint);
        let cases: Vec<(Edit, &str)> = vec![
            // A conditional route alone.
            (
                |b| b.stages.get_mut("sync_base").unwrap().to.retain(|r| r.when.is_some()),
                "sync_base needs a route without a \"when\"",
            ),
            // To a foreman stage.
            (
                |b| b.stages.get_mut("sync_base").unwrap().to[1].stage = "create_pr".into(),
                "the conflict route goes to \u{2018}create_pr\u{2019}, which must be an agent stage whose only route is back to \u{2018}sync_base\u{2019}",
            ),
            // To an agent stage that goes on elsewhere.
            (
                |b| b.stages.get_mut("resolve_conflicts").unwrap().to[0].stage = "create_pr".into(),
                "the conflict route goes to \u{2018}resolve_conflicts\u{2019}, which must be an agent stage whose only route is back to \u{2018}sync_base\u{2019}",
            ),
            (
                |b| {
                    b.stages.get_mut("resolve_conflicts").unwrap().to.push(Route {
                        stage: "create_pr".into(),
                        when: None,
                    })
                },
                "the conflict route goes to \u{2018}resolve_conflicts\u{2019}, which must be an agent stage whose only route is back to \u{2018}sync_base\u{2019}",
            ),
        ];
        for (edit, text) in cases {
            let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
            edit(&mut bp);
            let p = problems(&bp, &[], None);
            assert_eq!(p.errors.len(), 1, "{p:?}");
            assert_eq!(p.errors[0].stage.as_deref(), Some("sync_base"));
            assert!(p.errors[0].text.ends_with(text), "{}", p.errors[0].text);
            let loader = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap_err();
            assert_eq!(p.errors[0].text, loader.to_string());
        }
    }

    #[test]
    fn sync_base_may_have_a_conflict_route_in_the_editor() {
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        assert!(problems(&bp, &[], None).errors.is_empty());
        assert_eq!(reparses(&bp), bp);
        let sync = bp.stages.get_mut("sync_base").unwrap();
        sync.to.push(Route {
            stage: "create_pr".into(),
            when: Some("again".into()),
        });
        assert!(!problems(&bp, &[], None).errors.is_empty());
    }
}
