//! Bridge from A2A SendMessage into a member agent session.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use os_compat::private_fs::PrivateDir;
use serde::{Deserialize, Serialize};

/// One delegation delivered to a specialist (or orchestrator) inbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InboxMessage {
    pub a2a_task_id: String,
    pub context_id: String,
    pub from_tenant: Option<String>,
    pub text: String,
    pub created_at: String,
    /// A specialist's result pushed back to the coordinator, not a delegation.
    #[serde(default)]
    pub reply: bool,
}

/// Harness-facing notification that a message was enqueued for a tenant.
#[derive(Debug, Clone)]
pub struct InboxDelivery {
    pub oo_task_id: String,
    pub tenant: String,
    pub message: InboxMessage,
}

#[derive(Debug, Clone)]
pub enum BridgeEvent {
    /// Specialist (or harness) completed a delegated A2A task.
    Completed {
        a2a_task_id: String,
        summary: String,
    },
    Failed {
        a2a_task_id: String,
        error: String,
    },
    /// The specialist declined the delegation.
    Rejected {
        a2a_task_id: String,
        reason: String,
    },
}

/// How the broker hands work to opaque coding-agent CLIs.
pub trait Bridge: Send + Sync {
    fn enqueue(&self, tenant: &str, msg: &InboxMessage) -> io::Result<()>;
    fn try_recv_completion(&self) -> Option<BridgeEvent>;
}

/// Longest outbox line read, in bytes. A completion sent through the
/// broker carries at most a 1 MiB body, which JSON escaping can grow up to
/// six times; longer lines are refused when written and skipped when read.
pub(crate) const MAX_OUTBOX_LINE: u64 = 8 * 1024 * 1024;

/// Most bytes of over-long lines, and most unreadable lines, passed over in
/// one poll, so one poll never scans a huge file to its end.
const MAX_SKIP_PER_POLL: u64 = 4 * MAX_OUTBOX_LINE;
const MAX_SKIPPED_LINES_PER_POLL: u32 = 1024;

/// Where the outbox reader is.
#[derive(Debug, Default)]
struct OutboxCursor {
    /// Byte offset of the first outbox byte not yet consumed.
    offset: u64,
    /// Inside a line over [`MAX_OUTBOX_LINE`]: drop bytes up to its newline.
    skipping: bool,
}

/// File-based bridge: `inbox/<tenant>.jsonl` + `outbox.jsonl`.
pub struct FileBridge {
    root: PathBuf,
    outbox_cursor: Mutex<OutboxCursor>,
}

impl FileBridge {
    /// The bridge on `a2a_dir`, a folder agents can write in: it, its
    /// `inbox/` and its files are private, made and written without
    /// following a link (the folder holding `a2a_dir` is trusted).
    pub fn new(a2a_dir: impl Into<PathBuf>) -> io::Result<Self> {
        let root = a2a_dir.into();
        let dir = PrivateDir::open_tail(&root)?;
        dir.subdir("inbox")?;
        let outbox = dir.open_append("outbox.jsonl")?;
        // Start at the end. The task store is in memory, so a completion
        // written before this broker started names a task it has never seen;
        // replaying the whole file on every restart only re-ran those no-ops
        // (and re-appended them to the audit log).
        let start = outbox.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(FileBridge {
            root,
            outbox_cursor: Mutex::new(OutboxCursor {
                offset: start,
                skipping: false,
            }),
        })
    }

    pub fn inbox_path(&self, tenant: &str) -> PathBuf {
        // Sanitize path separators in worktree ids (repo/slug).
        let safe = tenant.replace('/', "__");
        self.root.join("inbox").join(format!("{safe}.jsonl"))
    }

    pub fn outbox_path(&self) -> PathBuf {
        self.root.join("outbox.jsonl")
    }

