//! Reading a project's compose file into the plan the built-in backend runs
//! (task environments M5): which files, which service and port the link
//! goes to, the override that keeps every port off the machine's network,
//! and the warnings the Start dialog shows.
//!
//! Only the files at the worktree root are read: `include:` and `extends:`
//! are not followed (the start script's check of the created stack is the
//! safety net for what this cannot see).

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use serde_yaml_ng::Value;

/// The compose file names, first found wins (the spec's order).
pub const COMPOSE_FILES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// The override file names compose itself reads beside the compose file,
/// first found wins, whatever the compose file is called (Compose v5.5.0's
/// own order).
pub const OVERRIDE_FILES: [&str; 4] = [
    "compose.override.yml",
    "compose.override.yaml",
    "docker-compose.override.yml",
    "docker-compose.override.yaml",
];

/// The label naming the container port to link.
pub const LINK_LABEL: &str = "openorchestra.port";

/// What the built-in backend runs for one worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposePlan {
    /// The compose file and its override when there is one, relative to the
    /// worktree, in the order they are passed to `docker compose -f`.
    pub files: Vec<String>,
    /// The service the link goes to.
    pub service: String,
    /// Its container port.
    pub target: u16,
    /// The extra compose file that resets every published port and gives
    /// `service` one port on the machine's `127.0.0.1`.
    pub override_yaml: String,
    /// The dialog's advice lines (files the compose files read that are not
    /// sent). Start is still allowed.
    pub warnings: Vec<String>,
}

/// Why there is no plan. [`PlanError::message`] gives the note, without the
/// project's name in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// No compose file at the worktree root.
    NoComposeFile,
    /// A service uses `network_mode: host`; the note names the machine.
    HostNetwork { service: String },
    /// A service's `network_mode` uses a variable, which compose fills in
    /// on the machine (it could be `host`); the note names the machine.
    VariableNetwork { service: String },
    /// Anything else, as the note.
    Invalid(String),
}

impl PlanError {
    /// The note, with `machine` (its display name) where one is named.
    pub fn message(&self, machine: &str) -> String {
        match self {
            PlanError::NoComposeFile => "no compose file".to_string(),
            PlanError::HostNetwork { service } => {
                format!(
                    "service {service} uses the host network, which would expose it on {machine}"
                )
            }
            PlanError::VariableNetwork { service } => format!(
                "service {service} takes its network_mode from a variable, which could put it on the host network of {machine}. Write the mode out"
            ),
            PlanError::Invalid(note) => note.clone(),
        }
    }
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message("the machine"))
    }
}

impl std::error::Error for PlanError {}

/// The first of `names` that is a file at the worktree root.
fn first_file(worktree: &Path, names: &[&'static str]) -> Option<&'static str> {
    names
        .iter()
        .copied()
        .find(|name| worktree.join(name).is_file())
}

/// The compose file at the worktree root, first of [`COMPOSE_FILES`].
pub fn compose_file(worktree: &Path) -> Option<PathBuf> {
    first_file(worktree, &COMPOSE_FILES).map(|name| worktree.join(name))
}

/// The plan for `worktree`: its compose files read, the link chosen, the
/// override built and the warnings checked against the disk and git.
pub fn plan(worktree: &Path) -> Result<ComposePlan, PlanError> {
    let main = first_file(worktree, &COMPOSE_FILES).ok_or(PlanError::NoComposeFile)?;
    // Only files git does not ignore are sent (a git that cannot tell, as
    // outside a repository, counts as not ignoring).
    let ignored = |name: &str| git_ignores(worktree, Path::new(name)).unwrap_or(false);
    if ignored(main) {
        return Err(PlanError::Invalid(format!(
            "git ignores {main}, so it is not sent and cannot run on the machine."
        )));
    }
    let mut names = vec![main];
    let mut skipped = Vec::new();
    if let Some(over) = first_file(worktree, &OVERRIDE_FILES) {
        if ignored(over) {
            skipped.push(format!(
                "git ignores {over}, so it is not sent and the stack runs without it."
            ));
        } else {
            names.push(over);
        }
    }
    let mut texts = Vec::new();
    for name in &names {
        let text = std::fs::read_to_string(worktree.join(name))
            .map_err(|e| PlanError::Invalid(format!("{name} could not be read: {e}")))?;
        texts.push(text);
    }
    let files: Vec<(&str, &str)> = names
        .iter()
        .copied()
        .zip(texts.iter().map(String::as_str))
        .collect();
    // Compose on the machine fills variables from the root .env when it is
    // sent: a port target must come out the same here.
    let env = if worktree.join(".env").is_file() && !ignored(".env") {
        std::fs::read_to_string(worktree.join(".env"))
            .map(|text| sent_env(&text))
            .unwrap_or_default()
    } else {
        SentEnv::new()
    };
    let analysis = analyze_in(&files, &env)?;
    let mut notes = skipped;
    notes.extend(warnings(worktree, main, &analysis));
    Ok(ComposePlan {
        files: names.iter().map(|n| n.to_string()).collect(),
        service: analysis.service,
        target: analysis.target,
        override_yaml: analysis.override_yaml,
        warnings: notes,
    })
}

/// A path an `env_file` names.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EnvFileRef {
    /// The compose file that names it.
    from: String,
    /// As written, with `${VAR:-d}` defaults applied.
    path: String,
    /// Compose fails when a required one is missing.
    required: bool,
}

/// What the compose files say, before the disk and git are asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Analysis {
    service: String,
    target: u16,
    override_yaml: String,
    env_files: Vec<EnvFileRef>,
    /// The files interpolate a variable, so compose reads a root `.env`.
    interpolates: bool,
}

/// One service, as all the files together say.
#[derive(Debug, Default)]
struct Service {
    name: String,
    /// Raw entries, appended across files (as compose merges them).
    ports: Vec<Value>,
    /// Later files win per key.
    labels: Vec<(String, String)>,
    network_mode: Option<String>,
}

/// `value` without its YAML tag, and the tag (without `!`).
fn untag(value: &Value) -> (Option<String>, &Value) {
    match value {
        Value::Tagged(t) => {
            let tag = t.tag.to_string();
            (Some(tag.trim_start_matches('!').to_string()), &t.value)
        }
        v => (None, v),
    }
}

