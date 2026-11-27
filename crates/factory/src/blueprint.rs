//! The blueprint: a YAML description of stages, their workers, inputs,
//! outputs, prompts and routes. Mirrors Warp's blueprint format, plus
//! `approval: true` to pause a run after a stage until it is approved.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The terminal route target: a run that routes here is finished.
pub const END: &str = "end";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blueprint {
    pub name: String,
    pub worker: String,
    pub start: String,
    pub stages: BTreeMap<String, Stage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub name: String,
    pub worker: String,
    pub approval: bool,
    pub inputs: Vec<Field>,
    pub outputs: Vec<Field>,
    pub prompt: String,
    pub to: Vec<Route>,
    /// A line or two for people on what the stage does; not the agent's prompt.
    pub about: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub stage: String,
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

fn is_plain_stage_name(name: &str) -> bool {
    name != END
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn fields_to_text(fields: &[Field]) -> Option<String> {
    (!fields.is_empty()).then(|| {
        fields
            .iter()
            .map(|f| format!("{}: {}", f.name, f.description))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn split_field(line: &str) -> Option<(&str, &str)> {
    let (name, desc) = line.split_once(':')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    let ok = (first.is_ascii_lowercase() || first == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    ok.then_some((name, desc))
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
            stages.insert(
                name.clone(),
                Stage {
                    name: name.clone(),
                    worker: rs.worker.clone().unwrap_or_else(|| raw.worker.clone()),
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
                },
            );
        }
        Ok(Blueprint {
            name: raw.name,
            worker: raw.worker,
            start: raw.start.to,
            stages,
        })
    }

    /// The blueprint as one self-contained YAML file: every prompt inline,
    /// every stage's worker and approval explicit. `parse` reads it back to
    /// an equal blueprint.
    pub fn to_yaml(&self) -> String {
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
                    prompt: Some(RawPrompt::Text(s.prompt.clone())),
                    to: Some(RawTo::Many(to)),
                    about: s.about.clone(),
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
            },
        };
        serde_yaml_ng::to_string(&file).expect("a blueprint always serializes")
    }

    /// Load a blueprint file. `file:` prompts resolve against the
    /// blueprint's folder and may not escape it.
    pub fn load(path: &Path) -> Result<Blueprint, BlueprintError> {
        let yaml = std::fs::read_to_string(path)
            .map_err(|e| BlueprintError::Yaml(format!("{}: {e}", path.display())))?;
        let dir = blueprint_dir(path);
        let root = dir
            .canonicalize()
            .map_err(|e| BlueprintError::Yaml(format!("{}: {e}", dir.display())))?;
        Blueprint::parse(&yaml, &|rel| {
            let full = root.join(rel).canonicalize()?;
            if !full.starts_with(&root) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "path is outside the blueprint folder",
                ));
            }
            std::fs::read_to_string(full)
        })
    }

    /// The blueprint shipped in the binary.
    pub fn builtin() -> Blueprint {
        Blueprint::parse(
            include_str!("../blueprints/default/blueprint.yaml"),
            &|path| match path {
                "stages/triage.md" => {
                    Ok(include_str!("../blueprints/default/stages/triage.md").to_string())
                }
                "stages/spec.md" => {
                    Ok(include_str!("../blueprints/default/stages/spec.md").to_string())
                }
                "stages/implement.md" => {
                    Ok(include_str!("../blueprints/default/stages/implement.md").to_string())
                }
                other => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("no built-in prompt {other}"),
                )),
            },
        )
        .expect("built-in blueprint must parse")
    }

    pub fn stage(&self, name: &str) -> Option<&Stage> {
        self.stages.get(name)
    }

    /// True when the stage is run by the blueprint's own (foreman) worker.
    pub fn is_foreman(&self, stage: &Stage) -> bool {
        stage.worker == self.worker
    }

    /// Stage names breadth-first from `start` over `to` targets, in route
    /// order, each once, without `END`.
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
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            vec!["triage", "spec", "implement", "handoff"]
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
}