    /// The outbox, opened for reading only if it is a plain file in the
    /// bridge folder: a link is not followed (nor is a link in place of the
    /// folder), a pipe or a device is refused without waiting, and nothing
    /// is made.
    fn open_outbox(&self) -> io::Result<std::fs::File> {
        let parent = self
            .root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = self.root.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "the bridge folder has no name")
        })?;
        PrivateDir::open_existing(parent, Path::new(name))?.open_read("outbox.jsonl")
    }

    /// Specialist / harness helper: append a completion line to the outbox.
    pub fn write_completion(a2a_dir: &Path, event: &BridgeEvent) -> io::Result<()> {
        let line = match event {
            BridgeEvent::Completed {
                a2a_task_id,
                summary,
            } => serde_json::json!({
                "kind": "completed",
                "a2a_task_id": a2a_task_id,
                "summary": summary,
            }),
            BridgeEvent::Failed { a2a_task_id, error } => serde_json::json!({
                "kind": "failed",
                "a2a_task_id": a2a_task_id,
                "error": error,
            }),
            BridgeEvent::Rejected {
                a2a_task_id,
                reason,
            } => serde_json::json!({
                "kind": "rejected",
                "state": "rejected",
                "a2a_task_id": a2a_task_id,
                "reason": reason,
            }),
        };
        let mut text = serde_json::to_string(&line).map_err(io::Error::other)?;
        text.push('\n');
        if text.len() as u64 > MAX_OUTBOX_LINE {
            // The reader would skip it: refuse it here, where the writer
            // can be told.
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the completion is too long",
            ));
        }
        PrivateDir::open_tail(a2a_dir)?.append("outbox.jsonl", text.as_bytes())
    }
}

impl Bridge for FileBridge {
    fn enqueue(&self, tenant: &str, msg: &InboxMessage) -> io::Result<()> {
        let path = self.inbox_path(tenant);
        let name = path.file_name().unwrap_or_default();
        let mut text = serde_json::to_string(msg).map_err(io::Error::other)?;
        text.push('\n');
        PrivateDir::open_tail(&self.root)?
            .subdir("inbox")?
            .append(name, text.as_bytes())
    }

    fn try_recv_completion(&self) -> Option<BridgeEvent> {
        let mut cursor = self.outbox_cursor.lock().ok()?;
        let mut skipped = 0u64;
        let mut skipped_lines = 0u32;
        loop {
            if skipped >= MAX_SKIP_PER_POLL || skipped_lines >= MAX_SKIPPED_LINES_PER_POLL {
                // The rest waits for the next poll.
                return None;
            }
            // Read only from the cursor on: the drain loop polls this every
            // 200ms, and re-reading the whole append-only file each time made
            // every poll cost grow with the task's history.
            let mut f = self.open_outbox().ok()?;
            let len = f.metadata().ok()?.len();
            if len < cursor.offset {
                // Truncated or replaced underneath us: start over.
                *cursor = OutboxCursor::default();
            }
            if len == cursor.offset {
                return None;
            }
            f.seek(SeekFrom::Start(cursor.offset)).ok()?;
            // Each read is capped: a line with no end must not grow the
            // buffer for as long as the file goes on.
            let mut buf = Vec::new();
            BufReader::new(f.take(MAX_OUTBOX_LINE + 1))
                .read_until(b'\n', &mut buf)
                .ok()?;
            if buf.is_empty() {
                return None;
            }
            let complete = buf.last() == Some(&b'\n');
            if cursor.skipping || (!complete && buf.len() as u64 > MAX_OUTBOX_LINE) {
                // Part of a line over the cap: drop it, up to its newline.
                cursor.offset += buf.len() as u64;
                cursor.skipping = !complete;
                skipped += buf.len() as u64;
                continue;
            }
            // Only a complete line counts; a half-written one waits for its
            // newline.
            if !complete {
                return None;
            }
            cursor.offset += buf.len() as u64;
            if buf.len() as u64 <= MAX_OUTBOX_LINE {
                if let Some(ev) = parse_completion(&String::from_utf8_lossy(&buf)) {
                    return Some(ev);
                }
            }
            // A blank, malformed or over-long line: skip it rather than
            // stall the queue. Its bytes count against the poll's budget.
            skipped += buf.len() as u64;
            skipped_lines += 1;
        }
    }
}