/// A scalar as text (a port or label value may be a number).
fn scalar(value: &Value) -> Option<String> {
    match untag(value).1 {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Whether `name` is a service name compose accepts, `[a-zA-Z0-9._-]+`.
fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// [`analyze_in`] with no `.env` sent.
#[cfg(test)]
fn analyze(files: &[(&str, &str)]) -> Result<Analysis, PlanError> {
    analyze_in(files, &[])
}

/// Read the files (`(name, text)`, the compose file first) into the link,
/// the override and what the warnings need. `env` is the sent root `.env`,
/// which port targets are filled from.
fn analyze_in(files: &[(&str, &str)], env: &[EnvValue]) -> Result<Analysis, PlanError> {
    let main = files.first().map(|(n, _)| *n).unwrap_or("compose.yaml");
    let mut services: Vec<Service> = Vec::new();
    let mut env_files: Vec<EnvFileRef> = Vec::new();
    let mut interpolates = false;
    for (name, text) in files {
        interpolates |= uses_variables(text);
        read_file(name, text, &mut services, &mut env_files)?;
    }

    if let Some(s) = services
        .iter()
        .find(|s| s.network_mode.as_deref() == Some("host"))
    {
        return Err(PlanError::HostNetwork {
            service: s.name.clone(),
        });
    }
    // Whatever its default, the machine's environment or a sent .env can
    // make it host.
    if let Some(s) = services
        .iter()
        .find(|s| s.network_mode.as_deref().is_some_and(uses_variables))
    {
        return Err(PlanError::VariableNetwork {
            service: s.name.clone(),
        });
    }

    let mut labeled: Vec<&Service> = services
        .iter()
        .filter(|s| s.labels.iter().any(|(k, _)| k == LINK_LABEL))
        .collect();
    labeled.sort_by(|a, b| a.name.cmp(&b.name));
    let (service, target) = match labeled.as_slice() {
        [s] => {
            let value = s
                .labels
                .iter()
                .find(|(k, _)| k == LINK_LABEL)
                .map(|(_, v)| v.as_str());
            (
                s.name.clone(),
                label_port(&s.name, value.unwrap_or_default(), env)?,
            )
        }
        [] => {
            let mut publishing: Vec<&Service> =
                services.iter().filter(|s| !s.ports.is_empty()).collect();
            publishing.sort_by(|a, b| a.name.cmp(&b.name));
            match publishing.as_slice() {
                [s] => (s.name.clone(), container_port(&s.name, &s.ports[0], env)?),
                [] => {
                    return Err(PlanError::Invalid(format!(
                        "no service in {main} publishes a port. Add the label {LINK_LABEL} to the one to link."
                    )))
                }
                many => {
                    let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
                    return Err(PlanError::Invalid(format!(
                        "several services publish ports ({}). Add the label {LINK_LABEL} to the one to link.",
                        names.join(", ")
                    )));
                }
            }
        }
        many => {
            let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
            return Err(PlanError::Invalid(format!(
                "several services have the label {LINK_LABEL} ({}). Keep it on one.",
                names.join(", ")
            )));
        }
    };

    let mut reset: Vec<&str> = services
        .iter()
        .filter(|s| !s.ports.is_empty() && s.name != service)
        .map(|s| s.name.as_str())
        .collect();
    reset.sort();
    Ok(Analysis {
        override_yaml: override_yaml(&reset, &service, target),
        service,
        target,
        env_files,
        interpolates,
    })
}

/// Add one file's services and `env_file` paths.
fn read_file(
    name: &str,
    text: &str,
    services: &mut Vec<Service>,
    env_files: &mut Vec<EnvFileRef>,
) -> Result<(), PlanError> {
    let invalid = |e: &dyn fmt::Display| {
        PlanError::Invalid(format!(
            "{name} is not a compose file openOrchestra can read: {e}"
        ))
    };
    let mut doc: Value = serde_yaml_ng::from_str(text).map_err(|e| invalid(&e))?;
    doc.apply_merge().map_err(|e| invalid(&e))?;
    let list = match doc.get("services").map(|v| untag(v).1) {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Mapping(m)) => m,
        Some(_) => return Err(invalid(&"services is not a map of services")),
    };
    for (key, body) in list {
        let service = scalar(key).unwrap_or_default();
        if !valid_service_name(&service) {
            return Err(PlanError::Invalid(format!(
                "{name} has a service named {}, which compose does not allow.",
                serde_yaml_ng::to_string(key).unwrap_or_default().trim()
            )));
        }
        let body = match untag(body).1 {
            Value::Null => continue,
            Value::Mapping(m) => m,
            _ => return Err(invalid(&format_args!("service {service} is not a map"))),
        };
        let i = match services.iter().position(|s| s.name == service) {
            Some(i) => i,
            None => {
                services.push(Service {
                    name: service.clone(),
                    ..Service::default()
                });
                services.len() - 1
            }
        };
        let entry = &mut services[i];

        if let Some(ports) = body.get("ports") {
            let (tag, mut ports) = untag(ports);
            if matches!(tag.as_deref(), Some("reset" | "override")) {
                entry.ports.clear();
            }
            // Compose ignores what follows !reset.
            if tag.as_deref() == Some("reset") {
                ports = &Value::Null;
            }
            match ports {
                Value::Null => {}
                Value::Sequence(list) => entry.ports.extend(list.iter().cloned()),
                _ => {
                    return Err(invalid(&format_args!(
                        "the ports of service {service} are not a list"
                    )))
                }
            }
        }

        if let Some(labels) = body.get("labels") {
            let (tag, mut labels) = untag(labels);
            if matches!(tag.as_deref(), Some("reset" | "override")) {
                entry.labels.clear();
            }
            if tag.as_deref() == Some("reset") {
                labels = &Value::Null;
            }
            let mut set = |k: String, v: String| {
                entry.labels.retain(|(old, _)| *old != k);
                entry.labels.push((k, v));
            };
            match labels {
                Value::Null => {}
                Value::Mapping(map) => {
                    for (k, v) in map {
                        set(scalar(k).unwrap_or_default(), scalar(v).unwrap_or_default());
                    }
                }
                Value::Sequence(list) => {
                    for item in list {
                        let item = scalar(item).unwrap_or_default();
                        let (k, v) = item.split_once('=').unwrap_or((item.as_str(), ""));
                        set(k.to_string(), v.to_string());
                    }
                }
                _ => {
                    return Err(invalid(&format_args!(
                        "the labels of service {service} are not a map or a list"
                    )))
                }
            }
        }

        if let Some(mode) = body.get("network_mode") {
            entry.network_mode = scalar(mode);
        }

        if let Some(env) = body.get("env_file") {
            let items: Vec<&Value> = match untag(env).1 {
                Value::Sequence(list) => list.iter().collect(),
                other => vec![other],
            };
            for item in items {
                let (path, required) = match untag(item).1 {
                    Value::Mapping(m) => (
                        m.get("path").and_then(scalar),
                        m.get("required")
                            .map(|r| untag(r).1 != &Value::Bool(false))
                            .unwrap_or(true),
                    ),
                    other => (scalar(other), true),
                };
                // A path that needs a variable openOrchestra cannot read is
                // left out: there is no telling which file it is.
                let Some((path, unresolved)) = path.map(|p| interpolate(&p)) else {
                    continue;
                };
                if unresolved.is_empty() && !path.is_empty() {
                    env_files.push(EnvFileRef {
                        from: name.to_string(),
                        path,
                        required,
                    });
                }
            }
        }
    }
    Ok(())
}

/// The compose override: `ports: !reset []` on each of `reset` and
/// `ports: !override` with one loopback port on `service`. Built as text
/// so the tags are written as compose needs them.
fn override_yaml(reset: &[&str], service: &str, target: u16) -> String {
    let mut out = String::from("services:\n");
    for name in reset {
        out.push_str(&format!("  \"{name}\":\n    ports: !reset []\n"));
    }
    out.push_str(&format!(
        "  \"{service}\":\n    ports: !override\n      - \"127.0.0.1::{target}\"\n"
    ));
    out
}

/// Where an unresolved interpolation stood in [`interpolate`]'s output.
const HOLE: char = '\u{1}';

/// One variable of a sent `.env`: its value, or `None` when openOrchestra
/// cannot read it (it interpolates, or a quote is not closed).
type EnvValue = (String, Option<String>);
type SentEnv = Vec<EnvValue>;

/// The variables of a `.env` as compose reads it: `KEY=value` lines,
/// `export ` allowed, `#` comments (after a space in an unquoted value),
/// single quotes literal, double quotes with `\` escapes. A later line
/// wins.
fn sent_env(text: &str) -> SentEnv {
    let mut env = SentEnv::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim_start();
        let read = match value.chars().next() {
            Some(q @ ('\'' | '"')) => {
                let rest = &value[1..];
                let read = if q == '\'' {
                    rest.find('\'').map(|end| rest[..end].to_string())
                } else {
                    double_quoted(rest)
                };
                // A value that goes on over more lines: skip them.
                if !closes(rest, q) {
                    for more in lines.by_ref() {
                        if more.contains(q) {
                            break;
                        }
                    }
                }
                read
            }
            _ => {
                let v = value.find(" #").map_or(value, |i| &value[..i]).trim_end();
                (!v.contains('$')).then(|| v.to_string())
            }
        };
        env.push((key.to_string(), read));
    }
    env
}

