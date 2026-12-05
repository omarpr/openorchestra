//! Agent activity: a task menu's **Agent activity** lists what the task's
//! agents did through `oo` (asks, replies, helper requests and answers),
//! newest first, from the task's `a2a/audit.jsonl` (a plain worktree's menu: its own,
//! `::oo_hub::audit_path`). Read off the UI thread
//! when the dialog opens; render only reads the rows.

use super::super::factory_board::local_offset_secs;
use super::super::*;
use serde_json::Value;

/// Most rows the dialog lists (the newest).
const MAX_ROWS: usize = 500;

/// One audit line, as the dialog shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActivityRow {
    /// Local time, `Dec 4 14:03:07`; the raw stamp if it doesn't parse.
    pub time: String,
    pub who: String,
    /// Empty when the action has no addressee (listing agents or tasks).
    pub whom: String,
    /// `ask`, `reply`, `spawn`, `approval`, `helper`, `idle`, `expired`, …
    pub kind: String,
    pub message: String,
    /// `answered`, `denied: the user said no`, …
    pub outcome: String,
}

/// The open dialog.
pub(crate) struct AgentActivity {
    /// Which open this is (`agent_activity_opens`): only its own read
    /// fills it.
    open_id: u64,
    task_name: String,
    /// `None` while the file is being read.
    rows: Option<Vec<ActivityRow>>,
}

/// The rows of a task's `audit.jsonl` (`text`), newest first, at most
/// `max`. Lines that aren't JSON objects with a `kind` are skipped; times
/// are shown at UTC offset `offset_secs`.
pub(crate) fn activity_rows_from_audit(
    text: &str,
    offset_secs: i32,
    max: usize,
) -> Vec<ActivityRow> {
    let mut rows: Vec<(Option<i64>, ActivityRow)> = text
        .lines()
        .filter_map(|line| row_of(line, offset_secs))
        .collect();
    // Newest first: by time, and among equal times, later lines first.
    rows.reverse();
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    rows.into_iter().take(max).map(|(_, row)| row).collect()
}

