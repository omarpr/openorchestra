//! The blueprint: a YAML description of stages, their workers, inputs,
//! outputs, prompts and routes. Mirrors Warp's blueprint format, plus
//! `approval: true` to pause a run after a stage until it is approved.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The terminal route target: a run that routes here is finished.
pub const END: &str = "end";

/// The names a stage's `agent` key may take: an agent kind (as
/// `AgentKind::as_str` names it) or `other`, the second agent.
pub const STAGE_AGENTS: [&str; 8] = [
    "claude-code",
    "codex",
    "pi",
    "antigravity",
    "muse",
    "opencode",
    "kimi",
    "other",
];

/// The outcome a catch-up (`sync_base`) stage reports for a rebase that
/// stopped on a conflict. Its route is the stage's one route with a `when:`
/// (whose text only describes it for people; it is matched by this outcome,
/// not by its text; the plain route is the other).
pub const CONFLICT: &str = "conflict";

/// Serde gives the editor's drafts the workflow as it is, even one that
/// would not load; files go through `to_folder` / `parse` instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blueprint {
    pub name: String,
    pub worker: String,
    pub start: String,
    pub stages: BTreeMap<String, Stage>,
    /// How much the workflow's agents may do without asking.
    #[serde(default)]
    pub permissions: Permissions,
    /// Optional agent stage used for an `ask` before restarting the asking stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_stage: Option<String>,
}

/// The permission level of a workflow's agents: `Guarded` launches them as
/// the app always has; `Unattended` gives each agent its own no-prompt flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permissions {
    #[default]
    Guarded,
    Unattended,
}

impl Permissions {
    fn is_guarded(&self) -> bool {
        *self == Permissions::Guarded
    }
}

/// A workflow as files: the YAML and its prompt files. Prompt keys are paths
/// relative to the folder (`stages/<stage>.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowFolder {
    pub yaml: String,
    pub prompts: BTreeMap<String, String>,
}

/// Its optional keys default, so JSON written before one was added reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    pub worker: String,
    pub approval: bool,
    pub inputs: Vec<Field>,
    pub outputs: Vec<Field>,
    pub prompt: String,
    pub to: Vec<Route>,
    /// A line or two for people on what the stage does; not the agent's prompt.
    #[serde(default)]
    pub about: Option<String>,
    /// The agent kind that runs the stage, as written (`claude-code`,
    /// `codex`, `pi`, `other`); `None` = the task's agent.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// How many attempts the stage may have in one run; `None` = no cap.
    #[serde(default)]
    pub max_rounds: Option<u32>,
    /// What a foreman stage does; `Some` on every foreman stage.
    #[serde(default)]
    pub does: Option<ForemanJob>,
    /// An agent stage's split: once its attempt is approved, the run makes
    /// one item run per entry of its `items` output, each starting at this
    /// stage. Needs `approval: true` and an `items` output.
    #[serde(default)]
    pub split: Option<String>,
    /// The agent stage that proves the change on the running app and rates
    /// its merge risk. At most one stage of a blueprint verifies.
    #[serde(default)]
    pub verifies: bool,
}

/// A job the app does itself on a foreman stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForemanJob {
    Deliver,
    OpenPr,
    WatchCi,
    /// Rebase the branch onto its base branch.
    SyncBase,
    /// Write the previous stage's report to a Markdown (`.md`) or plain-text
    /// (`.txt`) file without pushing or opening a pull request.
    WriteReport,
}

impl ForemanJob {
    pub fn as_str(self) -> &'static str {
        match self {
            ForemanJob::Deliver => "deliver",
            ForemanJob::OpenPr => "open_pr",
            ForemanJob::WatchCi => "watch_ci",
            ForemanJob::SyncBase => "sync_base",
            ForemanJob::WriteReport => "write_report",
        }
    }

    /// The `when:` values a stage's routes match on.
    pub fn outcomes(self) -> &'static [&'static str] {
        match self {
            ForemanJob::WatchCi => &["green", "red"],
            _ => &[],
        }
    }

    /// Outcomes a stage may route on besides its plain route: a rebase that
    /// stopped on a conflict.
    pub fn optional_outcomes(self) -> &'static [&'static str] {
        match self {
            ForemanJob::SyncBase => &[CONFLICT],
            _ => &[],
        }
    }

    fn from_name(name: &str) -> Option<ForemanJob> {
        [
            ForemanJob::Deliver,
            ForemanJob::OpenPr,
            ForemanJob::WatchCi,
            ForemanJob::SyncBase,
            ForemanJob::WriteReport,
        ]
        .into_iter()
        .find(|j| j.as_str() == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub stage: String,
    #[serde(default)]
    pub when: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlueprintError {
    Yaml(String),
    NoStages,
    UnknownStart(String),
    UnknownTarget {
        stage: String,
        target: String,
    },
    NoRoute(String),
    BadField {
        stage: String,
        line: String,
    },
    Prompt {
        stage: String,
        path: String,
        error: String,
    },
    /// A stage name outside `[A-Za-z0-9_-]+`, or the reserved `end`. Stage
    /// names become folder names, so they must not carry path separators.
    BadStageName(String),
    /// A stage key that is unknown, misplaced or inconsistent with the
    /// stage's routes.
    BadStageKey {
        stage: String,
        problem: String,
    },
}

impl std::fmt::Display for BlueprintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlueprintError::Yaml(e) => write!(f, "invalid blueprint YAML: {e}"),
            BlueprintError::NoStages => write!(f, "blueprint has no stages"),
            BlueprintError::UnknownStart(s) => {
                write!(f, "blueprint starts at unknown stage {s:?}")
            }
            BlueprintError::UnknownTarget { stage, target } => {
                write!(f, "stage {stage:?} routes to unknown stage {target:?}")
            }
            BlueprintError::NoRoute(s) => write!(f, "stage {s:?} has no route"),
            BlueprintError::BadField { stage, line } => {
                write!(f, "stage {stage:?} has a malformed field line {line:?}")
            }
            BlueprintError::Prompt { stage, path, error } => {
                write!(f, "stage {stage:?} prompt file {path:?}: {error}")
            }
            BlueprintError::BadStageName(n) => write!(
                f,
                "stage name {n:?} must be letters, digits, `-` or `_` and not `end`"
            ),
            BlueprintError::BadStageKey { stage, problem } => {
                write!(f, "stage {stage:?}: {problem}")
            }
        }
    }
}

impl std::error::Error for BlueprintError {}

#[derive(Deserialize, Serialize)]
struct RawFile {
    blueprint: RawBlueprint,
}