/// Whether `rest` (after an opening `q`) has its closing quote.
fn closes(rest: &str, q: char) -> bool {
    let mut escaped = false;
    for c in rest.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if q == '"' => escaped = true,
            c if c == q => return true,
            _ => {}
        }
    }
    false
}

/// A double-quoted value after its opening quote: `None` when it is not
/// closed on this line or interpolates.
fn double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '$' => return None,
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

/// `name` in `env`: `None` when unset, `Some(None)` when unreadable.
fn lookup<'a>(env: &'a [EnvValue], name: &str) -> Option<Option<&'a str>> {
    env.iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_deref())
}

/// [`interpolate_in`] with no `.env` sent.
fn interpolate(s: &str) -> (String, Vec<String>) {
    interpolate_in(s, &[])
}

/// `s` with compose's interpolation applied as far as it can be from the
/// sent `.env` alone: `$$` is `$`; `${VAR}` and `$VAR` are its value;
/// `${VAR:-d}` is the value unless it is unset or empty, `${VAR-d}` unless
/// it is unset, else `d`. Every other `${...}` or `$VAR` is replaced by
/// one [`HOLE`] and listed, in order.
fn interpolate_in(s: &str, env: &[EnvValue]) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut unresolved = Vec::new();
    let mut rest = s;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(inner) = after.strip_prefix('{') {
            let mut depth = 1;
            let end = inner.char_indices().find_map(|(i, c)| {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(i)
            });
            let Some(end) = end else {
                out.push(HOLE);
                unresolved.push(format!("${{{inner}"));
                return (out, unresolved);
            };
            let body = &inner[..end];
            match resolve(body, env) {
                Some(text) => out.push_str(text),
                None => {
                    out.push(HOLE);
                    unresolved.push(format!("${{{body}}}"));
                }
            }
            rest = &inner[end + 1..];
        } else {
            let len = after
                .char_indices()
                .find(|(i, c)| {
                    !(c.is_ascii_alphanumeric() || *c == '_') || (*i == 0 && c.is_ascii_digit())
                })
                .map_or(after.len(), |(i, _)| i);
            if len == 0 {
                out.push('$');
            } else if let Some(Some(value)) = lookup(env, &after[..len]) {
                out.push_str(value);
            } else {
                out.push(HOLE);
                unresolved.push(format!("${}", &after[..len]));
            }
            rest = &after[len..];
        }
    }
    out.push_str(rest);
    (out, unresolved)
}

/// Whether `text` interpolates a variable (`${...}` or `$VAR`; `$$` is a
/// plain `$`).
fn uses_variables(text: &str) -> bool {
    let text = text.replace("$$", "");
    text.match_indices('$').any(|(i, _)| {
        text[i + 1..].starts_with(|c: char| c == '{' || c == '_' || c.is_ascii_alphabetic())
    })
}

/// What `${body}` comes to with `env`: `VAR`, `VAR:-d` or `VAR-d` (with
/// no `$` in `d`), `None` for anything else or a value that cannot be
/// read.
fn resolve<'a>(body: &'a str, env: &'a [EnvValue]) -> Option<&'a str> {
    let name_len = body
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
        .map_or(body.len(), |(i, _)| i);
    if name_len == 0 || body.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let (name, op) = body.split_at(name_len);
    let value = lookup(env, name);
    if let Some(None) = value {
        return None;
    }
    let value = value.flatten();
    if op.is_empty() {
        return value;
    }
    let (default, use_empty) = match op.strip_prefix(":-") {
        Some(d) => (d, false),
        None => (op.strip_prefix('-')?, true),
    };
    match value {
        Some(v) if use_empty || !v.is_empty() => Some(v),
        _ => (!default.contains('$')).then_some(default),
    }
}

/// `text` (after interpolation) as a port, 1 to 65535.
fn as_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|p| *p != 0)
}

/// The note for an interpolation openOrchestra cannot read.
fn unreadable(what: &str, token: &str) -> PlanError {
    PlanError::Invalid(format!(
        "{what} uses {token}, which openOrchestra cannot read. Use a number or a default such as ${{PORT:-3000}}."
    ))
}

/// The container port the label gives.
fn label_port(service: &str, value: &str, env: &[EnvValue]) -> Result<u16, PlanError> {
    let what = format!("the label {LINK_LABEL} of service {service}");
    let (text, unresolved) = interpolate_in(value, env);
    if let Some(token) = unresolved.first() {
        return Err(unreadable(&what, token));
    }
    as_port(&text)
        .ok_or_else(|| PlanError::Invalid(format!("{what} is {value:?}, which is not a port.")))
}

/// The container port of one `ports` entry: short syntax
/// (`[[ip:]published:]target[/proto]`, ranges give their first port) or
/// long syntax (`target:`).
fn container_port(service: &str, entry: &Value, env: &[EnvValue]) -> Result<u16, PlanError> {
    let what = format!("the port of service {service}");
    let not_a_port =
        |raw: &str| PlanError::Invalid(format!("{what} is {raw:?}, which is not a port."));
    let (raw, long) = match untag(entry).1 {
        Value::Mapping(m) => {
            let target = m
                .get("target")
                .and_then(scalar)
                .ok_or_else(|| PlanError::Invalid(format!("{what} has no target.")))?;
            (target, true)
        }
        other => (scalar(other).ok_or_else(|| not_a_port(""))?, false),
    };
    let (text, unresolved) = interpolate_in(&raw, env);
    // The target is text[start..end]: in short syntax, after the last `:`
    // and before any `/proto`; in either, before a range's `-`.
    let (mut start, mut end) = (0, text.len());
    if !long {
        end = text.find('/').unwrap_or(end);
        start = text[..end].rfind(':').map_or(0, |i| i + 1);
    }
    end = text[start..end].find('-').map_or(end, |i| start + i);
    let target = &text[start..end];
    if target.contains(HOLE) {
        // Its index is how many holes come before the target.
        let index = text[..start].matches(HOLE).count();
        return Err(unreadable(&what, &unresolved[index]));
    }
    as_port(target).ok_or_else(|| not_a_port(&raw))
}