/// The most of a task's `audit.jsonl` the dialog reads: its end.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// The text of `bytes`, the end of an audit file. `cut`: they start
/// mid-file, so the first (partial) line is dropped. Invalid UTF-8 is
/// replaced, not fatal.
pub(crate) fn audit_tail(bytes: &[u8], cut: bool) -> String {
    let bytes = if cut {
        match bytes.iter().position(|b| *b == b'\n') {
            Some(nl) => &bytes[nl + 1..],
            None => &[],
        }
    } else {
        bytes
    };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Read the last [`TAIL_BYTES`] of the audit file at `path` (nothing when
/// it is missing).
fn read_audit_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    audit_tail(&bytes, start > 0)
}

fn row_of(line: &str, offset_secs: i32) -> Option<(Option<i64>, ActivityRow)> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let kind = v.get("kind")?.as_str()?;
    let detail = v.get("detail").cloned().unwrap_or(Value::Null);
    // One line each: an agent's text may hold newlines.
    let field =
        |k: &str| ::oo_hub::one_line(detail.get(k).and_then(Value::as_str).unwrap_or_default());
    let ts = v.get("ts").and_then(Value::as_str).unwrap_or_default();
    let at = chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|t| t.timestamp());
    let time = at
        .and_then(|secs| chrono::DateTime::from_timestamp(secs + i64::from(offset_secs), 0))
        .map(|t| t.format("%b %-d %H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string());
    // Older broker lines name their agent by tenant.
    let who = match field("from") {
        f if f.is_empty() => {
            ::oo_hub::one_line(v.get("tenant").and_then(Value::as_str).unwrap_or_default())
        }
        f => f,
    };
    let mut whom = field("to");
    if whom.is_empty() && !field("repo").is_empty() {
        whom = format!("{}/{}", field("task"), field("repo"));
    }
    let message = match field("text") {
        t if !t.is_empty() => match field("kind") {
            k if k.is_empty() => t,
            k => format!("{k}: {t}"),
        },
        _ => match detail.get("count").and_then(Value::as_u64) {
            Some(n) => format!("{n} listed"),
            None => match field("id") {
                id if id.is_empty() => String::new(),
                id => format!("request {id}"),
            },
        },
    };
    let outcome = match (field("outcome"), field("reason")) {
        (o, r) if r.is_empty() => o,
        (o, r) if o.is_empty() => r,
        (o, r) => format!("{o}: {r}"),
    };
    Some((
        at,
        ActivityRow {
            time,
            who,
            whom,
            kind: kind.strip_prefix("oo.").unwrap_or(kind).to_string(),
            message,
            outcome,
        },
    ))
}

impl HarnessWorkspace {
    /// Open the Agent activity dialog for task `task_id` (or a plain
    /// worktree's scope), reading its audit log off the UI thread, where
    /// the hub writes it ([`::oo_hub::audit_path`]).
    pub(crate) fn open_agent_activity(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let (slug, name) = match self.task_store.get(task_id) {
            Some(task) => (task.slug.clone(), task.name.clone()),
            None => match self.plain_worktree_of_scope(task_id) {
                // A plain worktree's slug in the hub is its scope.
                Some(e) => (task_id.to_string(), e.name.clone()),
                None => return,
            },
        };
        let path = ::oo_hub::audit_path(&self.data_dir, task_id, &slug);
        self.agent_activity_opens += 1;
        let open_id = self.agent_activity_opens;
        self.agent_activity = Some(AgentActivity {
            open_id,
            task_name: name,
            rows: None,
        });
        cx.notify();
        let offset = local_offset_secs();
        cx.spawn(async move |view, cx| {
            let rows = cx
                .background_spawn(async move {
                    activity_rows_from_audit(&read_audit_tail(&path), offset, MAX_ROWS)
                })
                .await;
            let _ = view.update(cx, |ws, cx| {
                if let Some(open) = ws.agent_activity.as_mut().filter(|a| a.open_id == open_id) {
                    open.rows = Some(rows);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn close_agent_activity(&mut self, cx: &mut Context<Self>) {
        if self.agent_activity.take().is_some() {
            cx.notify();
        }
    }

    /// The Agent activity dialog, when it is open.
    pub(crate) fn render_agent_activity(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.agent_activity.as_ref()?;
        let mut list = div()
            .id("agent-activity-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(420.0))
            .overflow_y_scroll();
        match &open.rows {
            None => {
                list = list.child(div().py_2().text_sm().text_color(hx.tx2).child("Reading…"));
            }
            Some(rows) if rows.is_empty() => {
                list = list.child(
                    div()
                        .py_2()
                        .text_sm()
                        .text_color(hx.tx2)
                        .child("No agent activity in this task yet."),
                );
            }
            Some(rows) => {
                for (ix, row) in rows.iter().enumerate() {
                    list = list.child(activity_row(hx, ix, row));
                }
            }
        }
        let card = self
            .dialog_card(hx, format!("Agent activity · {}", open.task_name), cx)
            .w(px(640.0))
            .key_context("HarnessModal")
            .on_action(cx.listener(|ws, _: &menu::Cancel, _, cx| ws.close_agent_activity(cx)))
            .child(list)
            .child(
                div().flex().justify_end().child(
                    super::dialogs::dialog_button(
                        hx,
                        "agent-activity-close",
                        "Close",
                        super::dialogs::Tone::Neutral,
                    )
                    .flex_none()
                    .px_4()
                    .on_click(cx.listener(|ws, _, _, cx| ws.close_agent_activity(cx))),
                ),
            );
        Some(self.dialog_backdrop(
            "agent-activity-backdrop",
            card,
            |ws, _, cx| ws.close_agent_activity(cx),
            cx,
        ))
    }
}

/// One row: time, who → whom, kind and outcome; the message under them.
fn activity_row(hx: &HarnessTheme, ix: usize, row: &ActivityRow) -> impl IntoElement {
    let bad = ["denied", "refused", "expired", "idle"]
        .iter()
        .any(|w| row.outcome.starts_with(w));
    let outcome_color = if bad { hx.amber } else { hx.tx1 };
    let who = if row.whom.is_empty() {
        row.who.clone()
    } else {
        format!("{} → {}", row.who, row.whom)
    };
    div()
        .id(("agent-activity-row", ix))
        .flex()
        .flex_none()
        .flex_col()
        .gap_0p5()
        .px_2()
        .py_1()
        .rounded_md()
        .hover(|d| d.bg(hx.surface))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .text_xs()
                .child(
                    div()
                        .flex_none()
                        .font_family(hx.font_mono)
                        .text_color(hx.tx2)
                        .child(row.time.clone()),
                )
                .child(div().min_w_0().truncate().text_color(hx.tx0).child(who))
                .child(
                    div()
                        .flex_none()
                        .px_1()
                        .rounded_sm()
                        .bg(hx.surface)
                        .text_color(hx.tx1)
                        .child(row.kind.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(outcome_color)
                        .child(row.outcome.clone()),
                ),
        )
        .when(!row.message.is_empty(), |d| {
            d.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(hx.tx1)
                    .child(row.message.clone()),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_rows_from_audit_newest_first() {
        let text = [
            r#"{"ts":"2026-12-04T10:00:00Z","kind":"oo.ask","oo_task_id":"t","detail":{"id":"r1","from":"api","to":"web","text":"run the tests","outcome":"pending"}}"#,
            "not json",
            r#"{"ts":"2026-12-04T10:00:05Z","kind":"oo.reply","oo_task_id":"t","detail":{"id":"r1","from":"web","to":"api","text":"all green","outcome":"answered"}}"#,
            r#"{"ts":"2026-12-04T10:01:00Z","kind":"oo.spawn","oo_task_id":"t","detail":{"id":"r2","from":"api","to":"codex helper","text":"add a test","outcome":"denied","kind":"codex","task":"Alpha","repo":"web","reason":"the user said no"}}"#,
            r#"{"ts":"2026-12-04T10:01:00Z","kind":"oo.agents","oo_task_id":"t","detail":{"from":"web","count":2}}"#,
            r#"{"ts":"2026-12-04T10:02:00Z","kind":"oo.expired","oo_task_id":"t","detail":{"id":"r3","outcome":"expired"}}"#,
            "",
        ]
        .join("\n");
        let rows = activity_rows_from_audit(&text, 0, 100);
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        // Newest first; of the two at 10:01:00, the later line first.
        assert_eq!(kinds, ["expired", "agents", "spawn", "reply", "ask"]);
        assert_eq!(
            rows[2],
            ActivityRow {
                time: "Dec 4 10:01:00".into(),
                who: "api".into(),
                whom: "codex helper".into(),
                kind: "spawn".into(),
                message: "codex: add a test".into(),
                outcome: "denied: the user said no".into(),
            }
        );
        assert_eq!(rows[4].who, "api");
        assert_eq!(rows[4].whom, "web");
        assert_eq!(rows[4].message, "run the tests");
        assert_eq!(rows[1].whom, "");
        assert_eq!(rows[1].message, "2 listed");
        assert_eq!(rows[0].message, "request r3");
        assert_eq!(rows[0].outcome, "expired");
        // Local time, and the cap keeps the newest.
        let east = activity_rows_from_audit(&text, 3600, 2);
        assert_eq!(east.len(), 2);
        assert_eq!(east[0].time, "Dec 4 11:02:00");
        assert_eq!(east[1].kind, "agents");
        assert!(activity_rows_from_audit("", 0, 10).is_empty());
    }

    #[test]
    fn activity_reads_the_tail_and_flattens_fields() {
        let line = |n: u32| {
            format!(
                r#"{{"ts":"2026-12-04T10:00:0{n}Z","kind":"oo.ask","detail":{{"from":"api","to":"web","text":"line {n}\nmore","outcome":"pending"}}}}"#
            )
        };
        let file = format!("{}\n{}\n{}\n", line(1), line(2), line(3));
        // Read from mid-way through the first line: that partial line goes.
        let cut = &file.as_bytes()[10..];
        let text = audit_tail(cut, true);
        let rows = activity_rows_from_audit(&text, 0, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].message, "line 3 more");
        // The whole file: nothing dropped; bad UTF-8 doesn't lose it.
        let mut bytes = file.clone().into_bytes();
        bytes.extend_from_slice(b"\xff\xfe\n");
        assert_eq!(
            activity_rows_from_audit(&audit_tail(&bytes, false), 0, 10).len(),
            3
        );
    }
}
