//! Normalize agent transcripts and shell logs into entries for the web app.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const TEXT_CAP: usize = 64 * 1024;
const THINKING_CAP: usize = 4096;
const RESULT_CAP: usize = 64 * 1024;
const SUMMARY_CAP: usize = 80;
const MARKER: &str = "…[truncated]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptKind {
    ClaudeCode,
    Codex,
    OpenCode,
    Pi,
    /// An Agent Client Protocol `session/update` log, one JSON-RPC
    /// notification per line (Grok's `updates.jsonl`).
    Acp,
    /// A shell tab's command log (see `crate::shell`).
    Shell,
}

impl TranscriptKind {
    pub fn from_agent_kind(kind: &str) -> Option<TranscriptKind> {
        match kind {
            "codex" => Some(TranscriptKind::Codex),
            "opencode" => Some(TranscriptKind::OpenCode),
            "claude-code" => Some(TranscriptKind::ClaudeCode),
            "pi" => Some(TranscriptKind::Pi),
            "grok" => Some(TranscriptKind::Acp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    User,
    Assistant,
    Thinking,
    Tool,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Pending,
    Ok,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolLine {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub status: ToolStatus,
    /// The tool's ACP kind (`execute`, `read`, `edit`, `search`, `fetch`,
    /// `think`, …), for agents that report one; the phone picks the tool's
    /// icon from it before trying the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
}

/// Cut `s` to at most `max` bytes on a char boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn capped(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}{MARKER}", cut(s, max))
    }
}

fn parse_lines(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(Value::is_object)
        .collect()
}

/// Records on the active branch, oldest first. `start_ok` picks branch tips;
/// the last such record is the tip. `parent_of` is followed through every
/// record.
fn active_branch<'a>(
    records: &'a [Value],
    id_key: &str,
    parent_of: impl Fn(&'a Value) -> Option<&'a str>,
    start_ok: impl Fn(&Value) -> bool,
) -> Vec<&'a Value> {
    let mut by_id: HashMap<&str, &Value> = HashMap::new();
    for r in records {
        if let Some(id) = r[id_key].as_str() {
            by_id.insert(id, r);
        }
    }
    let Some(tip) = records.iter().rev().find(|r| start_ok(r)) else {
        return Vec::new();
    };
    let mut out = vec![tip];
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cur = tip;
    while let Some(parent) = parent_of(cur) {
        if !seen.insert(parent) {
            break;
        }
        match by_id.get(parent) {
            Some(p) => {
                out.push(p);
                cur = p;
            }
            None => break,
        }
    }
    out.reverse();
    out
}

pub fn parse_entries(kind: TranscriptKind, text: &str, cwd: Option<&Path>) -> Vec<Entry> {
    if kind == TranscriptKind::Shell {
        return crate::shell::parse_entries(text);
    }
    let records = parse_lines(text);
    match kind {
        TranscriptKind::ClaudeCode => claude_entries(&records, cwd),
        TranscriptKind::Codex => codex_entries(&records, cwd),
        TranscriptKind::OpenCode => records
            .into_iter()
            .filter_map(|record| serde_json::from_value(record).ok())
            .collect(),
        TranscriptKind::Pi => pi_entries(&records, cwd),
        TranscriptKind::Acp => acp_entries(&records, cwd),
        TranscriptKind::Shell => unreachable!("handled above"),
    }
}

fn text_entry(id: String, kind: EntryKind, text: &str, at: Option<String>) -> Option<Entry> {
    if text.trim().is_empty() {
        return None;
    }
    Some(Entry {
        id,
        kind,
        text: Some(capped(text, TEXT_CAP)),
        tool: None,
        duration_ms: None,
        at,
    })
}

fn notice_entry(id: String, text: &str, at: Option<String>) -> Entry {
    Entry {
        id,
        kind: EntryKind::Notice,
        text: Some(text.to_string()),
        tool: None,
        duration_ms: None,
        at,
    }
}

fn thinking_entry(
    id: String,
    thinking: &str,
    duration_ms: Option<u64>,
    at: Option<String>,
) -> Entry {
    let text = if thinking.trim().is_empty() {
        None
    } else {
        Some(capped(thinking, THINKING_CAP))
    };
    Entry {
        id,
        kind: EntryKind::Thinking,
        text,
        tool: None,
        duration_ms,
        at,
    }
}

fn tool_entry(id: String, tool: ToolLine, at: Option<String>) -> Entry {
    Entry {
        id,
        kind: EntryKind::Tool,
        text: None,
        tool: Some(tool),
        duration_ms: None,
        at,
    }
}

fn status_of(results: &HashMap<String, bool>, tool_id: &str) -> ToolStatus {
    match results.get(tool_id) {
        None => ToolStatus::Pending,
        Some(true) => ToolStatus::Error,
        Some(false) => ToolStatus::Ok,
    }
}

fn claude_blocks(record: &Value) -> Vec<Value> {
    match &record["message"]["content"] {
        Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

fn is_compact_boundary(r: &Value) -> bool {
    r["type"] == "system" && r["subtype"] == "compact_boundary"
}

/// Tags Claude Code wraps around slash commands and `!` shell commands in
/// user records, and (below) around their output.
const MARKUP_TAGS: [&str; 5] = [
    "command-name",
    "command-message",
    "command-args",
    "local-command-caveat",
    "bash-input",
];
const OUTPUT_TAGS: [&str; 4] = [
    "local-command-stdout",
    "local-command-stderr",
    "bash-stdout",
    "bash-stderr",
];

/// The text inside the first `<tag>…</tag>` in `s`.
fn tag_text<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = s.find(&open)? + open.len();
    let len = s[start..].find(&close)?;
    Some(s[start..start + len].trim())
}

/// User text that is Claude Code command markup, not a prompt: `None` for a
/// plain prompt, `Some(None)` to drop it, `Some(Some(notice))` to show it as
/// a notice. Only text that starts with a known tag counts, so a prompt
/// quoting a tag stays a prompt.
fn command_markup(text: &str) -> Option<Option<String>> {
    let t = text.trim_start();
    let known = MARKUP_TAGS
        .iter()
        .chain(OUTPUT_TAGS.iter())
        .any(|tag| t.starts_with(&format!("<{tag}>")));
    if !known {
        return None;
    }
    if let Some(name) = tag_text(t, "command-name") {
        let args = tag_text(t, "command-args").unwrap_or_default();
        let line = if args.is_empty() {
            name.to_string()
        } else {
            format!("{name} {args}")
        };
        return Some(Some(clip(line.lines().next().unwrap_or_default())));
    }
    if let Some(cmd) = tag_text(t, "bash-input") {
        return Some(Some(clip(&format!(
            "! {}",
            cmd.lines().next().unwrap_or_default()
        ))));
    }
    let out = OUTPUT_TAGS
        .iter()
        .filter_map(|tag| tag_text(t, tag))
        .find(|o| !o.is_empty())
        .and_then(|o| o.lines().map(str::trim).find(|l| !l.is_empty()));
    Some(out.map(clip))
}

/// A message the user typed while Claude was working, delivered mid-turn
/// (`{"type":"attachment","attachment":{"type":"queued_command",
/// "prompt":…,"origin":{"kind":"human"}}}`), as the user's entry. Queued
/// notifications from tools (other origins) are not the user's.
fn queued_message(r: &Value) -> Option<Entry> {
    let a = &r["attachment"];
    if r["type"] != "attachment" || a["type"] != "queued_command" || a["origin"]["kind"] != "human"
    {
        return None;
    }
    let text = match &a["prompt"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let id = format!("{}:queued", r["uuid"].as_str().unwrap_or_default());
    let at = a["timestamp"]
        .as_str()
        .or_else(|| r["timestamp"].as_str())
        .map(str::to_string);
    text_entry(id, EntryKind::User, &text, at)
}

fn claude_entries(records: &[Value], cwd: Option<&Path>) -> Vec<Entry> {
    let mut results: HashMap<String, bool> = HashMap::new();
    for r in records {
        if r["type"] == "user" {
            for b in claude_blocks(r) {
                if b["type"] == "tool_result" {
                    if let Some(id) = b["tool_use_id"].as_str() {
                        results.insert(id.to_string(), b["is_error"].as_bool().unwrap_or(false));
                    }
                }
            }
        }
    }
    let branch = active_branch(
        records,
        "uuid",
        // A compaction boundary cuts `parentUuid`; `logicalParentUuid` keeps
        // the history before it reachable.
        |r| {
            r["parentUuid"].as_str().or_else(|| {
                is_compact_boundary(r)
                    .then(|| r["logicalParentUuid"].as_str())
                    .flatten()
            })
        },
        |r| (r["type"] == "user" || r["type"] == "assistant") && r["isSidechain"] != true,
    );
    let mut out = Vec::new();
    for r in branch {
        let role = r["type"].as_str().unwrap_or_default();
        if is_compact_boundary(r) {
            let id = format!("{}:compact", r["uuid"].as_str().unwrap_or_default());
            let at = r["timestamp"].as_str().map(str::to_string);
            out.push(notice_entry(id, "Conversation compacted", at));
            continue;
        }
        // A message typed while Claude was working is often handed to it
        // mid-turn as a `queued_command` attachment, never as a user record.
        if let Some(entry) = queued_message(r) {
            out.push(entry);
            continue;
        }
        // The post-compaction summary is written as a user record; it is for
        // the model, not the reader (and names the transcript's path).
        if (role != "user" && role != "assistant")
            || r["isSidechain"] == true
            || r["isMeta"] == true
            || r["isCompactSummary"] == true
            || r["isVisibleInTranscriptOnly"] == true
        {
            continue;
        }
        let uuid = r["uuid"].as_str().unwrap_or_default();
        let at = r["timestamp"].as_str().map(str::to_string);
        for (i, b) in claude_blocks(r).iter().enumerate() {
            let id = format!("{uuid}:{i}");
            let entry = match b["type"].as_str().unwrap_or_default() {
                "text" if role == "user" => {
                    let text = b["text"].as_str().unwrap_or_default();
                    match command_markup(text) {
                        Some(Some(notice)) => Some(notice_entry(id, &notice, at.clone())),
                        Some(None) => None,
                        None => text_entry(id, EntryKind::User, text, at.clone()),
                    }
                }
                "text" => text_entry(
                    id,
                    EntryKind::Assistant,
                    b["text"].as_str().unwrap_or_default(),
                    at.clone(),
                ),
                "thinking" if role == "assistant" => Some(thinking_entry(
                    id,
                    b["thinking"].as_str().unwrap_or_default(),
                    r["thinkingDurationMs"].as_u64(),
                    at.clone(),
                )),
                "tool_use" if role == "assistant" => {
                    let tid = b["id"].as_str().unwrap_or_default();
                    Some(tool_entry(
                        id,
                        ToolLine {
                            id: tid.to_string(),
                            name: b["name"].as_str().unwrap_or_default().to_string(),
                            summary: tool_summary(
                                b["name"].as_str().unwrap_or_default(),
                                &b["input"],
                                cwd,
                            ),
                            status: status_of(&results, tid),
                            kind: None,
                        },
                        at.clone(),
                    ))
                }
                "image" => Some(notice_entry(id, "[image]", at.clone())),
                _ => None,
            };
            out.extend(entry);
        }
    }
    out
}

fn codex_entries(records: &[Value], cwd: Option<&Path>) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut tools = HashMap::<&str, usize>::new();
    // Current Codex emits completed UI items alongside raw model messages.
    // Only the UI item identifies a real user prompt (the model also receives
    // environment and instruction messages with role=user).
    let completed_ids: HashSet<&str> = records
        .iter()
        .filter(|r| {
            r["type"] == "event_msg"
                && r["payload"]["type"] == "item_completed"
                && r["payload"]["item"]["type"] == "AgentMessage"
        })
        .filter_map(|r| r["payload"]["item"]["id"].as_str())
        .collect();
    let has_assistant_events = records
        .iter()
        .any(|r| r["type"] == "event_msg" && r["payload"]["type"] == "agent_message");
    for (index, r) in records.iter().enumerate() {
        let p = &r["payload"];
        let at = r["timestamp"].as_str().map(str::to_owned);
        let id = format!("codex:{}:{index}", at.as_deref().unwrap_or_default());
        match (r["type"].as_str(), p["type"].as_str()) {
            (Some("response_item"), Some("message"))
                if p["role"] == "assistant"
                    && !has_assistant_events
                    && !p["id"]
                        .as_str()
                        .is_some_and(|id| completed_ids.contains(id)) =>
            {
                for (i, part) in p["content"].as_array().into_iter().flatten().enumerate() {
                    if part["type"] == "output_text" {
                        out.extend(text_entry(
                            format!("{id}:{i}"),
                            EntryKind::Assistant,
                            part["text"].as_str().unwrap_or_default(),
                            at.clone(),
                        ));
                    }
                }
            }
            (Some("event_msg"), Some("item_completed")) => {
                let item = &p["item"];
                let kind = match item["type"].as_str() {
                    Some("UserMessage") => EntryKind::User,
                    Some("AgentMessage") => EntryKind::Assistant,
                    _ => continue,
                };
                let id = item["id"].as_str().unwrap_or(&id);
                for (i, part) in item["content"].as_array().into_iter().flatten().enumerate() {
                    if matches!(part["type"].as_str(), Some("text" | "Text")) {
                        out.extend(text_entry(
                            format!("{id}:{i}"),
                            kind,
                            part["text"].as_str().unwrap_or_default(),
                            at.clone(),
                        ));
                    }
                }
            }
            (Some("response_item"), Some("reasoning")) => {
                out.push(thinking_entry(id, "", None, at));
            }
            (Some("event_msg"), Some("user_message" | "agent_message")) => {
                let kind = if p["type"] == "user_message" {
                    EntryKind::User
                } else {
                    EntryKind::Assistant
                };
                out.extend(text_entry(
                    id,
                    kind,
                    p["message"].as_str().unwrap_or_default(),
                    at,
                ));
            }
            (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                let (Some(tid), Some(name)) = (p["call_id"].as_str(), p["name"].as_str()) else {
                    continue;
                };
                let summary = match codex_exec_input(p) {
                    Some(input) => clip(input.trim_start().lines().next().unwrap_or_default()),
                    None => tool_summary(name, &codex_tool_arguments(p), cwd),
                };
                tools.insert(tid, out.len());
                out.push(tool_entry(
                    tid.into(),
                    ToolLine {
                        id: tid.into(),
                        name: name.into(),
                        summary,
                        status: ToolStatus::Pending,
                        kind: None,
                    },
                    at,
                ));
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                if let Some(tool) = p["call_id"]
                    .as_str()
                    .and_then(|id| tools.get(id))
                    .and_then(|&ix| out[ix].tool.as_mut())
                {
                    tool.status = ToolStatus::Ok;
                }
            }
            _ => {}
        }
    }
    out
}

fn pi_blocks(message: &Value) -> Vec<Value> {
    match &message["content"] {
        Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

fn codex_tool_arguments(call: &Value) -> Value {
    call["arguments"]
        .as_str()
        .and_then(|args| serde_json::from_str(args).ok())
        .unwrap_or(Value::Null)
}

fn codex_exec_input(call: &Value) -> Option<String> {
    let name = call["name"].as_str()?;
    let name = name.strip_prefix("functions.").unwrap_or(name);
    if !matches!(name, "exec" | "exec_command") {
        return None;
    }
    let input = match call["type"].as_str()? {
        "custom_tool_call" => call["input"].as_str()?.to_owned(),
        "function_call" => {
            let args = codex_tool_arguments(call);
            ["cmd", "command", "code"]
                .iter()
                .filter_map(|key| args[*key].as_str())
                .find(|input| !input.trim().is_empty())?
                .to_owned()
        }
        _ => return None,
    };
    (!input.trim().is_empty()).then_some(input)
}

fn pi_entries(records: &[Value], cwd: Option<&Path>) -> Vec<Entry> {
    let mut results: HashMap<String, bool> = HashMap::new();
    for r in records {
        if r["type"] == "message" && r["message"]["role"] == "toolResult" {
            if let Some(id) = r["message"]["toolCallId"].as_str() {
                results.insert(
                    id.to_string(),
                    r["message"]["isError"].as_bool().unwrap_or(false),
                );
            }
        }
    }
    let branch = active_branch(
        records,
        "id",
        |r| r["parentId"].as_str(),
        |r| r["type"] == "message",
    );
    let mut out = Vec::new();
    for r in branch {
        if r["type"] != "message" {
            continue;
        }
        let role = r["message"]["role"].as_str().unwrap_or_default();
        if role != "user" && role != "assistant" {
            continue;
        }
        let rid = r["id"].as_str().unwrap_or_default();
        let at = r["timestamp"].as_str().map(str::to_string);
        for (i, b) in pi_blocks(&r["message"]).iter().enumerate() {
            let id = format!("{rid}:{i}");
            let entry = match b["type"].as_str().unwrap_or_default() {
                "text" => {
                    let kind = if role == "user" {
                        EntryKind::User
                    } else {
                        EntryKind::Assistant
                    };
                    text_entry(id, kind, b["text"].as_str().unwrap_or_default(), at.clone())
                }
                "thinking" if role == "assistant" => Some(thinking_entry(
                    id,
                    b["thinking"].as_str().unwrap_or_default(),
                    None,
                    at.clone(),
                )),
                "toolCall" if role == "assistant" => {
                    let tid = b["id"].as_str().unwrap_or_default();
                    let name = b["name"].as_str().unwrap_or_default();
                    Some(tool_entry(
                        id,
                        ToolLine {
                            id: tid.to_string(),
                            name: name.to_string(),
                            summary: tool_summary(name, &b["arguments"], cwd),
                            status: status_of(&results, tid),
                            kind: None,
                        },
                        at.clone(),
                    ))
                }
                "image" => Some(notice_entry(id, "[image]", at.clone())),
                _ => None,
            };
            out.extend(entry);
        }
    }
    out
}

/// The `update` of an ACP `session/update` notification (or Grok's
/// `_x.ai/session/update` extension).
fn acp_update(r: &Value) -> Option<&Value> {
    match r["method"].as_str()? {
        "session/update" | "_x.ai/session/update" => {
            Some(&r["params"]["update"]).filter(|u| u.is_object())
        }
        _ => None,
    }
}

/// A line's `timestamp_us` as RFC 3339.
fn acp_at(r: &Value) -> Option<String> {
    let us = r["timestamp_us"].as_i64()?;
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(us) * 1000)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// A chunk's text: `content` is one content block (`{"type":"text",…}`).
fn acp_text(update: &Value) -> &str {
    update["content"]["text"].as_str().unwrap_or_default()
}

/// What a tool call and its updates say about it, by `toolCallId`.
#[derive(Default)]
struct AcpTool<'a> {
    /// The ACP kind (`execute`, `read`, `edit`, …): sent on the call or on
    /// one of its updates (Grok sends it on the first update).
    kind: Option<&'a str>,
    /// Whether `kind` is the standard ACP one rather than Grok's metadata.
    standard_kind: bool,
    /// The latest status (`pending`, `in_progress`, `completed`, `failed`).
    status: Option<&'a str>,
    /// The first non-empty `rawInput`, preferring the call's own.
    input: Option<&'a Value>,
}

fn acp_tools(records: &[Value]) -> HashMap<&str, AcpTool<'_>> {
    let mut tools: HashMap<&str, AcpTool> = HashMap::new();
    for r in records {
        let Some(u) = acp_update(r) else { continue };
        if !matches!(
            u["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            continue;
        }
        let Some(id) = u["toolCallId"].as_str() else {
            continue;
        };
        let t = tools.entry(id).or_default();
        // Grok sends the standard `kind` on its first update; until then its
        // own tool metadata stands in (it may say `write` where ACP says
        // `edit`, so the standard one replaces it).
        let kind = u["kind"].as_str().filter(|k| !k.is_empty());
        if kind.is_some() && !t.standard_kind {
            t.kind = kind;
            t.standard_kind = true;
        } else if t.kind.is_none() {
            t.kind = u["_meta"]["x.ai/tool"]["kind"]
                .as_str()
                .filter(|k| !k.is_empty());
        }
        if let Some(status) = u["status"].as_str() {
            t.status = Some(status);
        }
        let input = &u["rawInput"];
        if t.input.is_none() && input.as_object().is_some_and(|o| !o.is_empty()) {
            t.input = Some(input);
        }
    }
    tools
}

/// [`tool_summary`], first trying the `rawInput` keys ACP tools use under
/// names the existing rules don't know ("Run Command", "read_file", …).
fn acp_summary(name: &str, kind: Option<&str>, input: &Value, cwd: Option<&Path>) -> String {
    let s = |k: &str| input[k].as_str().filter(|v| !v.trim().is_empty());
    // A search names what it looked for, not the folder it looked in.
    let searched = (kind == Some("search"))
        .then(|| {
            s("pattern")
                .map(|p| clip(&format!("\"{p}\"")))
                .or_else(|| s("query").map(clip))
        })
        .flatten();
    let known = if searched.is_some() {
        searched
    } else if let Some(c) = s("command") {
        Some(clip(c.trim_start().lines().next().unwrap_or_default()))
    } else if let Some(p) = s("file_path")
        .or_else(|| s("path"))
        .or_else(|| s("target_file"))
    {
        Some(clip(&rel_path(p, cwd)))
    } else if let Some(p) = s("pattern") {
        Some(clip(&format!("\"{p}\"")))
    } else if let Some(q) = s("query") {
        Some(clip(q))
    } else {
        s("url").map(host_of)
    };
    known.unwrap_or_else(|| tool_summary(name, input, cwd))
}

/// An Agent Client Protocol `session/update` log as entries: user, agent
/// and thought chunks (consecutive ones of a kind merged), tool calls with
/// the status of their latest update, and failed retries as notices.
/// Everything else (plans, hooks, turn ends, Grok's memory updates) is
/// skipped.
fn acp_entries(records: &[Value], cwd: Option<&Path>) -> Vec<Entry> {
    enum Item {
        Text {
            id: String,
            kind: EntryKind,
            text: String,
            at: Option<String>,
        },
        Done(Entry),
    }
    let tools = acp_tools(records);
    let mut items: Vec<Item> = Vec::new();
    let mut emitted: HashSet<&str> = HashSet::new();
    // The text item the previous line added to, when that line was a chunk:
    // only a chunk right after it, of the same kind, continues it.
    let mut open: Option<EntryKind> = None;
    for (index, r) in records.iter().enumerate() {
        let continues = open.take();
        let Some(u) = acp_update(r) else { continue };
        let id = || {
            r["params"]["_meta"]["eventId"]
                .as_str()
                .map_or_else(|| format!("acp:{index}"), str::to_string)
        };
        match u["sessionUpdate"].as_str().unwrap_or_default() {
            kind @ ("user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk") => {
                let kind = match kind {
                    "user_message_chunk" => EntryKind::User,
                    "agent_message_chunk" => EntryKind::Assistant,
                    _ => EntryKind::Thinking,
                };
                let chunk = acp_text(u);
                match items.last_mut() {
                    Some(Item::Text { kind: k, text, .. })
                        if continues == Some(kind) && *k == kind =>
                    {
                        text.push_str(chunk);
                    }
                    _ => items.push(Item::Text {
                        id: id(),
                        kind,
                        text: chunk.to_string(),
                        at: acp_at(r),
                    }),
                }
                open = Some(kind);
            }
            "tool_call" => {
                let Some(tid) = u["toolCallId"].as_str() else {
                    continue;
                };
                // ACP lets an agent send a call again; the first one places it.
                if !emitted.insert(tid) {
                    continue;
                }
                let t = tools.get(tid);
                let name = u["_meta"]["x.ai/tool"]["label"]
                    .as_str()
                    .or_else(|| u["title"].as_str())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or("Tool");
                let input = t.and_then(|t| t.input).unwrap_or(&Value::Null);
                let kind = t.and_then(|t| t.kind);
                let status = match t.and_then(|t| t.status) {
                    Some("completed") => ToolStatus::Ok,
                    Some("failed") => ToolStatus::Error,
                    _ => ToolStatus::Pending,
                };
                items.push(Item::Done(tool_entry(
                    id(),
                    ToolLine {
                        id: tid.to_string(),
                        name: name.to_string(),
                        summary: acp_summary(name, kind, input, cwd),
                        status,
                        kind: kind.map(str::to_string),
                    },
                    acp_at(r),
                )));
            }
            "retry_state" if u["type"] == "failed" => {
                let message = u["message"]
                    .as_str()
                    .filter(|m| !m.trim().is_empty())
                    .unwrap_or("The request failed");
                items.push(Item::Done(notice_entry(
                    id(),
                    &capped(message, THINKING_CAP),
                    acp_at(r),
                )));
            }
            _ => {}
        }
    }
    items
        .into_iter()
        .filter_map(|item| match item {
            Item::Done(e) => Some(e),
            Item::Text {
                id,
                kind: EntryKind::Thinking,
                text,
                at,
            } => (!text.trim().is_empty()).then(|| thinking_entry(id, &text, None, at)),
            Item::Text { id, kind, text, at } => text_entry(id, kind, &text, at),
        })
        .collect()
}

/// An ACP tool's result: the content of its last update that finished it
/// (`completed` or `failed`), and for an `execute` tool the command it ran.
/// `None` while it is still pending or running.
fn acp_tool_result(text: &str, tool_id: &str) -> Option<ToolResult> {
    let records = parse_lines(text);
    let t = acp_tools(&records).remove(tool_id)?;
    let last = records
        .iter()
        .rev()
        .filter_map(acp_update)
        .filter(|u| u["sessionUpdate"] == "tool_call_update" || u["sessionUpdate"] == "tool_call")
        .find(|u| {
            u["toolCallId"] == tool_id
                && matches!(u["status"].as_str(), Some("completed" | "failed"))
        })?;
    let input = (t.kind == Some("execute"))
        .then(|| t.input.and_then(|i| i["command"].as_str()))
        .flatten()
        .map(|c| capped(c, RESULT_CAP));
    let full = last["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match item["type"].as_str() {
            Some("content") => item["content"]["text"].as_str().map(str::to_string),
            Some("text") => item["text"].as_str().map(str::to_string),
            Some("diff") => {
                let path = item["path"].as_str().unwrap_or_default();
                let new = item["newText"].as_str().unwrap_or_default();
                Some(format!("{path}\n{new}"))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(ToolResult {
        text: cut(&full, RESULT_CAP).to_string(),
        is_error: last["status"] == "failed",
        truncated: full.len() > RESULT_CAP,
        input,
    })
}

/// Full result text and, where available, the executed input, capped separately.
pub fn tool_result(kind: TranscriptKind, text: &str, tool_id: &str) -> Option<ToolResult> {
    if kind == TranscriptKind::Shell {
        return crate::shell::tool_result(text, tool_id);
    }
    if kind == TranscriptKind::Acp {
        return acp_tool_result(text, tool_id);
    }
    let mut input = None;
    for r in parse_lines(text) {
        let (content, is_error) = match kind {
            TranscriptKind::OpenCode => {
                if r["tool"]["id"] == tool_id {
                    return serde_json::from_value(r["result"].clone()).ok();
                }
                continue;
            }
            TranscriptKind::Codex => {
                let p = &r["payload"];
                if r["type"] != "response_item" || p["call_id"] != tool_id {
                    continue;
                }
                if !matches!(
                    p["type"].as_str(),
                    Some("function_call_output" | "custom_tool_call_output")
                ) {
                    input = codex_exec_input(p).map(|input| capped(&input, RESULT_CAP));
                    continue;
                }
                (p["output"].clone(), false)
            }
            TranscriptKind::ClaudeCode => {
                if r["type"] != "user" {
                    continue;
                }
                let Some(b) = claude_blocks(&r)
                    .into_iter()
                    .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == tool_id)
                else {
                    continue;
                };
                (
                    b["content"].clone(),
                    b["is_error"].as_bool().unwrap_or(false),
                )
            }
            TranscriptKind::Pi => {
                if r["type"] != "message"
                    || r["message"]["role"] != "toolResult"
                    || r["message"]["toolCallId"] != tool_id
                {
                    continue;
                }
                (
                    r["message"]["content"].clone(),
                    r["message"]["isError"].as_bool().unwrap_or(false),
                )
            }
            TranscriptKind::Acp | TranscriptKind::Shell => unreachable!("handled above"),
        };
        let full = result_text(&content);
        let truncated = full.len() > RESULT_CAP;
        return Some(ToolResult {
            text: cut(&full, RESULT_CAP).to_string(),
            is_error,
            truncated,
            input,
        });
    }
    None
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(str::to_string),
                Some("image") => Some("[image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn clip(s: &str) -> String {
    if s.chars().count() > SUMMARY_CAP {
        let head: String = s.chars().take(SUMMARY_CAP).collect();
        format!("{head}…")
    } else {
        s.to_string()
    }
}

fn rel_path(p: &str, cwd: Option<&Path>) -> String {
    if let Some(cwd) = cwd {
        if let Ok(rest) = Path::new(p).strip_prefix(cwd) {
            return rest.to_string_lossy().into_owned();
        }
    }
    p.to_string()
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#', ':'])
        .next()
        .unwrap_or(rest)
        .to_string()
}

/// One-line, human summary of a tool call's input.
pub fn tool_summary(name: &str, input: &Value, cwd: Option<&Path>) -> String {
    let s = |k: &str| input[k].as_str();
    let lower = name.to_ascii_lowercase();
    let known = match lower.as_str() {
        "edit" | "write" | "read" | "multiedit" | "notebookedit" => s("file_path")
            .or_else(|| s("path"))
            .map(|p| clip(&rel_path(p, cwd))),
        "bash" => s("command").map(|c| clip(c.lines().next().unwrap_or_default())),
        "grep" | "glob" => s("pattern").map(|p| clip(&format!("\"{p}\""))),
        "webfetch" => s("url").map(host_of),
        "websearch" => s("query").map(clip),
        "task" | "agent" => s("description").map(clip),
        _ => None,
    };
    let summary = known.or_else(|| {
        input.as_object().and_then(|obj| {
            obj.values()
                .find_map(Value::as_str)
                .map(|t| clip(t.lines().next().unwrap_or_default()))
        })
    });
    match summary {
        Some(s) if !s.trim().is_empty() => s,
        // No string input (TodoWrite's list) or a blank one: the tool's name.
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_queued_while_claude_works_show_as_the_users() {
        let log = r#"{"type":"user","uuid":"u1","parentUuid":null,"isSidechain":false,"timestamp":"2026-11-17T01:00:00Z","message":{"role":"user","content":"start"}}
{"type":"assistant","uuid":"a1","parentUuid":"u1","isSidechain":false,"timestamp":"2026-11-17T01:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Working."}]}}
{"type":"attachment","uuid":"q1","parentUuid":"a1","isSidechain":false,"timestamp":"2026-11-17T01:00:05Z","attachment":{"type":"queued_command","prompt":"then start the app","origin":{"kind":"human"},"timestamp":"2026-11-17T01:00:05Z"}}
{"type":"attachment","uuid":"q2","parentUuid":"q1","isSidechain":false,"timestamp":"2026-11-17T01:00:06Z","attachment":{"type":"queued_command","prompt":"<task-notification>done</task-notification>","origin":{"kind":"task"}}}
{"type":"assistant","uuid":"a2","parentUuid":"q2","isSidechain":false,"timestamp":"2026-11-17T01:00:07Z","message":{"role":"assistant","content":[{"type":"text","text":"Starting it."}]}}
"#;
        let e = parse_entries(TranscriptKind::ClaudeCode, log, None);
        let users: Vec<_> = e
            .iter()
            .filter(|e| e.kind == EntryKind::User)
            .map(|e| (e.text.as_deref().unwrap(), e.at.as_deref()))
            .collect();
        assert_eq!(
            users,
            vec![
                ("start", Some("2026-11-17T01:00:00Z")),
                ("then start the app", Some("2026-11-17T01:00:05Z")),
            ]
        );
        // In order, between Claude's replies.
        let texts: Vec<_> = e.iter().filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(
            texts,
            vec!["start", "Working.", "then start the app", "Starting it."]
        );
    }
    use serde_json::json;

    const CLAUDE: &str = include_str!("../tests/fixtures/claude-transcript.jsonl");
    const PI: &str = include_str!("../tests/fixtures/pi-session-v3.jsonl");

    #[test]
    fn claude_text_thinking_and_tools() {
        let e = parse_entries(TranscriptKind::ClaudeCode, CLAUDE, None);
        assert_eq!(e.len(), 5);
        assert_eq!(e[0].kind, EntryKind::User);
        assert_eq!(e[0].text.as_deref(), Some("fix the test"));
        assert_eq!(e[0].id, "u1:0");
        assert_eq!(e[1].kind, EntryKind::Thinking);
        assert_eq!(e[1].text, None);
        assert_eq!(e[1].duration_ms, Some(12000));
        let t = e[2].tool.as_ref().unwrap();
        assert_eq!(
            (t.name.as_str(), t.summary.as_str()),
            ("Bash", "cargo test -p oo-remote")
        );
        assert_eq!(t.status, ToolStatus::Ok);
        let t = e[3].tool.as_ref().unwrap();
        assert_eq!(
            (t.name.as_str(), t.summary.as_str()),
            ("Edit", "tests/server.rs")
        );
        assert_eq!(t.status, ToolStatus::Error);
        assert_eq!(e[4].kind, EntryKind::Assistant);
        assert_eq!(e[4].text.as_deref(), Some("Fixed."));
    }

    const COMPACT: &str = include_str!("../tests/fixtures/claude-compact.jsonl");

    fn shown(e: &[Entry]) -> Vec<(EntryKind, String)> {
        e.iter()
            .map(|e| {
                let t = e
                    .text
                    .clone()
                    .or_else(|| e.tool.as_ref().map(|t| t.summary.clone()))
                    .unwrap_or_default();
                (e.kind, t)
            })
            .collect()
    }

    #[test]
    fn compaction_shows_a_notice_keeps_history_and_hides_the_summary() {
        let e = parse_entries(TranscriptKind::ClaudeCode, COMPACT, None);
        assert!(
            e.iter()
                .all(|e| !e.text.as_deref().unwrap_or_default().contains(".jsonl")),
            "{e:?}"
        );
        let got = shown(&e);
        let n = |s: &str| (EntryKind::Notice, s.to_string());
        assert_eq!(
            got,
            [
                (EntryKind::User, "rename the widget".to_string()),
                (EntryKind::Assistant, "Renamed it.".to_string()),
                n("/compact"),
                n("Conversation compacted"),
                n("Compacted. ctrl+o to see full summary"),
                n("! git status"),
                n("On branch main"),
                (EntryKind::User, "now add a test".to_string()),
                (EntryKind::Tool, "TodoWrite".to_string()),
            ]
        );
        let ids: HashSet<_> = e.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), e.len(), "ids are unique");
    }

    #[test]
    fn compaction_without_the_earlier_history_still_shows_the_notice() {
        // The 8 MiB window may start after the boundary's logical parent.
        let tail: String = COMPACT.lines().skip(3).collect::<Vec<_>>().join("\n");
        let got = shown(&parse_entries(TranscriptKind::ClaudeCode, &tail, None));
        assert_eq!(
            got[0],
            (EntryKind::Notice, "Conversation compacted".to_string())
        );
        assert_eq!(got.len(), 6);
    }

    #[test]
    fn slash_command_markup_never_shows_raw_tags() {
        let rec = |c: &str| {
            json!({"type":"user","uuid":"u","parentUuid":null,"message":{"content":c}}).to_string()
        };
        let cases = [
            (
                "<command-message>review</command-message>\n<command-name>/review</command-name>\n<command-args>src/a.rs</command-args>",
                Some("/review src/a.rs"),
            ),
            ("<local-command-stdout></local-command-stdout>", None),
            ("<local-command-caveat>Caveat: ignore</local-command-caveat>", None),
            ("<bash-stderr>boom\nmore</bash-stderr>", Some("boom")),
        ];
        for (content, want) in cases {
            let e = parse_entries(TranscriptKind::ClaudeCode, &rec(content), None);
            assert_eq!(
                e.iter().filter_map(|e| e.text.as_deref()).next(),
                want,
                "{content}"
            );
            assert!(e.iter().all(|e| e.kind == EntryKind::Notice));
        }
        // A prompt that merely quotes a tag stays a prompt.
        let quoted = "why does <bash-input> show up?";
        let e = parse_entries(TranscriptKind::ClaudeCode, &rec(quoted), None);
        assert_eq!(e[0].kind, EntryKind::User);
        assert_eq!(e[0].text.as_deref(), Some(quoted));
    }

    #[test]
    fn thinking_text_is_capped() {
        let long = "x".repeat(5000);
        let line = json!({"type":"assistant","uuid":"a","parentUuid":null,
            "message":{"content":[{"type":"thinking","thinking":long}]}})
        .to_string();
        let e = parse_entries(TranscriptKind::ClaudeCode, &line, None);
        let t = e[0].text.as_ref().unwrap();
        assert_eq!(t.len(), 4096 + "…[truncated]".len());
        assert!(t.ends_with("…[truncated]"));
    }

    #[test]
    fn claude_skips_sidechain_meta_and_bookkeeping() {
        let lines = [
            r#"{"type":"attachment","uuid":"x1","parentUuid":null}"#,
            r#"{"type":"system","uuid":"x2","parentUuid":"x1"}"#,
            r#"{"type":"file-history-snapshot"}"#,
            r#"{"type":"user","uuid":"m1","parentUuid":"x2","isMeta":true,"message":{"content":"meta"}}"#,
            r#"{"type":"user","uuid":"s1","parentUuid":"m1","isSidechain":true,"message":{"content":"side"}}"#,
            r#"{"type":"user","uuid":"i1","parentUuid":"m1","message":{"content":[{"type":"image","source":{}}]}}"#,
        ]
        .join("\n");
        let e = parse_entries(TranscriptKind::ClaudeCode, &lines, None);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].kind, EntryKind::Notice);
        assert_eq!(e[0].text.as_deref(), Some("[image]"));
    }

    #[test]
    fn claude_tool_result_user_record_is_not_a_prompt() {
        let lines = r#"{"type":"user","uuid":"u","parentUuid":null,"message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"x"}]}}"#;
        assert!(parse_entries(TranscriptKind::ClaudeCode, lines, None).is_empty());
    }

    #[test]
    fn claude_follows_active_branch() {
        let lines = [
            r#"{"type":"user","uuid":"u1","parentUuid":null,"message":{"content":"go"}}"#,
            r#"{"type":"assistant","uuid":"old","parentUuid":"u1","message":{"content":[{"type":"text","text":"old"}]}}"#,
            r#"{"type":"assistant","uuid":"new","parentUuid":"u1","message":{"content":[{"type":"text","text":"new"}]}}"#,
        ]
        .join("\n");
        let e = parse_entries(TranscriptKind::ClaudeCode, &lines, None);
        let texts: Vec<_> = e.iter().filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(texts, ["go", "new"]);
    }

    #[test]
    fn pi_fixture_entries() {
        let e = parse_entries(TranscriptKind::Pi, PI, None);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].kind, EntryKind::User);
        assert_eq!(e[0].text.as_deref(), Some("run the probe"));
        assert_eq!(e[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
        assert_eq!(
            e[1].tool.as_ref().unwrap().summary,
            "echo harness-lifecycle-probe"
        );
        assert_eq!(e[2].kind, EntryKind::Assistant);
        assert_eq!(e[2].text.as_deref(), Some("Probe complete."));
        assert!(e.iter().all(|e| e.at.is_some()));
    }

    #[test]
    fn tool_summary_per_tool() {
        let cwd = Some(Path::new("/repo"));
        for n in ["Edit", "Write", "Read"] {
            assert_eq!(
                tool_summary(n, &json!({"file_path": "/repo/src/a.rs"}), cwd),
                "src/a.rs"
            );
        }
        assert_eq!(
            tool_summary("Bash", &json!({"command": "cargo test\nmore"}), None),
            "cargo test"
        );
        let long = "a".repeat(100);
        assert_eq!(
            tool_summary("Bash", &json!({"command": long}), None),
            format!("{}…", "a".repeat(80))
        );
        assert_eq!(
            tool_summary("Grep", &json!({"pattern": "send_keys"}), None),
            "\"send_keys\""
        );
        assert_eq!(
            tool_summary("WebFetch", &json!({"url": "https://docs.rs/x/y"}), None),
            "docs.rs"
        );
        assert_eq!(tool_summary("Mystery", &json!({"q": "abc"}), None), "abc");
        // No string input (or a blank one): the tool's name, never a blank line.
        assert_eq!(
            tool_summary("TodoWrite", &json!({"todos": [{"content": "x"}]}), None),
            "TodoWrite"
        );
        assert_eq!(
            tool_summary("Bash", &json!({"command": "  "}), None),
            "Bash"
        );
        assert_eq!(tool_summary("Mystery", &json!({}), None), "Mystery");
    }

    #[test]
    fn tool_result_is_capped() {
        let big = "y".repeat(200 * 1024);
        let line = json!({"type":"user","uuid":"u","parentUuid":null,"message":{"content":[
            {"type":"tool_result","tool_use_id":"t1","content":big}]}})
        .to_string();
        let r = tool_result(TranscriptKind::ClaudeCode, &line, "t1").unwrap();
        assert_eq!(r.text.len(), 64 * 1024);
        assert!(r.truncated);
        assert!(tool_result(TranscriptKind::ClaudeCode, &line, "nope").is_none());
        let p = tool_result(TranscriptKind::Pi, PI, "call_1").unwrap();
        assert_eq!(p.text, "harness-lifecycle-probe\n");
        assert!(!p.is_error && !p.truncated);
    }

    #[test]
    fn codex_messages_and_tools_exclude_internal_records() {
        let log = r#"{"type":"event_msg","payload":{"type":"user_message","message":"run checks"}}
{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"private setup"}]}}
{"type":"response_item","payload":{"type":"function_call","call_id":"call1","name":"exec_command","arguments":"{}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"call1","output":"passed"}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done"}]}}"#;
        let entries = parse_entries(TranscriptKind::Codex, log, None);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].text.as_deref(), Some("run checks"));
        assert_eq!(entries[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
        assert_eq!(entries[2].text.as_deref(), Some("Done"));
        assert_eq!(
            tool_result(TranscriptKind::Codex, log, "call1")
                .unwrap()
                .text,
            "passed"
        );
    }

    #[test]
    fn codex_exec_calls_show_the_input_and_the_result() {
        let log = r#"{"type":"response_item","payload":{"type":"custom_tool_call","call_id":"code","name":"exec","input":"\nconst x = 1;\ntext(x);"}}
{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"code","output":"1"}}
{"type":"response_item","payload":{"type":"function_call","call_id":"shell","name":"exec_command","arguments":"{\"workdir\":\"/tmp\",\"cmd\":\"cargo test\"}"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"shell","output":"passed"}}"#;
        let entries = parse_entries(TranscriptKind::Codex, log, None);
        for (index, id, preview, input, output) in [
            (0, "code", "const x = 1;", "\nconst x = 1;\ntext(x);", "1"),
            (1, "shell", "cargo test", "cargo test", "passed"),
        ] {
            let tool = entries[index].tool.as_ref().unwrap();
            assert_eq!(tool.status, ToolStatus::Ok);
            assert_eq!(tool.summary, preview);
            let detail = tool_result(TranscriptKind::Codex, log, id).unwrap();
            assert_eq!(detail.input.as_deref(), Some(input));
            assert_eq!(detail.text, output);
        }
    }

    const GROK: &str = include_str!("../tests/fixtures/grok-updates.jsonl");

    #[test]
    fn acp_entries_from_a_grok_session() {
        let e = parse_entries(
            TranscriptKind::Acp,
            GROK,
            Some(Path::new("/home/user/project")),
        );
        let got: Vec<_> = e
            .iter()
            .map(|e| match &e.tool {
                Some(t) => (
                    e.kind,
                    format!(
                        "{} | {} | {:?} | {}",
                        t.name,
                        t.summary,
                        t.status,
                        t.kind.as_deref().unwrap_or("-")
                    ),
                ),
                None => (e.kind, e.text.clone().unwrap_or_default()),
            })
            .collect();
        let t = |s: &str| (EntryKind::Tool, s.to_string());
        assert_eq!(
            got,
            [
                (EntryKind::User, "fix the failing test".to_string()),
                (
                    EntryKind::Thinking,
                    "The test expects the sum, so the sign is wrong.".to_string()
                ),
                (
                    EntryKind::Assistant,
                    "I will check the repository first.".to_string()
                ),
                t("Run Command | git status | Ok | execute"),
                t("Read | src/math.rs | Ok | read"),
                t("Edit | src/math.rs | Ok | edit"),
                t("Write | inside.txt | Error | edit"),
                (
                    EntryKind::Assistant,
                    "Fixed: `add` now returns the sum and the test passes.".to_string()
                ),
                (
                    EntryKind::Notice,
                    "API error (status 402 Payment Required): Grok Build usage balance exhausted"
                        .to_string()
                ),
                t("Run Command | cargo test | Pending | execute"),
            ]
        );
        // Ids are the events' own, times are RFC 3339, and a tool line keeps
        // the call's id for its result.
        assert_eq!(e[0].id, "sess-0001-2");
        assert!(
            e.iter()
                .all(|e| e.at.as_deref().is_some_and(|at| at.starts_with("2026-"))),
            "{e:?}"
        );
        assert_eq!(e[3].tool.as_ref().unwrap().id, "call-id0002-0");
        let ids: HashSet<_> = e.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.len(), e.len(), "ids are unique");
    }

    #[test]
    fn acp_merges_consecutive_chunks_of_one_kind() {
        let line = |n: usize, update: Value| {
            json!({"timestamp_us": 1_796_000_000_000_000_i64 + n as i64, "method": "session/update",
                "params": {"sessionId": "s", "update": update, "_meta": {"eventId": format!("e{n}")}}})
            .to_string()
        };
        let chunk = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
        let hook = json!({"sessionUpdate": "hook_execution", "event_name": "pre_tool_use"});
        let log = [
            line(1, chunk("agent_thought_chunk", "Reading ")),
            line(2, chunk("agent_thought_chunk", "the test.")),
            line(3, chunk("agent_message_chunk", "Hel")),
            line(4, chunk("agent_message_chunk", "lo.")),
            line(5, hook),
            line(6, chunk("agent_message_chunk", "Again.")),
            line(7, json!({"sessionUpdate": "unknown_thing"})),
            line(8, chunk("user_message_chunk", "next")),
        ]
        .join("\n");
        let e = parse_entries(TranscriptKind::Acp, &log, None);
        let got: Vec<_> = e
            .iter()
            .map(|e| (e.id.as_str(), e.kind, e.text.as_deref().unwrap_or_default()))
            .collect();
        assert_eq!(
            got,
            [
                ("e1", EntryKind::Thinking, "Reading the test."),
                ("e3", EntryKind::Assistant, "Hello."),
                ("e6", EntryKind::Assistant, "Again."),
                ("e8", EntryKind::User, "next"),
            ]
        );
    }

    #[test]
    fn acp_tool_name_falls_back_to_the_title_and_a_line_index_id() {
        let log = r#"{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"fetch","kind":"fetch","status":"pending","rawInput":{"url":"https://docs.rs/x"}}}}
{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress"}}}
{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"orphan","status":"completed"}}}"#;
        let e = parse_entries(TranscriptKind::Acp, log, None);
        assert_eq!(
            e.len(),
            1,
            "an update for a call outside the window adds nothing"
        );
        assert_eq!(e[0].id, "acp:0");
        let t = e[0].tool.as_ref().unwrap();
        assert_eq!(
            (
                t.name.as_str(),
                t.summary.as_str(),
                t.status,
                t.kind.as_deref()
            ),
            ("fetch", "docs.rs", ToolStatus::Pending, Some("fetch"))
        );
    }

    #[test]
    fn acp_kind_comes_from_grok_metadata_before_the_first_update() {
        let log = r#"{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"run_terminal_command","rawInput":{"command":"git status"},"_meta":{"x.ai/tool":{"kind":"execute","label":"Run Command"}}}}}"#;
        let e = parse_entries(TranscriptKind::Acp, log, None);
        let t = e[0].tool.as_ref().unwrap();
        assert_eq!(t.kind.as_deref(), Some("execute"));
        assert_eq!(t.summary, "git status");
    }

    #[test]
    fn acp_search_is_summarized_by_its_pattern_not_its_folder() {
        let log = r#"{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"grep","rawInput":{"pattern":"credit","path":"/home/user/project/docs"},"_meta":{"x.ai/tool":{"kind":"search","label":"Search"}}}}}
{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t2","title":"read_file","rawInput":{"path":"/home/user/project/docs/a.md"},"_meta":{"x.ai/tool":{"kind":"read","label":"Read"}}}}}"#;
        let e = parse_entries(
            TranscriptKind::Acp,
            log,
            Some(Path::new("/home/user/project")),
        );
        let summaries: Vec<_> = e
            .iter()
            .filter_map(|e| e.tool.as_ref())
            .map(|t| t.summary.as_str())
            .collect();
        assert_eq!(summaries, ["\"credit\"", "docs/a.md"]);
    }

    #[test]
    fn acp_tool_result_waits_for_a_finished_status() {
        let log = r#"{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t1","kind":"execute","status":"pending","rawInput":{"command":"sleep 9"}}}}
{"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress","content":[{"type":"content","content":{"type":"text","text":"half"}}]}}}"#;
        assert!(tool_result(TranscriptKind::Acp, log, "t1").is_none());
    }

    #[test]
    fn tool_kind_is_only_set_for_acp_and_left_out_of_other_readers_json() {
        let cases = [
            parse_entries(TranscriptKind::ClaudeCode, CLAUDE, None),
            parse_entries(TranscriptKind::Pi, PI, None),
            parse_entries(
                TranscriptKind::Codex,
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"c","name":"exec_command","arguments":"{}"}}"#,
                None,
            ),
            parse_entries(
                TranscriptKind::OpenCode,
                r#"{"id":"o","kind":"tool","tool":{"id":"t","name":"bash","summary":"ls","status":"ok"}}"#,
                None,
            ),
        ];
        for entries in cases {
            let tools: Vec<_> = entries.iter().filter_map(|e| e.tool.as_ref()).collect();
            assert!(!tools.is_empty());
            for t in tools {
                assert_eq!(t.kind, None);
                let v = serde_json::to_value(t).unwrap();
                assert!(v.get("kind").is_none(), "{v}");
            }
        }
    }

    #[test]
    fn acp_tool_results_show_the_command_and_the_output() {
        let run = tool_result(TranscriptKind::Acp, GROK, "call-id0002-0").unwrap();
        assert_eq!(run.input.as_deref(), Some("git status"));
        assert_eq!(
            run.text,
            "On branch main\nnothing to commit, working tree clean"
        );
        assert!(!run.is_error && !run.truncated);

        let edit = tool_result(TranscriptKind::Acp, GROK, "call-id0005-171").unwrap();
        assert_eq!(edit.input, None, "only execute tools have a command");
        assert_eq!(
            edit.text,
            "/home/user/project/src/math.rs\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}"
        );

        let failed = tool_result(TranscriptKind::Acp, GROK, "call-id0007-1").unwrap();
        assert!(failed.is_error);
        assert_eq!(failed.text, "Tool `write` failed: permission denied");

        // Still running, and unknown.
        assert!(tool_result(TranscriptKind::Acp, GROK, "call-id0010-1").is_none());
        assert!(tool_result(TranscriptKind::Acp, GROK, "nope").is_none());

        // Capped like the other readers.
        let big = "y".repeat(200 * 1024);
        let log = [
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"b","kind":"execute","rawInput":{"command":"yes"}}}}),
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed","content":[{"type":"content","content":{"type":"text","text":big}}]}}}),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let r = tool_result(TranscriptKind::Acp, &log, "b").unwrap();
        assert_eq!(r.text.len(), 64 * 1024);
        assert!(r.truncated);
        assert_eq!(r.input.as_deref(), Some("yes"));
    }

    #[test]
    fn unknown_kinds_unsupported() {
        assert_eq!(
            TranscriptKind::from_agent_kind("grok"),
            Some(TranscriptKind::Acp)
        );
        assert_eq!(TranscriptKind::from_agent_kind("kimi"), None);
        assert_eq!(
            TranscriptKind::from_agent_kind("codex"),
            Some(TranscriptKind::Codex)
        );
        assert_eq!(
            TranscriptKind::from_agent_kind("claude-code"),
            Some(TranscriptKind::ClaudeCode)
        );
        assert_eq!(
            TranscriptKind::from_agent_kind("pi"),
            Some(TranscriptKind::Pi)
        );
    }
}