/// The dialog's lines for files the compose files read that are not sent:
/// each `env_file` and the root `.env`, when git ignores it, it is missing
/// (and needed) or it is outside the worktree.
fn warnings(worktree: &Path, main: &str, analysis: &Analysis) -> Vec<String> {
    let mut refs = analysis.env_files.clone();
    let root_env = EnvFileRef {
        from: main.to_string(),
        path: ".env".to_string(),
        required: false,
    };
    refs.push(root_env);
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut outside: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        let is_root_env = i == refs.len() - 1;
        let Some(rel) = inside(&r.path) else {
            if outside.contains(&r.path) {
                continue;
            }
            outside.push(r.path.clone());
            lines.push(format!(
                "{} reads {}, which is outside the worktree, so it is not sent.",
                r.from, r.path
            ));
            continue;
        };
        if seen.contains(&rel) {
            continue;
        }
        if !worktree.join(&rel).exists() {
            // Compose reads a root .env only to fill in variables.
            let needed = if is_root_env {
                analysis.interpolates
            } else {
                r.required
            };
            // One that is not needed is not seen yet: a later reference
            // that needs the same file still warns.
            if needed {
                seen.push(rel);
                lines.push(format!(
                    "{} reads {}, which is missing, so it is not sent.",
                    r.from, r.path
                ));
            }
            continue;
        }
        seen.push(rel.clone());
        match git_ignores(worktree, &rel) {
            Ok(true) => lines.push(format!(
                "{} reads {}, which git ignores, so it is not sent.",
                r.from, r.path
            )),
            Ok(false) => {}
            Err(why) => lines.push(format!(
                "{} reads {}, and git could not tell whether it is sent: {why}",
                r.from, r.path
            )),
        }
    }
    lines
}