#[derive(Deserialize, Serialize)]
struct RawBlueprint {
    #[serde(default = "default_name")]
    name: String,
    #[serde(default = "default_worker")]
    worker: String,
    start: RawStart,
    stages: BTreeMap<String, RawStage>,
    #[serde(default, skip_serializing_if = "Permissions::is_guarded")]
    permissions: Permissions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    question_stage: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct RawStart {
    to: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawStage {
    worker: Option<String>,
    #[serde(default)]
    approval: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    inputs: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outputs: Option<String>,
    prompt: Option<RawPrompt>,
    to: Option<RawTo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    does: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    split: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verifies: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum RawPrompt {
    Text(String),
    File { file: String },
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum RawTo {
    One(String),
    Many(Vec<RawRoute>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawRoute {
    stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    when: Option<String>,
}

fn default_name() -> String {
    "custom".to_string()
}

fn default_worker() -> String {
    "foreman".to_string()
}

/// Parse a prose block into fields. A line `name: description` (name
/// matching `[a-z_][a-z0-9_]*`) starts a field; any other non-empty line
/// continues the previous field's description.
fn parse_fields(stage: &str, text: &str) -> Result<Vec<Field>, BlueprintError> {
    let mut fields: Vec<Field> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((name, desc)) = split_field(line) {
            fields.push(Field {
                name: name.to_string(),
                description: desc.trim().to_string(),
            });
        } else if let Some(last) = fields.last_mut() {
            if !last.description.is_empty() {
                last.description.push(' ');
            }
            last.description.push_str(line);
        } else {
            return Err(BlueprintError::BadField {
                stage: stage.to_string(),
                line: line.to_string(),
            });
        }
    }
    Ok(fields)
}

pub(crate) fn problem_watch_ci_routes() -> String {
    "watch_ci needs one \"green\" and one \"red\" route".to_string()
}

pub(crate) fn problem_takes_one_route(job: ForemanJob) -> String {
    format!("{} takes one route", job.as_str())
}

/// Whether a stage that does `job` has routes the job allows, where it
/// takes one: one route. `SyncBase`'s are checked whole by
/// [`sync_base_routes_problem`]. `Deliver` may branch, as old workflows did.
pub(crate) fn job_routes_ok(job: ForemanJob, to: &[Route]) -> bool {
    match job {
        ForemanJob::SyncBase => true,
        _ => to.len() <= 1,
    }
}

pub(crate) fn problem_sync_base_plain_route() -> String {
    "sync_base needs a route without a \"when\"".to_string()
}

pub(crate) fn problem_conflict_target(sync_base: &str, target: &str) -> String {
    format!(
        "the conflict route goes to \u{2018}{target}\u{2019}, which must be an agent stage whose only route is back to \u{2018}{sync_base}\u{2019}"
    )
}

/// What is wrong with the routes `to` of `sync_base` stage `name`, if
/// anything: the checks in order, shared by the loader and the editor so
/// their messages cannot drift. It takes one plain route, and at most one
/// with a `when`, its conflict route. That one must go to an agent stage
/// whose only route leads back to `name`, so the rebase it starts with
/// stopped is finished by the catch-up stage again. `target(t)`: whether
/// stage `t` is an agent stage, and its routes; `None` for no such stage.
pub(crate) fn sync_base_routes_problem<'a>(
    name: &str,
    to: &[Route],
    target: impl Fn(&str) -> Option<(bool, &'a [Route])>,
) -> Option<String> {
    let plain = to.iter().filter(|r| r.when.is_none()).count();
    if to.len() > 2 || plain > 1 || to.len() - plain > 1 {
        return Some(problem_takes_one_route(ForemanJob::SyncBase));
    }
    if !to.is_empty() && plain == 0 {
        return Some(problem_sync_base_plain_route());
    }
    let conflict = to.iter().find(|r| r.when.is_some())?;
    let back = |routes: &[Route]| routes.len() == 1 && routes[0].stage == name;
    match target(&conflict.stage) {
        Some((true, routes)) if back(routes) => None,
        _ => Some(problem_conflict_target(name, &conflict.stage)),
    }
}

pub(crate) fn problem_max_rounds() -> String {
    "max_rounds must be at least 1".to_string()
}

/// What is wrong with a stage's `split`, if anything: the checks in order,
/// shared by the loader and the editor so their messages cannot drift.
pub(crate) fn split_problem(
    target: &str,
    approval: bool,
    has_items_output: bool,
    target_is_agent_stage: bool,
) -> Option<String> {
    if !approval {
        Some("split needs approval: true".to_string())
    } else if !has_items_output {
        Some("split needs an \"items\" output".to_string())
    } else if !target_is_agent_stage {
        Some(format!("split target ‘{target}’ is not an agent stage"))
    } else {
        None
    }
}

/// The problem of a second stage with `verifies: true`, where `first` (the
/// first by name) already verifies. Shared by the loader and the editor.
pub(crate) fn problem_second_verifier(first: &str) -> String {
    format!("only one stage may verify, and ‘{first}’ already does")
}

/// The first two stages by name with `verifies: true`, when there are two.
pub(crate) fn two_verifiers<'a>(
    stages: impl Iterator<Item = (&'a str, bool)>,
) -> Option<(&'a str, &'a str)> {
    let mut verifiers = stages.filter(|(_, v)| *v).map(|(name, _)| name);
    Some((verifiers.next()?, verifiers.next()?))
}

pub(crate) fn problem_not_on_foreman(key: &str) -> String {
    format!("\"{key}\" is not allowed on a foreman stage")
}

pub(crate) fn problem_empty_key(key: &str) -> String {
    format!("\"{key}\" must not be empty")
}

/// A stage's `model` or `effort` holds a character other than a letter, a
/// digit or `.` `_` `:` `-` `/` `[` `]` `@`, or starts with `-`: the value
/// is passed to the agent's command line.
pub(crate) fn problem_plain_key(key: &str) -> String {
    format!("\"{key}\" may use only letters, digits and . _ : - / [ ] @ and must not start with -")
}

/// Whether `value` is a `model` or `effort` the app passes on: letters,
/// digits and `.` `_` `:` `-` `/` `[` `]` `@` only (`/` for `provider/model`
/// ids, `[1m]` for a context size, `@` for a dated model id), and no leading
/// `-`, so it never reads as a flag. Each value still reaches the agent as
/// one argument of its own, quoted for the login shell, or as a TOML string.
pub(crate) fn plain_model_value(value: &str) -> bool {
    !value.starts_with('-')
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-' | '/' | '[' | ']' | '@')
        })
}

pub(crate) fn is_plain_stage_name(name: &str) -> bool {
    name != END
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn fields_to_text(fields: &[Field]) -> Option<String> {
    (!fields.is_empty()).then(|| fields.iter().map(field_line).collect::<Vec<_>>().join("\n"))
}

fn split_field(line: &str) -> Option<(&str, &str)> {
    let (name, desc) = line.split_once(':')?;
    is_field_name(name).then_some((name, desc))
}

/// Whether `name` starts a field line: `[a-z_][a-z0-9_]*`. A line with any
/// other name continues the previous field's description.
pub(crate) fn is_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A field as its line is written in `inputs: |-` / `outputs: |-`.
pub(crate) fn field_line(f: &Field) -> String {
    format!("{}: {}", f.name, f.description)
}

/// The folder holding a blueprint file; a bare filename means the current
/// directory (`Path::parent` yields an empty path for it).
fn blueprint_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

impl Blueprint {
    /// Parse and validate a blueprint. `load_prompt` resolves a `file:`
    /// prompt path to its contents.
    pub fn parse(
        yaml: &str,
        load_prompt: &dyn Fn(&str) -> std::io::Result<String>,
    ) -> Result<Blueprint, BlueprintError> {
        let raw: RawFile =
            serde_yaml_ng::from_str(yaml).map_err(|e| BlueprintError::Yaml(e.to_string()))?;
        let raw = raw.blueprint;
        if raw.stages.is_empty() {
            return Err(BlueprintError::NoStages);
        }
        if !raw.stages.contains_key(&raw.start.to) {
            return Err(BlueprintError::UnknownStart(raw.start.to));
        }
        if let Some(bad) = raw.stages.keys().find(|n| !is_plain_stage_name(n)) {
            return Err(BlueprintError::BadStageName(bad.clone()));
        }
        let mut stages = BTreeMap::new();
        for (name, rs) in &raw.stages {
            let inputs = parse_fields(name, rs.inputs.as_deref().unwrap_or(""))?;
            let outputs = parse_fields(name, rs.outputs.as_deref().unwrap_or(""))?;
            let prompt = match &rs.prompt {
                None => String::new(),
                Some(RawPrompt::Text(t)) => t.clone(),
                Some(RawPrompt::File { file }) => {
                    load_prompt(file).map_err(|e| BlueprintError::Prompt {
                        stage: name.clone(),
                        path: file.clone(),
                        error: e.to_string(),
                    })?
                }
            };
            let to: Vec<Route> = match &rs.to {
                None => Vec::new(),
                Some(RawTo::One(s)) => vec![Route {
                    stage: s.clone(),
                    when: None,
                }],
                Some(RawTo::Many(rs)) => rs
                    .iter()
                    .map(|r| Route {
                        stage: r.stage.clone(),
                        when: r.when.clone(),
                    })
                    .collect(),
            };
            if to.is_empty() {
                return Err(BlueprintError::NoRoute(name.clone()));
            }
            for r in &to {
                if r.stage != END && !raw.stages.contains_key(&r.stage) {
                    return Err(BlueprintError::UnknownTarget {
                        stage: name.clone(),
                        target: r.stage.clone(),
                    });
                }
            }
            let worker = rs.worker.clone().unwrap_or_else(|| raw.worker.clone());
            let foreman = worker == raw.worker;
            let bad = |problem: String| BlueprintError::BadStageKey {
                stage: name.clone(),
                problem,
            };
            if let Some(a) = &rs.agent {
                if !STAGE_AGENTS.contains(&a.as_str()) {
                    return Err(bad(format!("unknown agent {a:?}")));
                }
            }
            let named_job = match &rs.does {
                None => None,
                Some(d) => Some(
                    ForemanJob::from_name(d).ok_or_else(|| bad(format!("unknown job {d:?}")))?,
                ),
            };
            if !foreman && rs.does.is_some() {
                return Err(bad("\"does\" is not allowed on an agent stage".to_string()));
            }
            if foreman {
                for (key, set) in [
                    ("agent", rs.agent.is_some()),
                    ("model", rs.model.is_some()),
                    ("effort", rs.effort.is_some()),
                    ("max_rounds", rs.max_rounds.is_some()),
                    ("split", rs.split.is_some()),
                    ("verifies", rs.verifies),
                ] {
                    if set {
                        return Err(bad(problem_not_on_foreman(key)));
                    }
                }
            }
            for (key, v) in [("model", &rs.model), ("effort", &rs.effort)] {
                if v.as_deref().is_some_and(|v| v.trim().is_empty()) {
                    return Err(bad(problem_empty_key(key)));
                }
                if v.as_deref().is_some_and(|v| !plain_model_value(v)) {
                    return Err(bad(problem_plain_key(key)));
                }
            }
            if rs.max_rounds == Some(0) {
                return Err(bad(problem_max_rounds()));
            }
            if let Some(target) = &rs.split {
                let target_is_agent = raw
                    .stages
                    .get(target)
                    .is_some_and(|t| t.worker.as_ref().unwrap_or(&raw.worker) != &raw.worker);
                let has_items = outputs.iter().any(|f| f.name == "items");
                if let Some(p) = split_problem(target, rs.approval, has_items, target_is_agent) {
                    return Err(bad(p));
                }
            }
            let does = foreman.then(|| named_job.unwrap_or(ForemanJob::Deliver));
            match does {
                Some(ForemanJob::WatchCi) => {
                    let whens: Vec<_> = to.iter().map(|r| r.when.as_deref()).collect();
                    if !(whens.len() == 2
                        && whens.contains(&Some("green"))
                        && whens.contains(&Some("red")))
                    {
                        return Err(bad(problem_watch_ci_routes()));
                    }
                }
                // Only when written: a pre-2b foreman stage without `does`
                // may already branch, and must keep loading.
                Some(job) if named_job.is_some() && !job_routes_ok(job, &to) => {
                    return Err(bad(problem_takes_one_route(job)));
                }
                _ => {}
            }
            stages.insert(
                name.clone(),
                Stage {
                    name: name.clone(),
                    worker,
                    approval: rs.approval,
                    inputs,
                    outputs,
                    prompt,
                    to,
                    about: rs
                        .about
                        .as_deref()
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .map(str::to_string),
                    agent: rs.agent.clone(),
                    model: rs.model.clone(),
                    effort: rs.effort.clone(),
                    max_rounds: rs.max_rounds,
                    does,
                    split: rs.split.clone(),
                    verifies: rs.verifies,
                },
            );
        }
        if let Some((first, second)) =
            two_verifiers(raw.stages.iter().map(|(n, s)| (n.as_str(), s.verifies)))
        {
            return Err(BlueprintError::BadStageKey {
                stage: second.to_string(),
                problem: problem_second_verifier(first),
            });
        }
        for (name, s) in &stages {
            if s.does != Some(ForemanJob::SyncBase) {
                continue;
            }
            let target = |t: &str| {
                stages
                    .get(t)
                    .map(|t| (t.worker != raw.worker, t.to.as_slice()))
            };
            if let Some(problem) = sync_base_routes_problem(name, &s.to, target) {
                return Err(BlueprintError::BadStageKey {
                    stage: name.clone(),
                    problem,
                });
            }
        }
        if let Some(name) = &raw.question_stage {
            let valid = raw.permissions == Permissions::Unattended && name != &raw.start.to
                && stages.get(name).is_some_and(|stage| {
                    stage.worker != raw.worker && !stage.verifies
                        && stage.to.len() == 1 && stage.to[0].stage == END
                        && stage.inputs.iter().any(|f| f.name == "question")
                        && stage.outputs.iter().any(|f| f.name == "answer")
                }) && stages.values().all(|stage| !stage.approval && stage.to.iter().all(|route| &route.stage != name));
            if !valid {
                return Err(BlueprintError::BadStageKey {
                    stage: name.clone(),
                    problem: "question_stage requires an unattended workflow without approval gates and a separate agent stage with a question input, an answer output and only an end route".into(),
                });
            }
        }
        Ok(Blueprint {
            name: raw.name,
            worker: raw.worker,
            start: raw.start.to,
            stages,
            permissions: raw.permissions,
            question_stage: raw.question_stage,
        })
    }

    /// The blueprint as one self-contained YAML file: every prompt inline,
    /// every stage's worker and approval explicit. `parse` reads it back to
    /// an equal blueprint.
    pub fn to_yaml(&self) -> String {
        self.render(false).0
    }

    /// The blueprint as a folder: the YAML plus one `stages/<stage>.md` per
    /// agent stage with a prompt, which the YAML references with `file:`.
    /// Foreman stages keep their prompts inline. `from_folder` reads it back
    /// to an equal blueprint.
    pub fn to_folder(&self) -> WorkflowFolder {
        let (yaml, prompts) = self.render(true);
        WorkflowFolder { yaml, prompts }
    }

    /// Read a folder written by `to_folder`.
    pub fn from_folder(folder: &WorkflowFolder) -> Result<Blueprint, BlueprintError> {
        Blueprint::parse(&folder.yaml, &|rel| {
            folder.prompts.get(rel).cloned().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "no such prompt file")
            })
        })
    }

    /// The canonical YAML, and (with `files`) the prompt files it points at.
    fn render(&self, files: bool) -> (String, BTreeMap<String, String>) {
        let mut prompts = BTreeMap::new();
        let stages = self
            .stages
            .iter()
            .map(|(name, s)| {
                let to =
                    s.to.iter()
                        .map(|r| RawRoute {
                            stage: r.stage.clone(),
                            when: r.when.clone(),
                        })
                        .collect();
                let raw = RawStage {
                    worker: Some(s.worker.clone()),
                    approval: s.approval,
                    inputs: fields_to_text(&s.inputs),
                    outputs: fields_to_text(&s.outputs),
                    prompt: Some(if files && !s.prompt.is_empty() && !self.is_foreman(s) {
                        let file = format!("stages/{name}.md");
                        prompts.insert(file.clone(), s.prompt.clone());
                        RawPrompt::File { file }
                    } else {
                        RawPrompt::Text(s.prompt.clone())
                    }),
                    to: Some(RawTo::Many(to)),
                    about: s.about.clone(),
                    agent: s.agent.clone(),
                    model: s.model.clone(),
                    effort: s.effort.clone(),
                    max_rounds: s.max_rounds,
                    does: s
                        .does
                        .filter(|j| *j != ForemanJob::Deliver)
                        .map(|j| j.as_str().to_string()),
                    split: s.split.clone(),
                    verifies: s.verifies,
                };
                (name.clone(), raw)
            })
            .collect();
        let file = RawFile {
            blueprint: RawBlueprint {
                name: self.name.clone(),
                worker: self.worker.clone(),
                start: RawStart {
                    to: self.start.clone(),
                },
                stages,
                permissions: self.permissions,
                question_stage: self.question_stage.clone(),
            },
        };
        let yaml = serde_yaml_ng::to_string(&file).expect("a blueprint always serializes");
        (yaml, prompts)
    }

    /// Load a blueprint file. `file:` prompts resolve against the
    /// blueprint's folder and may not escape it. Every file is read as
    /// [`crate::read_workflow_file`] reads it: a regular file only (never
    /// through a link, never blocking on a pipe or device), within the
    /// per-file and per-workflow size limits, and at most
    /// [`crate::MAX_PROMPT_FILES`] prompt files.
    pub fn load(path: &Path) -> Result<Blueprint, BlueprintError> {
        let mut budget = crate::MAX_WORKFLOW_BYTES;
        let yaml = crate::read_workflow_file(path, &mut budget)
            .map_err(|e| BlueprintError::Yaml(format!("{}: {e}", path.display())))?;
        let dir = blueprint_dir(path);
        let root = dir
            .canonicalize()
            .map_err(|e| BlueprintError::Yaml(format!("{}: {e}", dir.display())))?;
        let budget = std::cell::Cell::new(budget);
        let prompt_files = std::cell::Cell::new(0usize);
        Blueprint::parse(&yaml, &|rel| {
            prompt_files.set(prompt_files.get() + 1);
            crate::check_prompt_count(prompt_files.get())?;
            let file = root.join(rel);
            if !file.canonicalize()?.starts_with(&root) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "path is outside the blueprint folder",
                ));
            }
            let mut left = budget.get();
            let text = crate::read_workflow_file(&file, &mut left)?;
            budget.set(left);
            Ok(text)
        })
    }

    /// The blueprint shipped in the binary: Request to PR.
    pub fn builtin() -> Blueprint {
        Blueprint::parse(
            include_str!("../blueprints/default/blueprint.yaml"),
            &builtin_prompt,
        )
        .expect("built-in blueprint must parse")
    }

    /// The blueprints shipped in the binary, in the order they are offered.
    pub fn builtins() -> Vec<Blueprint> {
        let ready = Blueprint::parse(
            include_str!("../blueprints/ready-pr/blueprint.yaml"),
            &builtin_prompt,
        )
        .expect("built-in ready-pr blueprint must parse");
        let autonomous = Blueprint::parse(
            include_str!("../blueprints/autonomous/blueprint.yaml"),
            &builtin_prompt,
        )
        .expect("built-in autonomous blueprint must parse");
        let report = Blueprint::parse(
            include_str!("../blueprints/report/blueprint.yaml"),
            &builtin_prompt,
        )
        .expect("built-in report blueprint must parse");
        vec![Blueprint::builtin(), ready, autonomous, report]
    }

    /// The built-in blueprint with this name.
    pub fn builtin_named(name: &str) -> Option<Blueprint> {
        Blueprint::builtins().into_iter().find(|b| b.name == name)
    }

    pub fn stage(&self, name: &str) -> Option<&Stage> {
        self.stages.get(name)
    }

    /// The stage that catch-up stage `stage` hands a conflict to: its route
    /// with a `when`, the one [`crate::Run::foreman_done`] takes for the
    /// conflict outcome. `None` for any other stage, or a catch-up stage
    /// without the route (a copy made before it), whose conflicts are
    /// aborted and fail the run.
    pub fn conflict_route(&self, stage: &str) -> Option<&str> {
        let stage = self
            .stage(stage)
            .filter(|s| s.does == Some(ForemanJob::SyncBase))?;
        stage
            .to
            .iter()
            .find(|r| r.when.as_deref() == Some(CONFLICT))
            .or_else(|| stage.to.iter().find(|r| r.when.is_some()))
            .map(|r| r.stage.as_str())
    }

    /// The catch-up stage whose conflicts go to `stage`
    /// ([`Self::conflict_route`]), if any: `stage` then starts with a
    /// rebase stopped in the worktree.
    pub fn conflict_source(&self, stage: &str) -> Option<&str> {
        self.stages
            .keys()
            .map(String::as_str)
            .find(|s| self.conflict_route(s) == Some(stage))
    }

    /// The stage with `verifies: true`, if any.
    pub fn verify_stage(&self) -> Option<&str> {
        self.stages
            .iter()
            .find(|(_, s)| s.verifies)
            .map(|(name, _)| name.as_str())
    }

    /// True when the stage is run by the blueprint's own (foreman) worker.
    pub fn is_foreman(&self, stage: &Stage) -> bool {
        stage.worker == self.worker
    }

    /// Stage names breadth-first from `start` over `to` targets, in route
    /// order, each once, without `END`. The optional answer stage comes last.
    pub fn stage_order(&self) -> Vec<&str> {
        let mut order: Vec<&str> = Vec::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        queue.push_back(self.start.as_str());
        while let Some(name) = queue.pop_front() {
            if name == END || order.contains(&name) {
                continue;
            }
            let Some(stage) = self.stages.get(name) else {
                continue;
            };
            order.push(stage.name.as_str());
            for r in &stage.to {
                queue.push_back(r.stage.as_str());
            }
        }
        if let Some(stage) = self.question_stage.as_deref().and_then(|name| self.stage(name)) {
            if !order.contains(&stage.name.as_str()) {
                order.push(stage.name.as_str());
            }
        }
        order
    }
}