fn parse_completion(line: &str) -> Option<BridgeEvent> {
    {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        let kind = v.get("kind")?.as_str()?;
        let id = v.get("a2a_task_id")?.as_str()?.to_string();
        match kind {
            "completed" => Some(BridgeEvent::Completed {
                a2a_task_id: id,
                summary: v
                    .get("summary")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string(),
            }),
            "failed" => Some(BridgeEvent::Failed {
                a2a_task_id: id,
                error: v
                    .get("error")
                    .and_then(|s| s.as_str())
                    .unwrap_or("failed")
                    .to_string(),
            }),
            "rejected" => Some(BridgeEvent::Rejected {
                a2a_task_id: id,
                reason: v
                    .get("reason")
                    .and_then(|s| s.as_str())
                    .unwrap_or("rejected")
                    .to_string(),
            }),
            _ => None,
        }
    }
}

#[cfg(all(test, unix))]
mod private_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn message() -> InboxMessage {
        InboxMessage {
            a2a_task_id: "t1".into(),
            context_id: "c1".into(),
            from_tenant: None,
            text: "hello".into(),
            created_at: "now".into(),
            reply: false,
        }
    }

    #[test]
    fn bridge_files_are_private() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        bridge.enqueue("app/one", &message()).unwrap();
        FileBridge::write_completion(
            &a2a,
            &BridgeEvent::Completed {
                a2a_task_id: "t1".into(),
                summary: "done".into(),
            },
        )
        .unwrap();
        assert_eq!(mode(&a2a), 0o700);
        assert_eq!(mode(&a2a.join("inbox")), 0o700);
        assert_eq!(mode(&bridge.outbox_path()), 0o600);
        assert_eq!(mode(&bridge.inbox_path("app/one")), 0o600);
        crate::AuditLog::open(a2a.join("audit.jsonl")).unwrap();
        assert_eq!(mode(&a2a.join("audit.jsonl")), 0o600);
    }

    #[test]
    fn bridge_writes_never_follow_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();

        // A link in place of the inbox folder.
        let a2a = tmp.path().join("one").join("a2a");
        fs::create_dir_all(&a2a).unwrap();
        symlink(&elsewhere, a2a.join("inbox")).unwrap();
        assert!(FileBridge::new(&a2a).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);

        // Links in place of the outbox, an inbox file and the audit log.
        let a2a = tmp.path().join("two").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        fs::remove_file(bridge.outbox_path()).unwrap();
        symlink(&outside, bridge.outbox_path()).unwrap();
        symlink(&outside, bridge.inbox_path("app")).unwrap();
        symlink(&outside, a2a.join("audit.jsonl")).unwrap();
        assert!(bridge.enqueue("app", &message()).is_err());
        assert!(FileBridge::write_completion(
            &a2a,
            &BridgeEvent::Failed {
                a2a_task_id: "t".into(),
                error: "e".into()
            },
        )
        .is_err());
        assert!(crate::AuditLog::open(a2a.join("audit.jsonl")).is_err());
        assert!(FileBridge::new(&a2a).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");

        // A link in place of the a2a folder itself.
        let a2a = tmp.path().join("three").join("a2a");
        fs::create_dir_all(a2a.parent().unwrap()).unwrap();
        symlink(&elsewhere, &a2a).unwrap();
        assert!(FileBridge::new(&a2a).is_err());
        assert!(crate::AuditLog::open(a2a.join("audit.jsonl")).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    fn completed_line(id: &str, summary: &str) -> String {
        let mut line = serde_json::json!({
            "kind": "completed",
            "a2a_task_id": id,
            "summary": summary,
        })
        .to_string();
        line.push('\n');
        line
    }

    fn append_raw(path: &Path, bytes: &[u8]) {
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    fn completed_id(ev: Option<BridgeEvent>) -> Option<String> {
        match ev {
            Some(BridgeEvent::Completed { a2a_task_id, .. }) => Some(a2a_task_id),
            _ => None,
        }
    }

    #[test]
    fn a_link_at_the_outbox_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.jsonl");
        fs::write(&outside, completed_line("t1", "elsewhere")).unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        fs::remove_file(bridge.outbox_path()).unwrap();
        symlink(&outside, bridge.outbox_path()).unwrap();
        assert!(bridge.try_recv_completion().is_none());
    }

    #[test]
    fn a_pipe_at_the_outbox_does_not_block_the_poll() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        fs::remove_file(bridge.outbox_path()).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(bridge.outbox_path())
            .status()
            .unwrap();
        assert!(made.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(bridge.try_recv_completion().is_none());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(true),
            "the poll returned nothing, promptly"
        );
    }

    #[test]
    fn outbox_lines_are_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        let outbox = bridge.outbox_path();

        // A complete line over the cap is skipped, the next one delivered.
        let big = "x".repeat(MAX_OUTBOX_LINE as usize + 10);
        append_raw(&outbox, completed_line("big", &big).as_bytes());
        append_raw(&outbox, completed_line("t1", "ok").as_bytes());
        assert_eq!(
            completed_id(bridge.try_recv_completion()).as_deref(),
            Some("t1")
        );
        assert!(bridge.try_recv_completion().is_none());

        // An over-long line with no newline yet is passed over as it grows,
        // and what follows its newline is read.
        append_raw(
            &outbox,
            br#"{"kind":"completed","a2a_task_id":"long","summary":""#,
        );
        append_raw(&outbox, big.as_bytes());
        assert!(bridge.try_recv_completion().is_none());
        let len = fs::metadata(&outbox).unwrap().len();
        assert_eq!(
            bridge.outbox_cursor.lock().unwrap().offset,
            len,
            "read past"
        );
        append_raw(&outbox, b"more\"}\n");
        append_raw(&outbox, completed_line("t2", "ok").as_bytes());
        assert_eq!(
            completed_id(bridge.try_recv_completion()).as_deref(),
            Some("t2")
        );
        assert!(bridge.try_recv_completion().is_none());
    }

    #[test]
    fn unreadable_lines_are_passed_over_a_bounded_number_per_poll() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        let junk = "x\n".repeat(MAX_SKIPPED_LINES_PER_POLL as usize + 5);
        append_raw(&bridge.outbox_path(), junk.as_bytes());
        append_raw(&bridge.outbox_path(), completed_line("t1", "ok").as_bytes());
        assert!(bridge.try_recv_completion().is_none(), "budget spent");
        assert_eq!(
            completed_id(bridge.try_recv_completion()).as_deref(),
            Some("t1")
        );
    }

    #[test]
    fn large_unreadable_lines_count_against_the_per_poll_byte_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        let bridge = FileBridge::new(&a2a).unwrap();
        // Complete lines at the cap that don't parse, and one just over it.
        let mut line = "x".repeat(MAX_OUTBOX_LINE as usize - 1);
        line.push('\n');
        let lines = (MAX_SKIP_PER_POLL / MAX_OUTBOX_LINE) as usize;
        for _ in 0..lines {
            append_raw(&bridge.outbox_path(), line.as_bytes());
        }
        let mut over = "y".repeat(MAX_OUTBOX_LINE as usize);
        over.push('\n');
        append_raw(&bridge.outbox_path(), over.as_bytes());
        append_raw(&bridge.outbox_path(), completed_line("t1", "ok").as_bytes());
        assert!(bridge.try_recv_completion().is_none(), "budget spent");
        assert!(bridge.outbox_cursor.lock().unwrap().offset <= MAX_SKIP_PER_POLL);
        assert_eq!(
            completed_id(bridge.try_recv_completion()).as_deref(),
            Some("t1")
        );
    }

    #[test]
    fn a_completion_over_the_cap_is_refused_when_written() {
        let tmp = tempfile::tempdir().unwrap();
        let a2a = tmp.path().join("task").join("a2a");
        FileBridge::new(&a2a).unwrap();
        let err = FileBridge::write_completion(
            &a2a,
            &BridgeEvent::Completed {
                a2a_task_id: "t".into(),
                summary: "x".repeat(MAX_OUTBOX_LINE as usize),
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