/// `path` relative to the worktree with `.` and `..` resolved, or `None`
/// when it is absolute or leaves the worktree.
fn inside(path: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Whether git ignores `rel` in `worktree` (`git check-ignore`: a tracked
/// file is not ignored). The error is git's first line.
fn git_ignores(worktree: &Path, rel: &Path) -> Result<bool, String> {
    let out = os_compat::process::command("git")
        .arg("-C")
        .arg(worktree)
        .args(["check-ignore", "-q", "--"])
        .arg(rel)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("git did not run: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().next().unwrap_or("").trim();
            Err(if line.is_empty() {
                format!("git check-ignore failed ({})", out.status)
            } else {
                line.to_string()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plan of one compose.yaml's text.
    fn one(text: &str) -> Result<Analysis, PlanError> {
        analyze(&[("compose.yaml", text)])
    }

    fn link(text: &str) -> (String, u16) {
        let a = one(text).unwrap();
        (a.service, a.target)
    }

    fn err(text: &str) -> String {
        one(text).unwrap_err().to_string()
    }

    /// The target of service `web` with `ports: [<entry>]`.
    fn port(entry: &str) -> Result<u16, String> {
        let text = format!("services:\n  web:\n    image: x\n    ports:\n      - {entry}\n");
        one(&text).map(|a| a.target).map_err(|e| e.to_string())
    }

    fn worktree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = tmp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        tmp
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A git worktree with `files`, ignoring what `.gitignore` says.
    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = worktree(files);
        git(tmp.path(), &["init", "-q"]);
        tmp
    }

    const WEB: &str = "services:\n  web:\n    image: x\n    ports:\n      - \"3000:3000\"\n";

    #[test]
    fn the_compose_file_is_the_first_found_in_the_spec_order() {
        let tmp = worktree(&[]);
        assert_eq!(compose_file(tmp.path()), None);
        assert_eq!(plan(tmp.path()), Err(PlanError::NoComposeFile));
        assert_eq!(PlanError::NoComposeFile.message("box"), "no compose file");
        for name in COMPOSE_FILES.iter().rev() {
            std::fs::write(tmp.path().join(name), WEB).unwrap();
            assert_eq!(compose_file(tmp.path()), Some(tmp.path().join(name)));
            assert_eq!(plan(tmp.path()).unwrap().files, vec![name.to_string()]);
        }
        // A folder by that name is not a compose file.
        let dir = worktree(&[("compose.yaml/x", "")]);
        assert_eq!(compose_file(dir.path()), None);
    }

    #[test]
    fn an_override_file_beside_it_is_passed_after_it() {
        for main in COMPOSE_FILES {
            for over in OVERRIDE_FILES {
                let tmp = worktree(&[
                    (main, WEB),
                    (over, "services:\n  web:\n    environment: [A=1]\n"),
                ]);
                assert_eq!(
                    plan(tmp.path()).unwrap().files,
                    vec![main, over],
                    "{main} {over}"
                );
            }
        }
        // Several overrides: compose's own first.
        let tmp = worktree(&[
            ("compose.yaml", WEB),
            ("docker-compose.override.yaml", ""),
            ("docker-compose.override.yml", ""),
            ("compose.override.yaml", ""),
        ]);
        assert_eq!(
            plan(tmp.path()).unwrap().files,
            vec!["compose.yaml", "compose.override.yaml"]
        );
        std::fs::write(tmp.path().join("compose.override.yml"), "").unwrap();
        assert_eq!(
            plan(tmp.path()).unwrap().files,
            vec!["compose.yaml", "compose.override.yml"]
        );
    }

    #[test]
    fn the_only_service_with_ports_is_linked_at_its_first_container_port() {
        let text = "services:\n  db:\n    image: pg\n  web:\n    image: x\n    ports:\n      - \"8080:3000\"\n      - \"9229:9229\"\n";
        assert_eq!(link(text), ("web".to_string(), 3000));
        // Empty and null port lists publish nothing.
        let text =
            "services:\n  db:\n    ports: []\n  cache:\n    ports:\n  web:\n    ports: [\"80\"]\n";
        assert_eq!(link(text), ("web".to_string(), 80));
    }

    #[test]
    fn no_service_with_ports_is_an_error() {
        assert_eq!(
            err("services:\n  db:\n    image: pg\n"),
            "no service in compose.yaml publishes a port. Add the label openorchestra.port to the one to link."
        );
        assert_eq!(
            err(""),
            "no service in compose.yaml publishes a port. Add the label openorchestra.port to the one to link."
        );
        let named = analyze(&[("docker-compose.yml", "services: {}\n")]).unwrap_err();
        assert_eq!(
            named.to_string(),
            "no service in docker-compose.yml publishes a port. Add the label openorchestra.port to the one to link."
        );
    }

    #[test]
    fn several_services_with_ports_is_an_error_listing_them_by_name() {
        let text = "services:\n  web:\n    ports: [\"3000\"]\n  db:\n    image: pg\n  api:\n    ports: [\"4000\"]\n";
        assert_eq!(
            err(text),
            "several services publish ports (api, web). Add the label openorchestra.port to the one to link."
        );
    }

    #[test]
    fn the_label_picks_the_service_and_its_port() {
        let map = "services:\n  api:\n    ports: [\"4000:4000\"]\n  web:\n    ports: [\"3000:3000\"]\n    labels:\n      openorchestra.port: \"3001\"\n";
        assert_eq!(link(map), ("web".to_string(), 3001));
        let number = "services:\n  api:\n    ports: [\"4000\"]\n  web:\n    ports: [\"3000\"]\n    labels:\n      openorchestra.port: 3000\n";
        assert_eq!(link(number), ("web".to_string(), 3000));
        let list = "services:\n  api:\n    ports: [\"4000\"]\n  web:\n    ports: [\"3000\"]\n    labels:\n      - com.example=1\n      - openorchestra.port=3000\n";
        assert_eq!(link(list), ("web".to_string(), 3000));
        // A labeled service without ports gets the one port.
        let bare = "services:\n  api:\n    ports: [\"4000\"]\n  web:\n    labels: [\"openorchestra.port=${WEB_PORT:-8000}\"]\n";
        let a = one(bare).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 8000));
        assert!(a
            .override_yaml
            .contains("  \"web\":\n    ports: !override\n      - \"127.0.0.1::8000\"\n"));
        assert!(a
            .override_yaml
            .contains("  \"api\":\n    ports: !reset []\n"));
    }

    #[test]
    fn the_label_on_several_services_or_not_a_port_is_an_error() {
        let two = "services:\n  web:\n    labels: {openorchestra.port: \"3000\"}\n  api:\n    labels: [\"openorchestra.port=4000\"]\n";
        assert_eq!(
            err(two),
            "several services have the label openorchestra.port (api, web). Keep it on one."
        );
        let text = "services:\n  web:\n    labels:\n      openorchestra.port: http\n";
        assert_eq!(
            err(text),
            "the label openorchestra.port of service web is \"http\", which is not a port."
        );
        let text = "services:\n  web:\n    labels: [\"openorchestra.port\"]\n";
        assert_eq!(
            err(text),
            "the label openorchestra.port of service web is \"\", which is not a port."
        );
        let text = "services:\n  web:\n    labels:\n      openorchestra.port: \"${PORT}\"\n";
        assert_eq!(
            err(text),
            "the label openorchestra.port of service web uses ${PORT}, which openOrchestra cannot read. Use a number or a default such as ${PORT:-3000}."
        );
    }

    #[test]
    fn every_short_and_long_port_syntax_gives_its_container_port() {
        assert_eq!(port("\"3000\""), Ok(3000));
        assert_eq!(port("3000"), Ok(3000));
        assert_eq!(port("\"8080:3000\""), Ok(3000));
        assert_eq!(port("\"127.0.0.1:8080:3000\""), Ok(3000));
        assert_eq!(port("\"127.0.0.1::3000\""), Ok(3000));
        assert_eq!(port("\"[::1]:8080:3000\""), Ok(3000));
        assert_eq!(port("\"3000/tcp\""), Ok(3000));
        assert_eq!(port("\"8080:3000/udp\""), Ok(3000));
        assert_eq!(port("\"3000-3005\""), Ok(3000));
        assert_eq!(port("\"8000-8005:3000-3005\""), Ok(3000));
        assert_eq!(port("\"127.0.0.1:8000-8005:3000-3005/tcp\""), Ok(3000));
        assert_eq!(
            port("{target: 3000, published: \"8080\", protocol: tcp}"),
            Ok(3000)
        );
        assert_eq!(port("{target: \"3000\"}"), Ok(3000));
        assert_eq!(
            port("{published: 8080}"),
            Err("the port of service web has no target.".into())
        );
        assert_eq!(
            port("\"0\""),
            Err("the port of service web is \"0\", which is not a port.".into())
        );
        assert_eq!(
            port("\"70000\""),
            Err("the port of service web is \"70000\", which is not a port.".into())
        );
        assert_eq!(
            port("\"web\""),
            Err("the port of service web is \"web\", which is not a port.".into())
        );
    }

    #[test]
    fn a_port_default_is_used_and_other_interpolation_is_refused_by_name() {
        assert_eq!(port("\"8080:${PORT:-3000}\""), Ok(3000));
        assert_eq!(port("\"8080:${PORT-3000}\""), Ok(3000));
        assert_eq!(port("\"${PORT:-3000}\""), Ok(3000));
        assert_eq!(port("\"${HOST_PORT:-8080}:3000\""), Ok(3000));
        assert_eq!(port("{target: \"${PORT:-3000}\"}"), Ok(3000));
        // Only the container port has to be read.
        assert_eq!(port("\"${HOST_PORT}:3000\""), Ok(3000));
        assert_eq!(port("\"${BIND:?no bind}:8080:3000\""), Ok(3000));
        let refused = |token: &str| {
            Err(format!(
                "the port of service web uses {token}, which openOrchestra cannot read. Use a number or a default such as ${{PORT:-3000}}."
            ))
        };
        assert_eq!(port("\"8080:${PORT}\""), refused("${PORT}"));
        assert_eq!(port("\"8080:$PORT\""), refused("$PORT"));
        assert_eq!(port("\"${HOST}:${PORT}\""), refused("${PORT}"));
        assert_eq!(port("\"${A}-${B}:${C}-${D}/${E}\""), refused("${C}"));
        assert_eq!(port("\"${A}:3000-${B}\""), Ok(3000));
        assert_eq!(
            port("\"${HOST}:${PORT:?set PORT}\""),
            refused("${PORT:?set PORT}")
        );
        assert_eq!(port("\"8080:${PORT:+3000}\""), refused("${PORT:+3000}"));
        assert_eq!(
            port("\"8080:${PORT:-${OTHER:-3}}\""),
            refused("${PORT:-${OTHER:-3}}")
        );
        assert_eq!(port("{target: \"$PORT\"}"), refused("$PORT"));
    }

    #[test]
    fn interpolation_reads_defaults_and_dollar_dollar() {
        assert_eq!(interpolate("a$$b"), ("a$b".to_string(), vec![]));
        assert_eq!(interpolate("${A:-1}${B-2}"), ("12".to_string(), vec![]));
        assert_eq!(
            interpolate("x${A}y$B_2z"),
            (
                format!("x{HOLE}y{HOLE}"),
                vec!["${A}".into(), "$B_2z".into()]
            )
        );
        assert_eq!(interpolate("$1 $"), ("$1 $".to_string(), vec![]));
        assert_eq!(
            interpolate("${open"),
            (HOLE.to_string(), vec!["${open".into()])
        );
        assert!(uses_variables("image: ${TAG:-latest}"));
        assert!(uses_variables("command: echo $HOME"));
        assert!(!uses_variables("command: echo $$HOME"));
        assert!(!uses_variables("image: x\n"));
    }

    #[test]
    fn the_host_network_is_refused_naming_the_service_and_machine() {
        let text = "services:\n  web:\n    ports: [\"3000\"]\n  sidecar:\n    network_mode: host\n";
        let e = one(text).unwrap_err();
        assert_eq!(
            e,
            PlanError::HostNetwork {
                service: "sidecar".into()
            }
        );
        assert_eq!(
            e.message("build-box"),
            "service sidecar uses the host network, which would expose it on build-box"
        );
        assert_eq!(
            e.to_string(),
            "service sidecar uses the host network, which would expose it on the machine"
        );
        // Other network modes are fine.
        let text =
            "services:\n  web:\n    ports: [\"3000\"]\n  db:\n    network_mode: \"service:web\"\n";
        assert_eq!(link(text), ("web".to_string(), 3000));
    }

    #[test]
    fn a_network_mode_from_a_variable_is_refused() {
        // Compose fills it in on the machine, where it can come out host.
        for mode in ["\"${MODE:-host}\"", "\"${MODE}\"", "$MODE", "\"${MODE-bridge}\""] {
            let text = format!(
                "services:\n  web:\n    ports: [\"3000\"]\n  sidecar:\n    network_mode: {mode}\n"
            );
            let e = one(&text).unwrap_err();
            assert_eq!(
                e,
                PlanError::VariableNetwork {
                    service: "sidecar".into()
                },
                "{mode}"
            );
            assert_eq!(
                e.message("build-box"),
                "service sidecar takes its network_mode from a variable, which could put it on the host network of build-box. Write the mode out"
            );
        }
        // $$ is a plain $, not a variable.
        let text = "services:\n  web:\n    ports: [\"3000\"]\n  db:\n    network_mode: \"service:web$$\"\n";
        assert_eq!(link(text), ("web".to_string(), 3000));
    }

    #[test]
    fn the_override_resets_every_port_and_gives_the_link_one_on_loopback() {
        let text = "services:\n  web:\n    ports: [\"3000:3000\"]\n    labels: [\"openorchestra.port=3000\"]\n  db:\n    ports: [\"5432:5432\"]\n  api:\n    ports:\n      - target: 4000\n        published: 4000\n  worker:\n    image: w\n";
        assert_eq!(
            one(text).unwrap().override_yaml,
            "services:\n  \"api\":\n    ports: !reset []\n  \"db\":\n    ports: !reset []\n  \"web\":\n    ports: !override\n      - \"127.0.0.1::3000\"\n"
        );
        assert_eq!(
            one(WEB).unwrap().override_yaml,
            "services:\n  \"web\":\n    ports: !override\n      - \"127.0.0.1::3000\"\n"
        );
    }

    #[test]
    fn the_override_parses_back_with_its_tags_and_quoted_names() {
        let text = "services:\n  \"123\":\n    ports: [\"1\"]\n  \"true\":\n    ports: [\"2\"]\n  web.v2_a-b:\n    ports: [\"3000\"]\n    labels: {openorchestra.port: 3000}\n";
        let yaml = one(text).unwrap().override_yaml;
        let back: Value = serde_yaml_ng::from_str(&yaml).unwrap();
        let services = back["services"].as_mapping().unwrap();
        let keys: Vec<&str> = services.keys().map(|k| k.as_str().unwrap()).collect();
        assert_eq!(keys, vec!["123", "true", "web.v2_a-b"]);
        let (tag, ports) = untag(&back["services"]["true"]["ports"]);
        assert_eq!(
            (tag.as_deref(), ports),
            (Some("reset"), &Value::Sequence(vec![]))
        );
        let (tag, ports) = untag(&back["services"]["web.v2_a-b"]["ports"]);
        assert_eq!(tag.as_deref(), Some("override"));
        assert_eq!(
            ports,
            &Value::Sequence(vec![Value::String("127.0.0.1::3000".into())])
        );
    }

    #[test]
    fn a_service_name_compose_does_not_allow_is_refused() {
        assert_eq!(
            err("services:\n  \"my web\":\n    ports: [\"3000\"]\n"),
            "compose.yaml has a service named my web, which compose does not allow."
        );
        assert_eq!(
            err("services:\n  \"a\\\"b\":\n    ports: [\"3000\"]\n"),
            "compose.yaml has a service named a\"b, which compose does not allow."
        );
    }

    #[test]
    fn a_file_compose_cannot_read_is_an_error_naming_it() {
        let e = analyze(&[
            ("compose.yaml", WEB),
            ("compose.override.yml", "services: ["),
        ])
        .unwrap_err();
        assert!(
            e.to_string()
                .starts_with("compose.override.yml is not a compose file openOrchestra can read: "),
            "{e}"
        );
        assert!(err("services: [web]\n")
            .starts_with("compose.yaml is not a compose file openOrchestra can read: "));
        assert!(err("services:\n  web:\n    ports: \"3000\"\n")
            .ends_with("the ports of service web are not a list"));
        assert!(err("x: &a 1\nservices:\n  web:\n    <<: *a\n")
            .starts_with("compose.yaml is not a compose file"));
    }

    #[test]
    fn include_and_extends_are_not_followed() {
        let text = "include:\n  - other/compose.yaml\nservices:\n  web:\n    extends:\n      file: base.yaml\n      service: app\n    labels: {openorchestra.port: \"3000\"}\n  worker:\n    extends: web\n";
        let a = one(text).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 3000));
        // worker would inherit web's ports through extends: not seen here.
        assert_eq!(
            a.override_yaml,
            "services:\n  \"web\":\n    ports: !override\n      - \"127.0.0.1::3000\"\n"
        );
        let only_included = "include:\n  - other/compose.yaml\n";
        assert!(err(only_included).starts_with("no service in compose.yaml publishes a port."));
    }

    #[test]
    fn merge_keys_are_applied_so_inherited_ports_are_reset_too() {
        let text = "x-base: &base\n  image: x\n  ports:\n    - \"8080:80\"\nservices:\n  web:\n    <<: *base\n    labels: {openorchestra.port: \"3000\"}\n  copy:\n    <<: *base\n";
        let a = one(text).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 3000));
        assert_eq!(
            a.override_yaml,
            "services:\n  \"copy\":\n    ports: !reset []\n  \"web\":\n    ports: !override\n      - \"127.0.0.1::3000\"\n"
        );
        let only = "x-base: &base\n  ports: [\"9000:90\"]\nservices:\n  web:\n    <<: [*base]\n";
        assert_eq!(link(only), ("web".to_string(), 90));
    }

    #[test]
    fn a_reset_drops_its_payload_and_an_override_keeps_it() {
        // As docker compose config shows: !reset leaves the attribute
        // empty whatever follows the tag.
        let main = "services:\n  web:\n    ports: [\"3000\"]\n  api:\n    ports: [\"5000\"]\n    labels: {openorchestra.port: \"5000\"}\n";
        let over = "services:\n  api:\n    ports: !reset [\"4000\"]\n    labels: !reset {openorchestra.port: \"4000\"}\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yaml", over)]).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 3000));
        let over = "services:\n  api:\n    ports: !override [\"4000\"]\n    labels: !override {openorchestra.port: \"4000\"}\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yaml", over)]).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("api", 4000));
    }

    #[test]
    fn an_override_file_adds_ports_labels_and_network_mode() {
        let main = "services:\n  web:\n    image: x\n  api:\n    ports: [\"4000\"]\n";
        let over = "services:\n  web:\n    ports: [\"3000\"]\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yaml", over)]).unwrap_err();
        assert_eq!(
            a.to_string(),
            "several services publish ports (api, web). Add the label openorchestra.port to the one to link."
        );
        let over = "services:\n  web:\n    ports: [\"3000\"]\n  api:\n    labels: [\"openorchestra.port=4001\"]\n  new:\n    ports: [\"9\"]\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yaml", over)]).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("api", 4001));
        assert_eq!(
            a.override_yaml,
            "services:\n  \"new\":\n    ports: !reset []\n  \"web\":\n    ports: !reset []\n  \"api\":\n    ports: !override\n      - \"127.0.0.1::4001\"\n"
        );
        let over = "services:\n  api:\n    network_mode: host\n";
        let e = analyze(&[("compose.yaml", main), ("compose.override.yaml", over)]).unwrap_err();
        assert_eq!(
            e,
            PlanError::HostNetwork {
                service: "api".into()
            }
        );
    }

    #[test]
    fn reset_and_override_tags_in_the_projects_own_files_are_honoured() {
        let main = "services:\n  web:\n    ports: [\"3000\"]\n  api:\n    ports: [\"4000\"]\n";
        let reset = "services:\n  api:\n    ports: !reset []\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yml", reset)]).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 3000));
        assert!(!a.override_yaml.contains("api"));
        let replace = "services:\n  web:\n    ports: !override [\"8080:3100\"]\n  api:\n    ports: !reset []\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yml", replace)]).unwrap();
        assert_eq!((a.service.as_str(), a.target), ("web", 3100));
        let labels = "services:\n  web:\n    labels: !reset {}\n";
        let main = "services:\n  web:\n    ports: [\"3000\"]\n    labels: {openorchestra.port: 1}\n  api:\n    ports: [\"4000\"]\n";
        let a = analyze(&[("compose.yaml", main), ("compose.override.yml", labels)]).unwrap_err();
        assert!(a.to_string().starts_with("several services publish ports"));
    }

    #[test]
    fn env_files_are_read_in_every_form() {
        let text = "services:\n  web:\n    ports: [\"3000\"]\n    env_file: .env\n  a:\n    env_file: [a.env, \"./b.env\"]\n  b:\n    env_file:\n      - path: c.env\n        required: false\n      - path: ${STAGE:-dev}.env\n      - path: ${STAGE}.env\n";
        let a = one(text).unwrap();
        let got: Vec<(&str, &str, bool)> = a
            .env_files
            .iter()
            .map(|r| (r.from.as_str(), r.path.as_str(), r.required))
            .collect();
        assert_eq!(
            got,
            vec![
                ("compose.yaml", ".env", true),
                ("compose.yaml", "a.env", true),
                ("compose.yaml", "./b.env", true),
                ("compose.yaml", "c.env", false),
                ("compose.yaml", "dev.env", true),
            ]
        );
        assert!(a.interpolates);
        assert!(!one(WEB).unwrap().interpolates);
    }

    const GITIGNORE: (&str, &str) = (".gitignore", ".env\n*.secret\nconfig/\n");

    #[test]
    fn an_ignored_env_file_is_warned_about() {
        let compose = "services:\n  web:\n    ports: [\"3000\"]\n    env_file: [.env, web.secret, config/app.env, plain.env, tracked.secret]\n";
        let tmp = repo(&[
            GITIGNORE,
            ("compose.yaml", compose),
            (".env", "A=1\n"),
            ("web.secret", "B=1\n"),
            ("config/app.env", "C=1\n"),
            ("plain.env", "D=1\n"),
            ("tracked.secret", "E=1\n"),
        ]);
        git(tmp.path(), &["add", "-f", "tracked.secret"]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec![
                "compose.yaml reads .env, which git ignores, so it is not sent.",
                "compose.yaml reads web.secret, which git ignores, so it is not sent.",
                "compose.yaml reads config/app.env, which git ignores, so it is not sent.",
            ]
        );
    }

    #[test]
    fn an_ignored_compose_file_is_not_planned() {
        // The compose file itself: nothing could run, so no plan.
        let tmp = repo(&[(".gitignore", "compose.yaml\n"), ("compose.yaml", WEB)]);
        assert_eq!(
            plan(tmp.path()),
            Err(PlanError::Invalid(
                "git ignores compose.yaml, so it is not sent and cannot run on the machine."
                    .into()
            ))
        );
        // Tracked, it is sent.
        git(tmp.path(), &["add", "-f", "compose.yaml"]);
        assert_eq!(plan(tmp.path()).unwrap().files, vec!["compose.yaml"]);
    }

    #[test]
    fn an_ignored_override_file_is_left_out_with_a_warning() {
        // Its ports would otherwise pick the link.
        let over = "services:\n  api:\n    image: y\n    ports: [\"4000\"]\n    labels:\n      openorchestra.port: \"4000\"\n";
        let tmp = repo(&[
            (".gitignore", "compose.override.yaml\n"),
            ("compose.yaml", WEB),
            ("compose.override.yaml", over),
        ]);
        let p = plan(tmp.path()).unwrap();
        assert_eq!(p.files, vec!["compose.yaml"]);
        assert_eq!(p.service, "web");
        assert_eq!(
            p.warnings,
            vec!["git ignores compose.override.yaml, so it is not sent and the stack runs without it."]
        );
        // Tracked, it is sent and read.
        git(tmp.path(), &["add", "-f", "compose.override.yaml"]);
        let p = plan(tmp.path()).unwrap();
        assert_eq!(p.files, vec!["compose.yaml", "compose.override.yaml"]);
        assert_eq!(p.service, "api");
        assert_eq!(p.warnings, Vec::<String>::new());
    }

    #[test]
    fn a_missing_env_file_is_warned_about_unless_optional() {
        let compose = "services:\n  web:\n    ports: [\"3000\"]\n    env_file:\n      - web.env\n      - path: local.env\n        required: false\n";
        let tmp = repo(&[GITIGNORE, ("docker-compose.yml", compose)]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["docker-compose.yml reads web.env, which is missing, so it is not sent."]
        );
        // Missing wins over ignored: a fresh worktree has neither.
        let compose = "services:\n  web:\n    ports: [\"3000\"]\n    env_file: .env\n";
        let tmp = repo(&[GITIGNORE, ("compose.yaml", compose)]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads .env, which is missing, so it is not sent."]
        );
    }

    #[test]
    fn the_root_env_is_warned_about_when_ignored_or_missing_and_needed() {
        // Ignored: compose reads it whatever the file says.
        let tmp = repo(&[GITIGNORE, ("compose.yaml", WEB), (".env", "A=1\n")]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads .env, which git ignores, so it is not sent."]
        );
        // Tracked: sent, no warning.
        git(tmp.path(), &["add", "-f", ".env"]);
        assert_eq!(plan(tmp.path()).unwrap().warnings, Vec::<String>::new());
        // Missing: only when the files use a variable.
        let tmp = repo(&[GITIGNORE, ("compose.yaml", WEB)]);
        assert_eq!(plan(tmp.path()).unwrap().warnings, Vec::<String>::new());
        let vars = "services:\n  web:\n    image: app:${TAG:-latest}\n    ports: [\"3000\"]\n";
        let tmp = repo(&[GITIGNORE, ("compose.yaml", vars)]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads .env, which is missing, so it is not sent."]
        );
        // A variable in the override file counts too.
        let over = "services:\n  web:\n    environment: [\"A=$HOME\"]\n";
        let tmp = repo(&[
            GITIGNORE,
            ("compose.yaml", WEB),
            ("compose.override.yaml", over),
        ]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads .env, which is missing, so it is not sent."]
        );
    }

    #[test]
    fn a_missing_file_is_warned_about_when_any_reference_needs_it() {
        // An optional env_file .env does not hide the root .env the
        // variable needs.
        let compose = "services:\n  web:\n    image: app:${TAG:-latest}\n    ports: [\"3000\"]\n    env_file:\n      - path: .env\n        required: false\n";
        let tmp = repo(&[GITIGNORE, ("compose.yaml", compose)]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads .env, which is missing, so it is not sent."]
        );
        // Nor does it hide a required reference to the same file, once.
        let compose = "services:\n  web:\n    ports: [\"3000\"]\n    env_file:\n      - path: web.env\n        required: false\n  api:\n    env_file: [web.env, ./web.env]\n";
        let tmp = repo(&[GITIGNORE, ("compose.yaml", compose)]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec!["compose.yaml reads web.env, which is missing, so it is not sent."]
        );
    }

    #[test]
    fn each_file_is_warned_about_once_naming_the_compose_file_that_reads_it() {
        let main = "services:\n  web:\n    ports: [\"3000\"]\n    env_file: ./.env\n  api:\n    env_file: [.env, ../shared.env]\n";
        let over = "services:\n  web:\n    env_file: [web.secret, ../shared.env, /etc/app.env]\n";
        let tmp = repo(&[
            GITIGNORE,
            ("compose.yaml", main),
            ("compose.override.yaml", over),
            (".env", ""),
            ("web.secret", ""),
        ]);
        assert_eq!(
            plan(tmp.path()).unwrap().warnings,
            vec![
                "compose.yaml reads ./.env, which git ignores, so it is not sent.",
                "compose.yaml reads ../shared.env, which is outside the worktree, so it is not sent.",
                "compose.override.yaml reads web.secret, which git ignores, so it is not sent.",
                "compose.override.yaml reads /etc/app.env, which is outside the worktree, so it is not sent.",
            ]
        );
    }

    #[test]
    fn a_port_variable_comes_from_the_env_file_that_is_sent() {
        let compose = "services:\n  web:\n    ports: [\"${PORT:-3000}\"]\n";
        // Sent (git does not ignore it): compose on the machine reads it.
        let tmp = repo(&[("compose.yaml", compose), (".env", "PORT=4000\n")]);
        assert_eq!(plan(tmp.path()).unwrap().target, 4000);
        // Not sent: the machine has no .env, so the default holds.
        let tmp = repo(&[GITIGNORE, ("compose.yaml", compose), (".env", "PORT=4000\n")]);
        assert_eq!(plan(tmp.path()).unwrap().target, 3000);
        // No default needed when the sent .env has it; the label too.
        let label = "services:\n  web:\n    labels: [\"openorchestra.port=$WEB_PORT\"]\n";
        let tmp = repo(&[("compose.yaml", label), (".env", "WEB_PORT=5000\n")]);
        assert_eq!(plan(tmp.path()).unwrap().target, 5000);
    }

    #[test]
    fn an_empty_value_takes_the_default_only_with_a_colon() {
        let env = sent_env("PORT=\n");
        assert_eq!(interpolate_in("${PORT:-3000}", &env), ("3000".to_string(), vec![]));
        assert_eq!(interpolate_in("${PORT-3000}", &env), (String::new(), vec![]));
        // Unset: both take the default.
        let env = sent_env("OTHER=1\n");
        assert_eq!(interpolate_in("${PORT-3000}", &env), ("3000".to_string(), vec![]));
        // So an empty port from - is no port, and says so.
        let compose = "services:\n  web:\n    ports: [\"${PORT-3000}\"]\n";
        let tmp = repo(&[("compose.yaml", compose), (".env", "PORT=\n")]);
        assert_eq!(
            plan(tmp.path()).unwrap_err().to_string(),
            "the port of service web is \"${PORT-3000}\", which is not a port."
        );
    }

    #[test]
    fn the_env_file_reads_as_compose_reads_it() {
        let env = sent_env(
            "# a comment\n\nexport A=1\nB = two words # note\nC='lit $X'\nD=\"q\\\"d\"\nA=3\nE=${A}\nF=\"open\n",
        );
        let get = |k: &str| env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("A"), Some(Some("3".into())));
        assert_eq!(get("B"), Some(Some("two words".into())));
        assert_eq!(get("C"), Some(Some("lit $X".into())));
        assert_eq!(get("D"), Some(Some("q\"d".into())));
        // Values openOrchestra cannot read stay unread: a variable in an
        // unquoted or double-quoted value, an unclosed quote.
        assert_eq!(get("E"), Some(None));
        assert_eq!(get("F"), Some(None));
        assert_eq!(
            interpolate_in("${E:-1}", &env),
            (HOLE.to_string(), vec!["${E:-1}".to_string()])
        );
    }

    #[test]
    fn git_failing_says_which_file_it_could_not_check() {
        // Not a git repository: git exits 128.
        let tmp = worktree(&[("compose.yaml", WEB), (".env", "A=1\n")]);
        let warnings = plan(tmp.path()).unwrap().warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(
                "compose.yaml reads .env, and git could not tell whether it is sent: "
            ),
            "{warnings:?}"
        );
        assert!(
            warnings[0].len()
                > "compose.yaml reads .env, and git could not tell whether it is sent: ".len()
        );
    }

    #[test]
    fn a_whole_plan_from_disk() {
        let compose = "services:\n  web:\n    build: .\n    ports: [\"3000:3000\"]\n    env_file: .env\n  db:\n    image: pg\n    ports: [\"5432:5432\"]\n    labels: [\"other=1\"]\n";
        let over = "services:\n  web:\n    labels: {openorchestra.port: \"3000\"}\n";
        let tmp = repo(&[
            GITIGNORE,
            ("compose.yaml", compose),
            ("compose.override.yaml", over),
            (".env", ""),
        ]);
        assert_eq!(
            plan(tmp.path()).unwrap(),
            ComposePlan {
                files: vec!["compose.yaml".into(), "compose.override.yaml".into()],
                service: "web".into(),
                target: 3000,
                override_yaml: "services:\n  \"db\":\n    ports: !reset []\n  \"web\":\n    ports: !override\n      - \"127.0.0.1::3000\"\n".into(),
                warnings: vec!["compose.yaml reads .env, which git ignores, so it is not sent.".into()],
            }
        );
    }
}