/// The prompt files built into the binary. The built-in workflows share the
/// default folder's triage, spec, plan, implement and verify prompts.
fn builtin_prompt(path: &str) -> std::io::Result<String> {
    let text = match path {
        "stages/triage.md" => include_str!("../blueprints/default/stages/triage.md"),
        "stages/spec.md" => include_str!("../blueprints/default/stages/spec.md"),
        "stages/plan.md" => include_str!("../blueprints/default/stages/plan.md"),
        "stages/implement.md" => include_str!("../blueprints/default/stages/implement.md"),
        "stages/verify.md" => include_str!("../blueprints/default/stages/verify.md"),
        "stages/self_review.md" => include_str!("../blueprints/ready-pr/stages/self_review.md"),
        "stages/code_review_fixes.md" => {
            include_str!("../blueprints/ready-pr/stages/code_review_fixes.md")
        }
        "stages/ci_fixes.md" => include_str!("../blueprints/ready-pr/stages/ci_fixes.md"),
        "stages/resolve_conflicts.md" => {
            include_str!("../blueprints/ready-pr/stages/resolve_conflicts.md")
        }
        "stages/answer_question.md" => include_str!("../blueprints/autonomous/stages/answer_question.md"),
        "stages/autonomous_triage.md" => include_str!("../blueprints/autonomous/stages/autonomous_triage.md"),
        "stages/autonomous_plan.md" => include_str!("../blueprints/autonomous/stages/autonomous_plan.md"),
        "stages/research.md" => include_str!("../blueprints/report/stages/research.md"),
        other => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no built-in prompt {other}"),
            ))
        }
    };
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blueprint_round_trips_through_json_even_when_it_would_not_load() {
        for bp in Blueprint::builtins() {
            let json = serde_json::to_string(&bp).unwrap();
            assert_eq!(serde_json::from_str::<Blueprint>(&json).unwrap(), bp);
        }
        // Mid-edit: no name, a stage with no route, one routing nowhere, a
        // start that is gone. JSON keeps it as it is; YAML would refuse it.
        let mut bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        bp.name = String::new();
        bp.start = "gone".into();
        bp.stages.get_mut("triage").unwrap().to.clear();
        bp.stages.get_mut("spec").unwrap().to.push(Route {
            stage: "ghost".into(),
            when: Some("never".into()),
        });
        bp.stages.get_mut("create_pr").unwrap().does = Some(ForemanJob::WatchCi);
        assert!(Blueprint::from_folder(&bp.to_folder()).is_err());
        let json = serde_json::to_string(&bp).unwrap();
        assert_eq!(serde_json::from_str::<Blueprint>(&json).unwrap(), bp);
    }

    #[test]
    fn json_without_a_stages_optional_keys_still_reads() {
        // As written before a key was added: each optional one left out.
        let bp = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut json = serde_json::to_value(&bp).unwrap();
        for stage in json["stages"].as_object_mut().unwrap().values_mut() {
            let stage = stage.as_object_mut().unwrap();
            for key in ["about", "agent", "model", "effort", "max_rounds", "does"] {
                assert!(stage.remove(key).is_some(), "{key}");
            }
            for route in stage["to"].as_array_mut().unwrap() {
                route.as_object_mut().unwrap().remove("when");
            }
        }
        let read: Blueprint = serde_json::from_value(json).unwrap();
        let triage = read.stage("triage").unwrap();
        assert_eq!((triage.about.as_deref(), triage.does), (None, None));
        assert!(read
            .stages
            .values()
            .all(|s| s.to.iter().all(|r| r.when.is_none())));
    }

    fn no_files(_: &str) -> std::io::Result<String> {
        Err(std::io::Error::new(std::io::ErrorKind::NotFound, "none"))
    }

    fn one_stage(extra: &str) -> String {
        format!("blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt: hi\n{extra}")
    }

    #[test]
    fn builtin_blueprint_parses_and_matches_the_default_shape() {
        let bp = Blueprint::builtin();
        assert_eq!(bp.name, "Request to PR");
        assert_eq!(bp.start, "triage");
        assert_eq!(
            bp.stage_order(),
            vec!["triage", "spec", "implement", "handoff", "plan", "verify"]
        );
        let triage = bp.stage("triage").unwrap();
        let targets: Vec<_> = triage.to.iter().map(|r| r.stage.as_str()).collect();
        assert_eq!(targets, vec!["spec", "implement", "handoff"]);
        assert!(bp.stage("spec").unwrap().approval);
        assert!(bp.is_foreman(bp.stage("handoff").unwrap()));
        assert!(!bp.is_foreman(triage));
        let names: Vec<_> = bp
            .stage("implement")
            .unwrap()
            .outputs
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, vec!["summary", "checks", "pr_title", "pr_body"]);
    }

    #[test]
    fn single_string_to_is_one_route_without_condition() {
        let bp = Blueprint::parse(&one_stage("      to: end\n"), &no_files).unwrap();
        assert_eq!(
            bp.stage("a").unwrap().to,
            vec![Route {
                stage: END.to_string(),
                when: None
            }]
        );
    }

    #[test]
    fn prose_fields_join_continuation_lines() {
        let yaml = one_stage(
            "      outputs: |-\n        goal: answer or change.\n          more detail\n        spec: why\n      to: end\n",
        );
        let bp = Blueprint::parse(&yaml, &no_files).unwrap();
        let out = &bp.stage("a").unwrap().outputs;
        assert_eq!(
            out,
            &vec![
                Field {
                    name: "goal".into(),
                    description: "answer or change. more detail".into()
                },
                Field {
                    name: "spec".into(),
                    description: "why".into()
                },
            ]
        );
    }

    #[test]
    fn prose_line_before_any_field_is_bad() {
        let yaml = one_stage("      inputs: |-\n        Not A Field\n      to: end\n");
        assert_eq!(
            Blueprint::parse(&yaml, &no_files),
            Err(BlueprintError::BadField {
                stage: "a".into(),
                line: "Not A Field".into()
            })
        );
    }

    #[test]
    fn stage_without_route_is_rejected() {
        assert_eq!(
            Blueprint::parse(&one_stage(""), &no_files),
            Err(BlueprintError::NoRoute("a".into()))
        );
    }

    #[test]
    fn unknown_target_is_rejected() {
        assert_eq!(
            Blueprint::parse(&one_stage("      to: nowhere\n"), &no_files),
            Err(BlueprintError::UnknownTarget {
                stage: "a".into(),
                target: "nowhere".into()
            })
        );
    }

    #[test]
    fn unknown_start_is_rejected() {
        let yaml = one_stage("      to: end\n").replace("to: a", "to: zzz");
        assert_eq!(
            Blueprint::parse(&yaml, &no_files),
            Err(BlueprintError::UnknownStart("zzz".into()))
        );
    }

    #[test]
    fn misspelled_stage_key_is_rejected() {
        let yaml = one_stage("      aproval: true\n      to: end\n");
        assert!(matches!(
            Blueprint::parse(&yaml, &no_files),
            Err(BlueprintError::Yaml(_))
        ));
    }

    #[test]
    fn prompt_file_outside_blueprint_dir_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let bp_dir = dir.path().join("bp");
        std::fs::create_dir(&bp_dir).unwrap();
        std::fs::write(dir.path().join("secret.md"), "secret").unwrap();
        let yaml = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: ../secret.md\n      to: end\n";
        std::fs::write(bp_dir.join("blueprint.yaml"), yaml).unwrap();
        assert!(matches!(
            Blueprint::load(&bp_dir.join("blueprint.yaml")),
            Err(BlueprintError::Prompt { .. })
        ));
    }

    #[test]
    fn bare_filename_resolves_to_current_dir() {
        assert_eq!(blueprint_dir(Path::new("blueprint.yaml")), Path::new("."));
        assert_eq!(blueprint_dir(Path::new("a/blueprint.yaml")), Path::new("a"));
        assert!(Path::new(".").canonicalize().is_ok());
    }

    fn parse_one_stage(name: &str) -> Result<Blueprint, BlueprintError> {
        let yaml = format!(
            "blueprint:\n  start:\n    to: {name:?}\n  stages:\n    {name:?}:\n      prompt: hi\n      to: end\n"
        );
        Blueprint::parse(&yaml, &no_files)
    }

    #[test]
    fn builtins_are_listed_in_order() {
        let names: Vec<String> = Blueprint::builtins().into_iter().map(|b| b.name).collect();
        assert_eq!(
            names,
            [
                "Request to PR",
                "Request to Ready PR",
                "Autonomous Request to PR",
                "Report",
            ]
        );
        assert_eq!(Blueprint::builtin().name, "Request to PR");
        assert!(Blueprint::builtin_named("Request to Ready PR").is_some());
        assert!(Blueprint::builtin_named("Report").is_some());
        assert!(Blueprint::builtin_named("nope").is_none());
    }

    #[test]
    fn report_builtin_uses_write_report_job() {
        let bp = Blueprint::builtin_named("Report").unwrap();
        let research = bp.stage("research").unwrap();
        assert!(!bp.is_foreman(research));
        let save = bp.stage("save_report").unwrap();
        assert!(bp.is_foreman(save));
        assert_eq!(save.does, Some(ForemanJob::WriteReport));
        assert_eq!(ForemanJob::WriteReport.as_str(), "write_report");
        assert!(ForemanJob::WriteReport.outcomes().is_empty());
        assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
    }

    fn ready_pr() -> Blueprint {
        Blueprint::builtin_named("Request to Ready PR").unwrap()
    }

    #[test]
    fn ready_pr_has_the_owners_stage_order() {
        let bp = ready_pr();
        assert_eq!(
            bp.stage_order(),
            [
                "triage",
                "spec",
                "implement",
                "handoff",
                "plan",
                "self_review",
                "code_review_fixes",
                "verify",
                "sync_base",
                "create_pr",
                "resolve_conflicts",
                "monitor_ci",
                "ci_fixes"
            ]
        );
        assert_eq!(bp.stages.len(), 13);
    }

    #[test]
    fn ready_pr_caps_and_agents() {
        let bp = ready_pr();
        let review = bp.stage("self_review").unwrap();
        assert_eq!(review.agent.as_deref(), Some("other"));
        assert_eq!(review.effort.as_deref(), Some("high"));
        assert_eq!(bp.stage("code_review_fixes").unwrap().max_rounds, Some(2));
        assert_eq!(bp.stage("ci_fixes").unwrap().max_rounds, Some(3));
        assert_eq!(
            bp.stage("create_pr").unwrap().does,
            Some(ForemanJob::OpenPr)
        );
        assert_eq!(
            bp.stage("monitor_ci").unwrap().does,
            Some(ForemanJob::WatchCi)
        );
        assert_eq!(bp.stage("handoff").unwrap().does, Some(ForemanJob::Deliver));
    }

    #[test]
    fn ready_pr_round_trips_through_to_yaml() {
        let bp = ready_pr();
        let back = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap();
        assert_eq!(back, bp);
    }

    #[test]
    fn ready_pr_stages_say_what_they_do() {
        let bp = ready_pr();
        for name in bp.stage_order() {
            assert!(bp.stage(name).unwrap().about.is_some(), "{name}");
        }
    }

    #[test]
    fn builtin_stages_say_what_they_do() {
        let bp = Blueprint::builtin();
        assert!(bp
            .stage("spec")
            .unwrap()
            .about
            .as_deref()
            .unwrap()
            .starts_with("Writes a short spec"));
        for name in ["triage", "implement", "handoff"] {
            assert!(bp.stage(name).unwrap().about.is_some(), "{name}");
        }
    }

    #[test]
    fn about_round_trips_through_to_yaml_and_blank_is_none() {
        let bp = Blueprint::parse(
            &one_stage("      about: Does a thing.\n      to: end\n"),
            &no_files,
        )
        .unwrap();
        assert_eq!(
            bp.stage("a").unwrap().about.as_deref(),
            Some("Does a thing.")
        );
        let back = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap();
        assert_eq!(back, bp);
        let blank = Blueprint::parse(
            &one_stage("      about: \"  \"\n      to: end\n"),
            &no_files,
        )
        .unwrap();
        assert_eq!(blank.stage("a").unwrap().about, None);
        let none = Blueprint::parse(&one_stage("      to: end\n"), &no_files).unwrap();
        assert!(!none.to_yaml().contains("about"));
    }

    #[test]
    fn a_misspelled_about_is_rejected() {
        let yaml = one_stage("      abuot: Does a thing.\n      to: end\n");
        assert!(Blueprint::parse(&yaml, &no_files).is_err());
    }

    #[test]
    fn builtin_round_trips_through_to_yaml() {
        let bp = Blueprint::builtin();
        let back = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap();
        assert_eq!(back, bp);
    }

    #[test]
    fn file_prompts_are_inlined_by_to_yaml() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("stages")).unwrap();
        std::fs::write(dir.path().join("stages/build.md"), "do:\n  the thing\n").unwrap();
        let yaml = "blueprint:\n  start:\n    to: build\n  stages:\n    build:\n      inputs: |-\n        goal: what\n      prompt:\n        file: stages/build.md\n      to:\n        - { stage: end, when: done }\n";
        std::fs::write(dir.path().join("blueprint.yaml"), yaml).unwrap();
        let bp = Blueprint::load(&dir.path().join("blueprint.yaml")).unwrap();
        let out = bp.to_yaml();
        assert!(!out.contains("file:"));
        assert_eq!(Blueprint::parse(&out, &|_| unreachable!()).unwrap(), bp);
    }

    #[test]
    fn stage_names_must_be_plain() {
        for bad in ["../x", "a b", "end", ""] {
            assert!(
                matches!(parse_one_stage(bad), Err(BlueprintError::BadStageName(_))),
                "{bad}"
            );
        }
        assert!(parse_one_stage("build-2_x").is_ok());
    }

    #[test]
    fn load_reads_prompt_files_next_to_the_blueprint() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("stages")).unwrap();
        std::fs::write(dir.path().join("stages/a.md"), "do the thing").unwrap();
        let yaml = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: stages/a.md\n      to: end\n";
        std::fs::write(dir.path().join("blueprint.yaml"), yaml).unwrap();
        let bp = Blueprint::load(&dir.path().join("blueprint.yaml")).unwrap();
        assert_eq!(bp.stage("a").unwrap().prompt, "do the thing");
        assert_eq!(bp.name, "custom");
        assert_eq!(bp.worker, "foreman");
    }

    /// `Blueprint::load(path)` on another thread: `None` when it has not
    /// returned in 5 s (it blocked).
    fn load_in_time(path: &Path) -> Option<Result<Blueprint, String>> {
        let path = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Blueprint::load(&path).map_err(|e| e.to_string()));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).ok()
    }

    #[cfg(unix)]
    fn mkfifo(path: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path for the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn load_refuses_a_fifo_without_blocking() {
        // A FIFO for blueprint.yaml.
        let dir = tempfile::tempdir().unwrap();
        let yaml = dir.path().join("blueprint.yaml");
        mkfifo(&yaml);
        let err = load_in_time(&yaml).expect("the load blocked on a FIFO").unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
        // A FIFO for a stage's prompt file.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("stages")).unwrap();
        mkfifo(&dir.path().join("stages/a.md"));
        let yaml = dir.path().join("blueprint.yaml");
        std::fs::write(&yaml, "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: stages/a.md\n      to: end\n").unwrap();
        let err = load_in_time(&yaml).expect("the load blocked on a FIFO").unwrap_err();
        assert!(err.contains("a.md is not a regular file"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn load_refuses_a_linked_prompt_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("stages")).unwrap();
        std::fs::write(dir.path().join("stages/real.md"), "do it").unwrap();
        std::os::unix::fs::symlink("real.md", dir.path().join("stages/a.md")).unwrap();
        let yaml = dir.path().join("blueprint.yaml");
        std::fs::write(&yaml, "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: stages/a.md\n      to: end\n").unwrap();
        let err = Blueprint::load(&yaml).unwrap_err().to_string();
        assert!(err.contains("a.md is not a regular file"), "{err}");
    }

    #[test]
    fn load_refuses_an_oversized_workflow() {
        let one = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      prompt:\n        file: stages/a.md\n      to: end\n";
        // A blueprint.yaml over 256 KB.
        let dir = tempfile::tempdir().unwrap();
        let yaml = dir.path().join("blueprint.yaml");
        std::fs::write(&yaml, format!("{one}#{}\n", "x".repeat(256 * 1024))).unwrap();
        let err = load_in_time(&yaml).unwrap().unwrap_err();
        assert!(err.contains("blueprint.yaml is over 256 KB"), "{err}");
        // A prompt file over 256 KB.
        std::fs::create_dir(dir.path().join("stages")).unwrap();
        std::fs::write(&yaml, one).unwrap();
        std::fs::write(dir.path().join("stages/a.md"), "x".repeat(256 * 1024 + 1)).unwrap();
        let err = load_in_time(&yaml).unwrap().unwrap_err();
        assert!(err.contains("a.md is over 256 KB"), "{err}");
        // Each under the cap, over 2 MB in all.
        let mut stages = String::new();
        for i in 0..9 {
            let to = if i == 8 { "end".to_string() } else { format!("s{}", i + 1) };
            stages.push_str(&format!(
                "    s{i}:\n      prompt:\n        file: stages/p{i}.md\n      to: {to}\n"
            ));
            std::fs::write(dir.path().join(format!("stages/p{i}.md")), "y".repeat(250 * 1024)).unwrap();
        }
        std::fs::write(&yaml, format!("blueprint:\n  start:\n    to: s0\n  stages:\n{stages}")).unwrap();
        let err = load_in_time(&yaml).unwrap().unwrap_err();
        assert!(err.contains("over 2 MB in all"), "{err}");
        // Too many prompt files, each tiny.
        let mut stages = String::new();
        for i in 0..=crate::MAX_PROMPT_FILES {
            stages.push_str(&format!(
                "    n{i}:\n      prompt:\n        file: stages/a.md\n      to: end\n"
            ));
        }
        std::fs::write(dir.path().join("stages/a.md"), "z").unwrap();
        std::fs::write(&yaml, format!("blueprint:\n  start:\n    to: n0\n  stages:\n{stages}")).unwrap();
        let err = load_in_time(&yaml).unwrap().unwrap_err();
        assert!(err.contains("more than 200 prompt files"), "{err}");
    }

    #[test]
    fn a_foreman_stage_without_does_is_deliver() {
        let bp = Blueprint::builtin();
        let handoff = bp.stage("handoff").unwrap();
        assert_eq!(handoff.does, Some(ForemanJob::Deliver));
        let triage = bp.stage("triage").unwrap();
        assert_eq!(triage.does, None);
        assert_eq!(triage.agent, None);
    }

    #[test]
    fn agent_model_effort_and_max_rounds_are_read() {
        let yaml = one_stage(
            "      worker: builder\n      agent: codex\n      model: gpt-5\n      effort: high\n      max_rounds: 2\n      to: end\n",
        );
        let bp = Blueprint::parse(&yaml, &no_files).unwrap();
        let a = bp.stage("a").unwrap();
        assert_eq!(a.agent.as_deref(), Some("codex"));
        assert_eq!(a.model.as_deref(), Some("gpt-5"));
        assert_eq!(a.effort.as_deref(), Some("high"));
        assert_eq!(a.max_rounds, Some(2));
        assert_eq!(a.does, None);
    }

    #[test]
    fn every_stage_agent_name_is_read() {
        let named = ["claude-code", "codex", "pi", "antigravity", "muse", "opencode", "kimi", "other"];
        for agent in named {
            let yaml = one_stage(&format!("      worker: builder\n      agent: {agent}\n      to: end\n"));
            let bp = Blueprint::parse(&yaml, &no_files).unwrap();
            assert_eq!(bp.stage("a").unwrap().agent.as_deref(), Some(agent));
        }
        // Grok is not a factory agent.
        assert_eq!(
            bad_key("      worker: builder\n      agent: grok\n      to: end\n"),
            "unknown agent \"grok\""
        );
    }

    fn bad_key(extra: &str) -> String {
        match Blueprint::parse(&one_stage(extra), &no_files) {
            Err(BlueprintError::BadStageKey { stage, problem }) => {
                assert_eq!(stage, "a");
                problem
            }
            other => panic!("expected BadStageKey, got {other:?}"),
        }
    }

    #[test]
    fn bad_stage_keys_are_rejected() {
        assert_eq!(
            bad_key("      worker: builder\n      agent: gemini\n      to: end\n"),
            "unknown agent \"gemini\""
        );
        assert_eq!(
            bad_key("      does: ship\n      to: end\n"),
            "unknown job \"ship\""
        );
        assert_eq!(
            bad_key("      worker: builder\n      does: deliver\n      to: end\n"),
            "\"does\" is not allowed on an agent stage"
        );
        for key in ["agent: codex", "model: m", "effort: high", "max_rounds: 2"] {
            let name = key.split(':').next().unwrap();
            assert_eq!(
                bad_key(&format!("      {key}\n      to: end\n")),
                format!("\"{name}\" is not allowed on a foreman stage")
            );
        }
        assert_eq!(
            bad_key("      does: watch_ci\n      to: end\n"),
            "watch_ci needs one \"green\" and one \"red\" route"
        );
        assert_eq!(
            bad_key(
                "      does: watch_ci\n      to:\n        - { stage: end, when: green }\n        - { stage: end, when: green }\n"
            ),
            "watch_ci needs one \"green\" and one \"red\" route"
        );
        assert_eq!(
            bad_key(
                "      does: open_pr\n      to:\n        - { stage: end }\n        - { stage: a }\n"
            ),
            "open_pr takes one route"
        );
        assert_eq!(
            bad_key(
                "      does: deliver\n      to:\n        - { stage: end }\n        - { stage: a }\n"
            ),
            "deliver takes one route"
        );
        assert_eq!(
            bad_key("      worker: builder\n      max_rounds: 0\n      to: end\n"),
            "max_rounds must be at least 1"
        );
        assert_eq!(
            BlueprintError::BadStageKey {
                stage: "a".into(),
                problem: "p".into()
            }
            .to_string(),
            "stage \"a\": p"
        );
    }

    #[test]
    fn model_and_effort_take_only_plain_characters() {
        for key in ["model", "effort"] {
            for v in [
                "gpt-5", "gpt-5.1", "o3_mini", "claude-opus-4:latest", "high", "X1", "x/y", "opus[1m]",
                "claude-sonnet-4-5@20250929",
            ] {
                let yaml = one_stage(&format!("      worker: builder\n      {key}: \"{v}\"\n      to: end\n"));
                assert!(Blueprint::parse(&yaml, &no_files).is_ok(), "{key}: {v}");
            }
            for v in [
                "gpt 5", "a\\\"b", "-x", "--model", "-[1m]", "a,b", "a=b", "é", "a\\nb", "$x", "a'b", "m*", "a?b",
                "{a}", "a;b", "a(b)",
            ] {
                assert_eq!(
                    bad_key(&format!("      worker: builder\n      {key}: \"{v}\"\n      to: end\n")),
                    format!("\"{key}\" may use only letters, digits and . _ : - / [ ] @ and must not start with -"),
                    "{key}: {v}"
                );
            }
        }
    }

    #[test]
    fn empty_model_and_effort_are_rejected() {
        for key in ["model", "effort"] {
            for v in ["\"\"", "\"  \""] {
                assert_eq!(
                    bad_key(&format!(
                        "      worker: builder\n      {key}: {v}\n      to: end\n"
                    )),
                    format!("\"{key}\" must not be empty")
                );
            }
        }
    }

    #[test]
    fn an_old_foreman_stage_with_several_routes_still_loads() {
        let yaml = one_stage(
            "      to:\n        - { stage: end, when: x }\n        - { stage: a, when: y }\n",
        );
        let bp = Blueprint::parse(&yaml, &no_files).unwrap();
        assert_eq!(bp.stage("a").unwrap().does, Some(ForemanJob::Deliver));
    }

    #[test]
    fn foreman_job_names_and_outcomes() {
        assert_eq!(ForemanJob::OpenPr.as_str(), "open_pr");
        assert_eq!(ForemanJob::WatchCi.as_str(), "watch_ci");
        assert_eq!(ForemanJob::Deliver.as_str(), "deliver");
        assert_eq!(ForemanJob::WatchCi.outcomes(), &["green", "red"]);
        assert!(ForemanJob::Deliver.outcomes().is_empty());
        assert!(ForemanJob::OpenPr.outcomes().is_empty());
    }

    #[test]
    fn new_keys_round_trip_through_to_yaml() {
        let yaml = "blueprint:
  start:
    to: build
  stages:
    build:
      worker: builder
      agent: other
      model: gpt-5
      effort: high
      max_rounds: 3
      prompt: hi
      to: pr
    pr:
      does: open_pr
      to: watch
    watch:
      does: watch_ci
      to:
        - { stage: handoff, when: green }
        - { stage: build, when: red }
    handoff:
      does: deliver
      to: end
";
        let bp = Blueprint::parse(yaml, &no_files).unwrap();
        assert_eq!(bp.stage("pr").unwrap().does, Some(ForemanJob::OpenPr));
        assert_eq!(bp.stage("build").unwrap().max_rounds, Some(3));
        let out = bp.to_yaml();
        assert!(!out.contains("does: deliver"));
        assert_eq!(Blueprint::parse(&out, &no_files).unwrap(), bp);
    }

    #[test]
    fn builtins_round_trip_through_folders() {
        for b in Blueprint::builtins() {
            let folder = b.to_folder();
            assert_eq!(Blueprint::from_folder(&folder).unwrap(), b, "{}", b.name);
        }
    }

    #[test]
    fn agent_prompts_become_files_and_app_prompts_stay_inline() {
        let b = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let folder = b.to_folder();
        let want: std::collections::BTreeSet<String> = b
            .stages
            .values()
            .filter(|s| !b.is_foreman(s) && !s.prompt.is_empty())
            .map(|s| format!("stages/{}.md", s.name))
            .collect();
        let got: std::collections::BTreeSet<String> = folder.prompts.keys().cloned().collect();
        assert_eq!(got, want);
        assert!(!want.is_empty());
        assert!(folder.yaml.contains("file: stages/self_review.md"));
        for s in b.stages.values().filter(|s| b.is_foreman(s)) {
            assert!(!folder.yaml.contains(&format!("file: stages/{}.md", s.name)));
        }
    }

    #[test]
    fn a_missing_prompt_file_is_a_prompt_error() {
        let b = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let mut folder = b.to_folder();
        folder.prompts.remove("stages/self_review.md");
        assert!(matches!(
            Blueprint::from_folder(&folder),
            Err(BlueprintError::Prompt { .. })
        ));
    }

    #[test]
    fn arbitrary_prompt_text_round_trips_through_a_folder() {
        let mut b = Blueprint::builtin_named("Request to Ready PR").unwrap();
        let agents: Vec<String> = b
            .stages
            .values()
            .filter(|s| !b.is_foreman(s))
            .map(|s| s.name.clone())
            .collect();
        assert!(agents.len() >= 3);
        let texts = [
            "",
            "\n  first\n\n  last  \n\n",
            "h\u{e9}llo \u{4e16}\u{754c} \u{1f980}\nkey: value\n- item",
        ];
        for (name, text) in agents.iter().zip(texts) {
            b.stages.get_mut(name).unwrap().prompt = text.to_string();
        }
        let folder = b.to_folder();
        assert!(!folder
            .prompts
            .contains_key(&format!("stages/{}.md", agents[0])));
        assert_eq!(Blueprint::from_folder(&folder).unwrap(), b);
    }

    fn split_yaml(plan_extra: &str, build_worker: &str) -> String {
        format!(
            "blueprint:
  start:
    to: plan
  stages:
    plan:
      worker: planner
      prompt: hi
{plan_extra}      to: build
    build:
      worker: {build_worker}
      prompt: hi
      to: end
"
        )
    }

    fn split_problem_of(plan_extra: &str, build_worker: &str) -> String {
        match Blueprint::parse(&split_yaml(plan_extra, build_worker), &no_files) {
            Err(BlueprintError::BadStageKey { stage, problem }) => {
                assert_eq!(stage, "plan");
                problem
            }
            other => panic!("expected BadStageKey, got {other:?}"),
        }
    }

    #[test]
    fn split_is_read_and_validated() {
        let ok = "      approval: true\n      outputs: |-\n        items: the pieces\n      split: build\n";
        let bp = Blueprint::parse(&split_yaml(ok, "builder"), &no_files).unwrap();
        assert_eq!(bp.stage("plan").unwrap().split.as_deref(), Some("build"));
        assert_eq!(bp.stage("build").unwrap().split, None);
        // Round-trips through both writers; unset stays out of the YAML.
        assert_eq!(Blueprint::parse(&bp.to_yaml(), &no_files).unwrap(), bp);
        assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
        assert_eq!(bp.to_yaml().matches("split:").count(), 1);
        // Old JSON without the key still reads.
        let mut json = serde_json::to_value(bp.stage("plan").unwrap()).unwrap();
        json.as_object_mut().unwrap().remove("split");
        let old: Stage = serde_json::from_value(json).unwrap();
        assert_eq!(old.split, None);

        assert_eq!(
            split_problem_of(
                "      outputs: |-\n        items: x\n      split: build\n",
                "builder"
            ),
            "split needs approval: true"
        );
        assert_eq!(
            split_problem_of("      approval: true\n      split: build\n", "builder"),
            "split needs an \"items\" output"
        );
        assert_eq!(
            split_problem_of(ok, "foreman"),
            "split target ‘build’ is not an agent stage"
        );
        assert_eq!(
            split_problem_of(&ok.replace("split: build", "split: nope"), "builder"),
            "split target ‘nope’ is not an agent stage"
        );
        // Never on an app stage.
        let foreman = one_stage("      split: a\n      to: end\n");
        assert!(matches!(
            Blueprint::parse(&foreman, &no_files),
            Err(BlueprintError::BadStageKey { .. })
        ));
    }

    #[test]
    fn sync_base_job_round_trips() {
        let yaml =
            one_stage("      does: sync_base\n      to: end\n").replace("      prompt: hi\n", "");
        let bp = Blueprint::parse(&yaml, &no_files).unwrap();
        assert_eq!(bp.stage("a").unwrap().does, Some(ForemanJob::SyncBase));
        assert_eq!(ForemanJob::SyncBase.as_str(), "sync_base");
        assert!(ForemanJob::SyncBase.outcomes().is_empty());
        let out = bp.to_yaml();
        assert!(out.contains("does: sync_base"));
        assert_eq!(Blueprint::parse(&out, &no_files).unwrap(), bp);
        assert_eq!(bad_key("      does: sync_base\n      to:\n        - { stage: end }\n        - { stage: a }\n"), "sync_base takes one route");
    }

    #[test]
    fn permissions_default_to_guarded() {
        assert_eq!(Permissions::default(), Permissions::Guarded);
        assert_eq!(Blueprint::builtin().permissions, Permissions::Guarded);
        for bp in Blueprint::builtins().into_iter().filter(|bp| bp.question_stage.is_none()) {
            assert_eq!(bp.permissions, Permissions::Guarded);
            // Guarded is not written, so old files and hashes are unchanged.
            assert!(!bp.to_yaml().contains("permissions"));
        }
        let old = one_stage("      does: deliver\n      to: end\n");
        assert_eq!(
            Blueprint::parse(&old, &no_files).unwrap().permissions,
            Permissions::Guarded
        );
    }

    #[test]
    fn permissions_round_trip() {
        assert_eq!(
            serde_json::to_string(&Permissions::Unattended).unwrap(),
            "\"unattended\""
        );
        assert_eq!(
            serde_json::from_str::<Permissions>("\"guarded\"").unwrap(),
            Permissions::Guarded
        );
        let mut bp = ready_pr();
        bp.permissions = Permissions::Unattended;
        let yaml = bp.to_yaml();
        assert!(yaml.contains("permissions: unattended"));
        assert_eq!(Blueprint::parse(&yaml, &no_files).unwrap(), bp);
        assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
        let json = serde_json::to_string(&bp).unwrap();
        assert_eq!(serde_json::from_str::<Blueprint>(&json).unwrap(), bp);
        // Folder prompts keep the new stage's prompt file.
        assert!(bp
            .to_folder()
            .prompts
            .contains_key("stages/resolve_conflicts.md"));
    }

    #[test]
    fn ready_pr_routes_a_conflict_to_resolve_conflicts_and_back() {
        let bp = ready_pr();
        let sync = bp.stage("sync_base").unwrap();
        assert_eq!(sync.to[0].stage, "create_pr");
        assert_eq!(sync.to[0].when, None);
        assert_eq!(sync.to[1].stage, "resolve_conflicts");
        assert_eq!(
            sync.to[1].when.as_deref(),
            Some("The rebase stopped on a conflict.")
        );
        assert_eq!(ForemanJob::SyncBase.optional_outcomes(), &[CONFLICT]);
        assert!(ForemanJob::SyncBase.outcomes().is_empty());
        let fix = bp.stage("resolve_conflicts").unwrap();
        assert!(!bp.is_foreman(fix));
        assert_eq!(fix.max_rounds, Some(2));
        assert!(!fix.approval);
        assert_eq!(fix.agent, None);
        assert_eq!(
            routes_of(&bp, "resolve_conflicts"),
            [("sync_base".to_string(), None)]
        );
        // Nothing else leads into it.
        let into: Vec<&str> = bp
            .stages
            .values()
            .filter(|s| s.to.iter().any(|r| r.stage == "resolve_conflicts"))
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(into, ["sync_base"]);
        let prompt = &fix.prompt;
        let at = |needle: &str| prompt.find(needle).unwrap_or_else(|| panic!("{needle}"));
        assert!(at("keeping both sides") < at("checks"));
        assert!(at("checks") < at("git rebase --continue"));
        assert!(at("git rebase --continue") < at("Never push"));
        assert!(at("Never push") < at("git rebase --abort"));
        assert!(at("git rebase --abort") < at("write the result"));
        // A second conditional route, or two plain ones, is refused.
        let two = "      does: sync_base\n      to:\n        - { stage: end }\n        - { stage: end, when: x }\n        - { stage: end, when: y }\n";
        assert_eq!(bad_key(two), "sync_base takes one route");
        // A conditional route alone is refused: it needs a plain one.
        let alone = "      does: sync_base\n      to:\n        - { stage: end, when: x }\n";
        assert_eq!(bad_key(alone), "sync_base needs a route without a \"when\"");
        // The conflict route goes to an agent stage that only goes back.
        let to_end = "      does: sync_base\n      to:\n        - { stage: end }\n        - { stage: end, when: x }\n";
        assert_eq!(
            bad_key(to_end),
            "the conflict route goes to \u{2018}end\u{2019}, which must be an agent stage whose only route is back to \u{2018}a\u{2019}"
        );
        let conflict_stage = |routes: &str| {
            format!(
                "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      does: sync_base\n      to:\n        - {{ stage: end }}\n        - {{ stage: fix, when: x }}\n    fix:\n      worker: builder\n      prompt: hi\n      to: {routes}\n"
            )
        };
        assert!(Blueprint::parse(&conflict_stage("a"), &no_files).is_ok());
        let problem = |yaml: &str| match Blueprint::parse(yaml, &no_files) {
            Err(BlueprintError::BadStageKey { stage, problem }) => (stage, problem),
            other => panic!("{other:?}"),
        };
        let away = "the conflict route goes to \u{2018}fix\u{2019}, which must be an agent stage whose only route is back to \u{2018}a\u{2019}";
        assert_eq!(
            problem(&conflict_stage("end")),
            ("a".to_string(), away.to_string())
        );
        assert_eq!(
            problem(&conflict_stage("[a, end]").replace(
                "to: [a, end]",
                "to:\n        - { stage: a }\n        - { stage: end }"
            )),
            ("a".to_string(), away.to_string())
        );
        // A foreman stage there is refused too.
        let foreman = conflict_stage("a").replace("      worker: builder\n      prompt: hi\n", "");
        assert_eq!(problem(&foreman), ("a".to_string(), away.to_string()));
    }

    #[test]
    fn request_to_pr_is_unchanged() {
        let bp = Blueprint::builtin();
        assert_eq!(bp.name, "Request to PR");
        assert!(bp.stage("sync_base").is_none());
        assert!(bp.stage("resolve_conflicts").is_none());
        assert_eq!(bp.permissions, Permissions::Guarded);
        assert!(!bp.to_yaml().contains("permissions"));
        assert!(!bp.to_yaml().contains("conflict"));
    }

    #[test]
    fn old_runs_and_workflows_load_unchanged() {
        // A copy of Request to Ready PR saved before this change: one route
        // from sync_base, no resolve_conflicts, no permissions.
        let mut bp = ready_pr();
        bp.stages.remove("resolve_conflicts");
        bp.stages.get_mut("sync_base").unwrap().to.truncate(1);
        let back = Blueprint::parse(&bp.to_yaml(), &no_files).unwrap();
        assert_eq!(back, bp);
        assert_eq!(back.permissions, Permissions::Guarded);
        assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
        // JSON of a blueprint with no `permissions` key reads as guarded.
        let mut json: serde_json::Value = serde_json::to_value(&bp).unwrap();
        json.as_object_mut().unwrap().remove("permissions");
        assert_eq!(serde_json::from_value::<Blueprint>(json).unwrap(), bp);
        // A copy saved before verify: no verify stage, no `verifies` key.
        let mut bp = ready_pr();
        bp.stages.remove("verify");
        bp.stages.get_mut("self_review").unwrap().to[1].stage = "sync_base".into();
        let yaml = bp.to_yaml();
        assert!(!yaml.contains("verifies:"));
        let back = Blueprint::parse(&yaml, &no_files).unwrap();
        assert_eq!(back, bp);
        assert_eq!(back.verify_stage(), None);
        let mut json: serde_json::Value = serde_json::to_value(&bp).unwrap();
        for stage in json["stages"].as_object_mut().unwrap().values_mut() {
            stage.as_object_mut().unwrap().remove("verifies");
        }
        assert_eq!(serde_json::from_value::<Blueprint>(json).unwrap(), bp);
    }

    #[test]
    fn verify_stage_is_in_all_builtins() {
        let names = |fields: &[Field]| fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        for bp in Blueprint::builtins() {
            if bp.name == "Report" {
                assert_eq!(bp.verify_stage(), None);
                continue;
            }
            let ready = bp.name == "Request to Ready PR";
            assert_eq!(bp.verify_stage(), Some("verify"), "{}", bp.name);
            let v = bp.stage("verify").unwrap();
            assert!(v.verifies && !bp.is_foreman(v));
            assert_eq!(v.max_rounds, Some(3));
            assert_eq!(v.effort.as_deref(), Some("high"));
            assert_eq!(v.agent.as_deref(), bp.question_stage.is_some().then_some("claude-code"));
            assert!(v.about.is_some());
            assert_eq!(
                names(&v.outputs),
                [
                    "ui_change",
                    "works",
                    "proof",
                    "problems",
                    "risk",
                    "risk_report",
                    "gotchas"
                ]
            );
            let mut inputs = vec!["request", "triage", "spec", "plan", "implement"];
            if ready {
                inputs.extend(["self_review", "code_review_fixes"]);
            }
            inputs.push("skills");
            assert_eq!(names(&v.inputs), inputs, "{}", bp.name);
            let skills = v.inputs.iter().find(|f| f.name == "skills").unwrap();
            assert_eq!(
                skills.description,
                "the verification and merge-risk skill paths and the port to use (set by openOrchestra)."
            );
            for line in [
                ".harness/proof/",
                "Do not commit, and do not push.",
                "Stop everything you started",
                "Leave `git status` exactly as you found it",
                "Never capture secrets",
                "its own Markdown output format, in `risk_report`",
            ] {
                assert!(v.prompt.contains(line), "{line}");
            }
            // Only one stage of a built-in verifies.
            assert_eq!(bp.stages.values().filter(|s| s.verifies).count(), 1);
        }
        let bp = Blueprint::builtin();
        assert_eq!(routes_of(&bp, "implement"), [("verify".into(), None)]);
        assert_eq!(routes_of(&bp, "verify"), [("handoff".into(), None)]);
        let bp = ready_pr();
        let verify = routes_of(&bp, "verify");
        assert_eq!(
            verify[0],
            (
                "code_review_fixes".into(),
                Some("The app does not do what the change should.".into())
            )
        );
        assert_eq!(verify[1].0, "sync_base");
        let fixes = bp.stage("code_review_fixes").unwrap();
        let input = fixes.inputs.iter().find(|f| f.name == "verify").unwrap();
        assert_eq!(
            input.description,
            "the latest verify outputs, when it found the app broken."
        );
        assert!(fixes.prompt.contains("`problems`"));
    }

    #[test]
    fn verifies_round_trips_and_validates() {
        let yaml = one_stage("      worker: builder\n      verifies: true\n      to: end\n");
        let bp = Blueprint::parse(&yaml, &no_files).unwrap();
        assert!(bp.stage("a").unwrap().verifies);
        assert_eq!(bp.verify_stage(), Some("a"));
        let out = bp.to_yaml();
        assert_eq!(out.matches("verifies: true").count(), 1);
        assert_eq!(Blueprint::parse(&out, &no_files).unwrap(), bp);
        assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
        // The editor saves it and reads it back unchanged.
        assert!(crate::edit::problems(&bp, &[], None).errors.is_empty());
        assert_eq!(crate::edit::load_back(&bp).unwrap(), bp);
        // Not written when false.
        let plain = Blueprint::parse(
            &one_stage("      worker: builder\n      to: end\n"),
            &no_files,
        )
        .unwrap();
        assert!(!plain.to_yaml().contains("verifies"));
        assert_eq!(plain.verify_stage(), None);
        // Only an agent stage verifies.
        let foreman = "stage \"a\": \"verifies\" is not allowed on a foreman stage";
        assert_eq!(
            bad_key("      verifies: true\n      to: end\n"),
            "\"verifies\" is not allowed on a foreman stage"
        );
        // At most one stage verifies; the second by name is blamed.
        let two = "blueprint:\n  start:\n    to: a\n  stages:\n    a:\n      worker: builder\n      prompt: hi\n      verifies: true\n      to: b\n    b:\n      worker: builder\n      prompt: hi\n      verifies: true\n      to: end\n";
        let second = "stage \"b\": only one stage may verify, and ‘a’ already does";
        assert_eq!(
            Blueprint::parse(two, &no_files).unwrap_err().to_string(),
            second
        );
        // The editor says the same.
        let mut edited = bp.clone();
        crate::edit::add_stage(&mut edited, Some("a"));
        edited.stages.get_mut("stage_1").unwrap().verifies = true;
        let problems = crate::edit::problems(&edited, &[], None);
        let texts: Vec<_> = problems.errors.iter().map(|p| p.text.as_str()).collect();
        assert!(
            texts.contains(&"stage \"stage_1\": only one stage may verify, and ‘a’ already does"),
            "{texts:?}"
        );
        let mut edited = bp.clone();
        edited.stages.get_mut("a").unwrap().worker = edited.worker.clone();
        let problems = crate::edit::problems(&edited, &[], None);
        assert!(
            problems.errors.iter().any(|p| p.text == foreman),
            "{problems:?}"
        );
        // Making it an app stage clears it.
        let mut edited = bp.clone();
        crate::edit::set_worker(&mut edited, "a", crate::edit::Worker::App);
        assert!(!edited.stage("a").unwrap().verifies);
        assert!(crate::edit::problems(&edited, &[], None).errors.is_empty());
    }

    fn routes_of(bp: &Blueprint, stage: &str) -> Vec<(String, Option<String>)> {
        bp.stage(stage)
            .unwrap()
            .to
            .iter()
            .map(|r| (r.stage.clone(), r.when.clone()))
            .collect()
    }

    #[test]
    fn the_guarded_builtins_have_a_plan_stage_that_splits() {
        for bp in Blueprint::builtins()
            .into_iter()
            .filter(|bp| bp.question_stage.is_none() && bp.stage("plan").is_some())
        {
            let plan = bp.stage("plan").unwrap();
            assert_eq!(plan.split.as_deref(), Some("implement"), "{}", bp.name);
            assert!(plan.approval, "{}", bp.name);
            assert!(!bp.is_foreman(plan));
            assert!(plan.about.is_some());
            let inputs: Vec<&str> = plan.inputs.iter().map(|f| f.name.as_str()).collect();
            for name in ["request", "triage", "spec"] {
                assert!(inputs.contains(&name), "{} {name}", bp.name);
            }
            let outputs: Vec<&str> = plan.outputs.iter().map(|f| f.name.as_str()).collect();
            assert_eq!(outputs, ["items", "coverage", "plan_path", "split_reason"], "{}", bp.name);
            assert!(plan.prompt.contains("`coverage`") && plan.prompt.contains("1-based"));
            assert!(plan.prompt.contains("`split_reason`"), "{}", bp.name);
            assert_eq!(
                routes_of(&bp, "spec"),
                [
                    (
                        "implement".to_string(),
                        Some("The spec fits one pull request.".to_string())
                    ),
                    (
                        "plan".to_string(),
                        Some("The spec needs several pull requests.".to_string())
                    ),
                ],
                "{}",
                bp.name
            );
            assert_eq!(Blueprint::parse(&bp.to_yaml(), &no_files).unwrap(), bp);
            assert_eq!(Blueprint::from_folder(&bp.to_folder()).unwrap(), bp);
        }
    }

    #[test]
    fn ready_pr_syncs_before_create_pr() {
        let bp = ready_pr();
        let sync = bp.stage("sync_base").unwrap();
        assert!(bp.is_foreman(sync));
        assert_eq!(sync.does, Some(ForemanJob::SyncBase));
        assert_eq!(
            routes_of(&bp, "sync_base"),
            [
                ("create_pr".to_string(), None),
                (
                    "resolve_conflicts".to_string(),
                    Some("The rebase stopped on a conflict.".to_string())
                )
            ]
        );
        // Nothing but sync_base leads into create_pr.
        let into_create: Vec<&str> = bp
            .stages
            .values()
            .filter(|s| s.to.iter().any(|r| r.stage == "create_pr"))
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(into_create, ["sync_base"]);
        // A passed review goes to verify, and verify on to sync_base.
        let review = routes_of(&bp, "self_review");
        assert_eq!(review[1].0, "verify");
        let verify = routes_of(&bp, "verify");
        assert_eq!(verify[1].0, "sync_base");
        // Request to PR is unchanged: no sync_base.
        assert!(Blueprint::builtin().stage("sync_base").is_none());
    }

    #[test]
    fn prompts_carry_the_reading_list_lines() {
        for bp in Blueprint::builtins()
            .into_iter()
            .filter(|bp| bp.stage("implement").is_some())
        {
            let implement = &bp.stage("implement").unwrap().prompt;
            for line in [
                "If the request reports a bug, first write a test that fails because of it, then fix it.",
                "Update the docs and the changelog if the repository keeps them.",
                "When an `item` input is present, build only that item",
            ] {
                assert!(implement.contains(line), "{} implement: {line}", bp.name);
            }
        }
        let bp = ready_pr();
        let review = &bp.stage("self_review").unwrap().prompt;
        assert!(review.contains(
            "Check that the change does what the original request asked, not only what the spec says."
        ));
        assert!(review.contains("When an `item` input is present, review only that item"));
        assert!(review.contains(
            "With an `item` input, item 1's pull request also carries the spec and plan documents committed before the split: they are expected, and they are not findings."
        ));
    }

    #[test]
    fn the_plan_prompt_says_not_to_push() {
        for bp in Blueprint::builtins()
            .into_iter()
            .filter(|bp| bp.stage("plan").is_some())
        {
            let plan = &bp.stage("plan").unwrap().prompt;
            assert!(
                plan.contains("Do not push and do not open a pull request."),
                "{} plan",
                bp.name
            );
        }
    }
}
