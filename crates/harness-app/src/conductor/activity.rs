//! What an agent is doing right now.
//!
//! Only Claude Code for now, from two sources:
//! - its PreToolUse hook reports the tool it is *about* to run (status.json's
//!   `tool`), which is the live answer while that call is in flight — Claude
//!   Code writes a tool call to its transcript only once it has finished;
//! - its transcript (`transcript_path`, JSONL, one content block per line)
//!   says when that call finished, and what came after: thinking, or
//!   writing a reply.
//!
//! Anything that doesn't parse returns `None` and the caption falls back to a
//! plain "Working", so a transcript format change degrades, never breaks.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// How much of the file's end to read. One line holds one content block, and
/// a big tool result can be tens of KB, so leave room for a few of those.
const TAIL_BYTES: u64 = 256 * 1024;

/// What kind of thing an agent is doing: picks the glyph its spinner draws.
/// Deliberately coarse, so a Read → Grep → Glob run keeps one glyph instead
/// of flickering through three.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Doing {
    /// Deciding what to do next: a thinking block, or just after a tool result.
    Thinking,
    /// Reading or searching code, files or the web.
    Searching,
    /// Editing a file, or writing its reply.
    Writing,
    /// A shell command.
    RunningCode,
    /// Handing work to a helper agent.
    Delegating,
    /// A question or a plan put to you, mid-turn.
    AskingYou,
    /// Any other tool (an MCP server's, say).
    UsingTool,
}

/// An activity: its kind, and the caption that says it ("Editing main.rs").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub doing: Doing,
    pub text: String,
}

impl Activity {
    pub fn new(doing: Doing, text: impl Into<String>) -> Self {
        Self { doing, text: text.into() }
    }

    /// The announced tool, classified and described.
    pub fn of_tool(name: &str, input: &Value) -> Self {
        Self::new(classify_tool(name), describe_tool(name, input))
    }
}

/// The kind of activity a tool call is. Knows Claude Code's tool names, and the
/// lower-case ones other agents report (pi's `bash`/`read`, Codex's `shell`).
pub fn classify_tool(name: &str) -> Doing {
    match name {
        "Read" | "Grep" | "Glob" | "LS" | "WebSearch" | "WebFetch" | "Skill" | "ToolSearch"
        | "read" | "grep" | "find" | "ls" | "glob" | "search" | "web_search" | "fetch" => {
            Doing::Searching
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit" | "write" | "apply_patch"
        | "patch" => Doing::Writing,
        "Bash" | "BashOutput" | "KillShell" | "bash" | "shell" | "exec" | "exec_command"
        | "run" => Doing::RunningCode,
        "Task" | "Agent" => Doing::Delegating,
        "AskUserQuestion" | "ExitPlanMode" => Doing::AskingYou,
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "" => Doing::Thinking,
        _ => Doing::UsingTool,
    }
}

/// The current activity: the announced tool while its result hasn't landed in
/// the transcript, otherwise whatever the transcript's newest step says.
#[cfg(test)]
pub fn current(
    tool: Option<&agent_runtime::ToolCall>,
    transcript: Option<&Path>,
) -> Option<Activity> {
    let tail = transcript.and_then(read_tail);
    from_tail(tool, tail.as_deref())
}

/// [`current`] over a transcript's end already read (`None`: none, or it
/// couldn't be read).
pub fn from_tail(tool: Option<&agent_runtime::ToolCall>, tail: Option<&str>) -> Option<Activity> {
    if let Some(tool) = tool {
        let finished = match (&tool.id, tail) {
            (Some(id), Some(tail)) => tail.contains(&format!("\"tool_use_id\":\"{id}\"")),
            _ => false,
        };
        if !finished {
            return Some(Activity::of_tool(&tool.name, &tool.input));
        }
    }
    tail.and_then(activity_from_tail)
}

/// The end of a transcript, starting at a line boundary. `None` when it
/// can't be read or isn't a regular file. Never more than [`TAIL_BYTES`],
/// even from a file still growing.
pub fn read_tail(path: &Path) -> Option<String> {
    let mut file = os_compat::fs::open_regular(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.take(TAIL_BYTES).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    // A mid-file start lands inside a line; drop that partial first line.
    Some(if start > 0 {
        text.split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_string()
    } else {
        text.into_owned()
    })
}

/// Pure core of [`read_activity`]: scan JSONL lines from the end for the
/// newest main-thread step.
pub fn activity_from_tail(tail: &str) -> Option<Activity> {
    for line in tail.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let kind = entry.get("type").and_then(Value::as_str);
        let content = entry.pointer("/message/content");
        match kind {
            Some("assistant") => {
                let block = content.and_then(Value::as_array).and_then(|b| b.last())?;
                return Some(match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => Activity::of_tool(
                        block.get("name").and_then(Value::as_str).unwrap_or(""),
                        block.get("input").unwrap_or(&Value::Null),
                    ),
                    Some("text") => Activity::new(Doing::Writing, "Writing a reply"),
                    _ => Activity::new(Doing::Thinking, "Thinking"),
                });
            }
            // A tool result or a fresh prompt: the model is deciding what
            // to do next.
            Some("user") => return Some(Activity::new(Doing::Thinking, "Thinking")),
            _ => continue,
        }
    }
    None
}

