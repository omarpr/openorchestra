//! Bridge from A2A SendMessage into a member agent session.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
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

/// File-based bridge: `inbox/<tenant>.jsonl` + `outbox.jsonl`.
pub struct FileBridge {
    root: PathBuf,
    /// Byte offset of the first outbox line not yet consumed.
    outbox_cursor: Mutex<u64>,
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
            outbox_cursor: Mutex::new(start),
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
        loop {
            // Read only from the cursor on: the drain loop polls this every
            // 200ms, and re-reading the whole append-only file each time made
            // every poll cost grow with the task's history.
            let mut f = File::open(self.outbox_path()).ok()?;
            let len = f.metadata().ok()?.len();
            if len < *cursor {
                // Truncated or replaced underneath us: start over.
                *cursor = 0;
            }
            f.seek(SeekFrom::Start(*cursor)).ok()?;
            let mut buf = Vec::new();
            BufReader::new(f).read_until(b'\n', &mut buf).ok()?;
            // Only a complete line counts; a half-written one waits for its
            // newline.
            if buf.last() != Some(&b'\n') {
                return None;
            }
            *cursor += buf.len() as u64;
            if let Some(ev) = parse_completion(&String::from_utf8_lossy(&buf)) {
                return Some(ev);
            }
            // A blank or malformed line: skip it rather than stall the queue.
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
}