/// The last path component, for "Editing main.rs" rather than a full path.
fn file_name(input: &Value, key: &str) -> Option<String> {
    let p = input.get(key)?.as_str()?;
    Some(Path::new(p).file_name()?.to_string_lossy().into_owned())
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

/// The program a shell command runs, skipping `cd somewhere &&` and env
/// assignments: "cargo test", not "cd /long/path && FOO=1 cargo test -q".
fn command_head(cmd: &str) -> String {
    let segment = cmd
        .split("&&")
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with("cd "))
        .unwrap_or(cmd);
    let words: Vec<&str> = segment
        .split_whitespace()
        .skip_while(|w| w.contains('=') && !w.starts_with('-'))
        .filter(|w| !w.starts_with('-'))
        .take(2)
        .collect();
    let head = words.join(" ");
    // Bare paths read badly; keep only the binary's name.
    let head = head
        .split(' ')
        .map(|w| {
            if w.contains('/') {
                w.rsplit('/').next().unwrap_or(w)
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    clip(&head, 24)
}

pub fn describe_tool(name: &str, input: &Value) -> String {
    let file = |key| file_name(input, key);
    match name {
        "Read" => file("file_path").map_or("Reading".into(), |f| format!("Reading {f}")),
        "Edit" | "MultiEdit" => {
            file("file_path").map_or("Editing".into(), |f| format!("Editing {f}"))
        }
        "NotebookEdit" => {
            file("notebook_path").map_or("Editing a notebook".into(), |f| format!("Editing {f}"))
        }
        "Write" => file("file_path").map_or("Writing".into(), |f| format!("Writing {f}")),
        "Bash" => match input.get("command").and_then(Value::as_str) {
            Some(cmd) if !command_head(cmd).is_empty() => format!("Running {}", command_head(cmd)),
            _ => "Running a command".into(),
        },
        "Grep" => match input.get("pattern").and_then(Value::as_str) {
            Some(p) => format!("Searching for “{}”", clip(p, 18)),
            None => "Searching the code".into(),
        },
        "Glob" | "LS" => "Looking through files".into(),
        "WebSearch" => "Searching the web".into(),
        "WebFetch" => "Reading a web page".into(),
        "Task" | "Agent" => "Briefing a helper".into(),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" => "Updating its plan".into(),
        "AskUserQuestion" => "Asking you something".into(),
        "Skill" => "Reading up on a skill".into(),
        "ExitPlanMode" => "Proposing a plan".into(),
        n if n.starts_with("mcp__") => {
            let tool = n.rsplit("__").next().unwrap_or(n).replace('_', " ");
            format!("Using {}", clip(&tool, 22))
        }
        "" => "Working".into(),
        n => format!("Using {}", clip(n, 22)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: serde_json::Value) -> String {
        format!("{}\n", v)
    }

    fn tool(name: &str, input: serde_json::Value) -> String {
        line(serde_json::json!({
            "type": "assistant",
            "isSidechain": false,
            "message": { "content": [{ "type": "tool_use", "name": name, "input": input }] }
        }))
    }

    #[test]
    fn a_tool_in_flight_is_described() {
        let tail = tool(
            "Edit",
            serde_json::json!({ "file_path": "/a/b/workspace.rs" }),
        );
        assert_eq!(
            activity_from_tail(&tail).map(|a| a.text).as_deref(),
            Some("Editing workspace.rs")
        );
    }

    #[test]
    fn after_a_tool_result_it_is_thinking() {
        let tail = tool("Read", serde_json::json!({ "file_path": "/x.rs" }))
            + &line(serde_json::json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "content": "..." }] }
            }));
        assert_eq!(activity_from_tail(&tail).map(|a| a.text).as_deref(), Some("Thinking"));
    }

    #[test]
    fn bookkeeping_lines_and_sidechains_are_skipped() {
        let tail = tool("Grep", serde_json::json!({ "pattern": "fn main" }))
            + &line(serde_json::json!({ "type": "attachment" }))
            + &line(serde_json::json!({
                "type": "assistant",
                "isSidechain": true,
                "message": { "content": [{ "type": "text", "text": "sub" }] }
            }))
            + "not json at all\n";
        assert_eq!(
            activity_from_tail(&tail).map(|a| a.text).as_deref(),
            Some("Searching for “fn main”")
        );
    }

    #[test]
    fn shell_commands_show_the_program_not_the_noise() {
        assert_eq!(
            command_head("cd /very/long/path && RUST_LOG=1 cargo test -q"),
            "cargo test"
        );
        assert_eq!(command_head("/usr/bin/git status --short"), "git status");
        let tail = tool(
            "Bash",
            serde_json::json!({ "command": "cd /x && make run" }),
        );
        assert_eq!(
            activity_from_tail(&tail).map(|a| a.text).as_deref(),
            Some("Running make run")
        );
    }

    #[test]
    fn thinking_and_text_blocks() {
        let think = line(serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "thinking", "thinking": "" }] }
        }));
        assert_eq!(activity_from_tail(&think).map(|a| a.text).as_deref(), Some("Thinking"));
        let text = line(serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "done" }] }
        }));
        assert_eq!(
            activity_from_tail(&text).map(|a| a.text).as_deref(),
            Some("Writing a reply")
        );
    }

    #[test]
    fn mcp_tools_name_the_tool() {
        let tail = tool("mcp__github__create_pull_request", serde_json::json!({}));
        assert_eq!(
            activity_from_tail(&tail).map(|a| a.text).as_deref(),
            Some("Using create pull request")
        );
    }

    #[test]
    fn the_announced_tool_wins_until_its_result_lands() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let call = agent_runtime::ToolCall {
            name: "Bash".into(),
            id: Some("toolu_9".into()),
            input: serde_json::json!({ "command": "cargo build" }),
        };
        std::fs::write(
            &path,
            tool("Read", serde_json::json!({ "file_path": "/old.rs" })),
        )
        .unwrap();
        assert_eq!(
            current(Some(&call), Some(&path)).map(|a| a.text).as_deref(),
            Some("Running cargo build")
        );

        let done = line(serde_json::json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_9" }] }
        }));
        std::fs::write(&path, done).unwrap();
        assert_eq!(
            current(Some(&call), Some(&path)).map(|a| a.text).as_deref(),
            Some("Thinking")
        );
        assert_eq!(current(None, None), None);
    }

    #[test]
    fn tools_sort_into_coarse_kinds() {
        for name in ["Read", "Grep", "Glob", "WebSearch", "WebFetch", "read", "grep"] {
            assert_eq!(classify_tool(name), Doing::Searching, "{name}");
        }
        for name in ["Edit", "MultiEdit", "Write", "NotebookEdit", "edit", "apply_patch"] {
            assert_eq!(classify_tool(name), Doing::Writing, "{name}");
        }
        for name in ["Bash", "bash", "shell", "exec_command"] {
            assert_eq!(classify_tool(name), Doing::RunningCode, "{name}");
        }
        assert_eq!(classify_tool("Task"), Doing::Delegating);
        assert_eq!(classify_tool("AskUserQuestion"), Doing::AskingYou);
        assert_eq!(classify_tool("ExitPlanMode"), Doing::AskingYou);
        assert_eq!(classify_tool("TodoWrite"), Doing::Thinking);
        assert_eq!(classify_tool("mcp__github__create_pull_request"), Doing::UsingTool);
    }

    #[test]
    fn transcript_steps_carry_their_kind() {
        let reply = line(serde_json::json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "done" }] }
        }));
        assert_eq!(activity_from_tail(&reply).unwrap().doing, Doing::Writing);
        let bash = tool("Bash", serde_json::json!({ "command": "ls" }));
        assert_eq!(activity_from_tail(&bash).unwrap().doing, Doing::RunningCode);
        let result = line(serde_json::json!({ "type": "user", "message": { "content": [] } }));
        assert_eq!(activity_from_tail(&result).unwrap().doing, Doing::Thinking);
    }

    /// Runs `read` on its own thread; `None` if it hasn't returned within a
    /// few seconds. Then opens `fifo` for writing from a detached thread, so
    /// a reader still waiting on it gets end-of-file and the thread ends.
    #[cfg(unix)]
    fn within_seconds<T: Send + 'static>(
        fifo: &Path,
        read: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(read());
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5)).ok();
        let fifo = fifo.to_path_buf();
        std::thread::spawn(move || {
            let _ = std::fs::OpenOptions::new().write(true).open(fifo);
        });
        got
    }

    #[cfg(unix)]
    #[test]
    fn transcript_tail_reads_only_regular_files() {
        assert_eq!(read_tail(Path::new("/dev/null")), None);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_tail(dir.path()), None);
        let file = dir.path().join("t.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        assert_eq!(read_tail(&file).as_deref(), Some("{}\n"));
    }

    #[cfg(unix)]
    #[test]
    fn transcript_tail_returns_promptly_for_a_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("t.jsonl");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let path = fifo.clone();
        let got = within_seconds(&fifo, move || read_tail(&path));
        assert_eq!(got, Some(None), "the read must return at once, with nothing");
    }

    #[test]
    fn nothing_recognizable_is_none() {
        assert_eq!(activity_from_tail("{\"type\":\"summary\"}\n"), None);
        assert_eq!(activity_from_tail(""), None);
    }
}
