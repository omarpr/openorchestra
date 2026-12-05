//! Run one chat turn: the agent edits a temp working copy of the workflow.
//! Blocking; the Workflows page calls it on the background executor. It does
//! not save: the UI thread calls `apply_proposal` (on the user's Yes) with
//! the editor's dirty flag at that moment, so a hand edit made during the
//! turn is never overwritten.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::{Duration, Instant};

use ::factory::WorkflowFolder;
use serde::{Deserialize, Serialize};

use super::{Before, chat_availability, chat_command, chat_prompt_on_stdin, read_copy, write_copy};
use crate::headless_run::RunControl;
use crate::review_overview::{ReviewCli, ReviewPreferences, compat};
use crate::workspace::factory::Origin;

/// The chat's remembered agent and model per agent.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(from = "ChatPreferencesFile", into = "ChatPreferencesFile")]
pub(crate) struct ChatPreferences {
    /// `None`: follow the review overview's choice.
    pub cli: Option<ReviewCli>,
    pub models: BTreeMap<ReviewCli, String>,
}

/// [`ChatPreferences`] as stored, readable by older builds
/// ([`crate::review_overview::compat`]). A CLI they don't know is written as
/// no choice (follow the review overview's) plus `cli_next`.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct ChatPreferencesFile {
    cli: Option<ReviewCli>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cli_next: Option<String>,
    models: BTreeMap<ReviewCli, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    models_next: BTreeMap<String, String>,
}

impl From<ChatPreferencesFile> for ChatPreferences {
    fn from(file: ChatPreferencesFile) -> Self {
        Self {
            cli: compat::join_cli(file.cli, file.cli_next.as_deref()),
            models: compat::join_models(file.models, file.models_next),
        }
    }
}

impl From<ChatPreferences> for ChatPreferencesFile {
    fn from(prefs: ChatPreferences) -> Self {
        let (cli, cli_next) = prefs.cli.map(compat::split_cli).unwrap_or_default();
        let (models, models_next) = compat::split_models(&prefs.models);
        Self {
            cli,
            cli_next,
            models,
            models_next,
        }
    }
}

impl ChatPreferences {
    /// The agent to chat with: the chosen one if offered, else the review
    /// overview's, else the first offered; `None` if none is.
    pub(crate) fn chosen(&self, review: &ReviewPreferences) -> Option<ReviewCli> {
        self.cli
            .into_iter()
            .chain(std::iter::once(review.cli))
            .chain(ReviewCli::ALL)
            .find(|cli| chat_availability(*cli).is_ok())
    }

    pub(crate) fn model(&self, cli: ReviewCli) -> Option<&str> {
        self.models
            .get(&cli)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    }
}

/// Everything a turn needs; `origin`, `before`, `other_names` and
/// `folder_name` are for `check_turn` and `apply_proposal`, which the caller
/// runs afterwards.
pub(crate) struct TurnRequest {
    pub origin: Origin,
    pub before: Before,
    pub cli: ReviewCli,
    pub model: Option<String>,
    pub project: Option<PathBuf>,
    pub prompt: String,
    pub other_names: Vec<String>,
    pub folder_name: Option<String>,
}

pub(crate) struct TurnReply {
    pub agent_text: String,
    /// The working copy after the turn; an error when it can't be read.
    pub after: Result<WorkflowFolder, String>,
}

pub(crate) fn run_turn(req: &TurnRequest, cancelled: Arc<AtomicBool>) -> Result<TurnReply, String> {
    run_turn_with(req, cancelled, |cwd, run| {
        chat_command(req.cli, cwd, req.project.as_deref(), req.model.as_deref(), run)
    })
}

type Made = (Command, Option<tempfile::NamedTempFile>);

fn run_turn_with(
    req: &TurnRequest,
    cancelled: Arc<AtomicBool>,
    make_command: impl FnOnce(&Path, &RunControl) -> Result<Made, String>,
) -> Result<TurnReply, String> {
    if !chat_prompt_on_stdin(req.cli) {
        return Err(format!("{} can't be used for the chat.", req.cli.label()));
    }
    let run = RunControl {
        cancelled,
        deadline: Instant::now() + Duration::from_secs(300),
        cancelled_text: "Stopped.",
    };
    let dir = working_copy_dir().map_err(|e| format!("Could not make a working copy. {e}"))?;
    write_copy(dir.path(), &req.before.folder)
        .map_err(|e| format!("Could not make a working copy. {e}"))?;
    // Keep Claude's settings file alive until the run ends.
    let (mut command, _kept) = make_command(dir.path(), &run)?;
    let output = run.capture(&mut command, Some(req.prompt.as_bytes()), 64 * 1024)?;
    let answer = output.checked(&format!("{} chat", req.cli.label()), true)?;
    let agent_text = answer.text().trim().to_string();
    let after = read_copy(dir.path()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "blueprint.yaml is missing.".to_string()
        } else {
            format!("Could not read the working copy. {e}")
        }
    });
    Ok(TurnReply { agent_text, after })
}

/// A new empty folder for a turn's working copy. On Unix it is made
/// owner-only (0700) as it is created, before anything is written to it, so
/// another user on the machine can't read the workflow or swap its files
/// while the agent works.
#[cfg(unix)]
fn working_copy_dir() -> std::io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt as _;
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
}

/// A new empty folder for a turn's working copy, in the user's own temp
/// folder.
#[cfg(windows)]
fn working_copy_dir() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new().tempdir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_working_copy_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = working_copy_dir().unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    #[cfg(unix)]
    use crate::workspace::workflow_store::content_hash;
    #[cfg(unix)]
    use ::factory::Blueprint;

    #[cfg(target_os = "macos")]
    #[test]
    fn prefs_default_to_review_choice() {
        let prefs = ChatPreferences::default();
        let review = |cli| ReviewPreferences { cli, ..Default::default() };
        assert_eq!(prefs.chosen(&review(ReviewCli::Codex)), Some(ReviewCli::Codex));
        // Pi is not offered: the first offered one.
        assert_eq!(prefs.chosen(&review(ReviewCli::Pi)), Some(ReviewCli::Codex));
        let own = ChatPreferences { cli: Some(ReviewCli::ClaudeCode), ..Default::default() };
        assert_eq!(own.chosen(&review(ReviewCli::Codex)), Some(ReviewCli::ClaudeCode));
        let unavailable = ChatPreferences { cli: Some(ReviewCli::Grok), ..Default::default() };
        assert_eq!(unavailable.chosen(&review(ReviewCli::ClaudeCode)), Some(ReviewCli::ClaudeCode));
    }

    #[test]
    fn prefs_keep_a_cli_older_builds_dont_know_beside_the_old_fields() {
        let prefs = ChatPreferences {
            cli: Some(ReviewCli::Antigravity),
            models: BTreeMap::from([
                (ReviewCli::Antigravity, "a".to_string()),
                (ReviewCli::ClaudeCode, "opus".to_string()),
            ]),
        };
        let json = serde_json::to_value(&prefs).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "cli": null,
                "cli_next": "antigravity",
                "models": {"claude_code": "opus"},
                "models_next": {"antigravity": "a"},
            })
        );
        assert_eq!(serde_json::from_value::<ChatPreferences>(json).unwrap(), prefs);
        let older = ChatPreferences { cli: Some(ReviewCli::Codex), ..Default::default() };
        assert_eq!(
            serde_json::to_value(&older).unwrap(),
            serde_json::json!({"cli": "codex", "models": {}})
        );
        assert_eq!(
            serde_json::from_value::<ChatPreferences>(serde_json::json!({})).unwrap(),
            ChatPreferences::default()
        );
    }

    #[test]
    fn prefs_model_is_trimmed_and_blank_is_none() {
        let mut prefs = ChatPreferences::default();
        prefs.models.insert(ReviewCli::Codex, "  m1 ".into());
        prefs.models.insert(ReviewCli::ClaudeCode, "  ".into());
        assert_eq!(prefs.model(ReviewCli::Codex), Some("m1"));
        assert_eq!(prefs.model(ReviewCli::ClaudeCode), None);
        assert_eq!(prefs.model(ReviewCli::Pi), None);
    }

    #[cfg(unix)] // the fake agents are shell scripts
    fn request() -> TurnRequest {
        let mut bp = Blueprint::builtins().remove(0);
        bp.name = "Mine".to_string();
        let folder = bp.to_folder();
        TurnRequest {
            origin: Origin::Builtin,
            before: Before { hash: content_hash(&folder), folder },
            cli: ReviewCli::Codex,
            model: None,
            project: None,
            prompt: "change it".to_string(),
            other_names: Vec::new(),
            folder_name: None,
        }
    }

    #[cfg(unix)]
    fn fake(script: &str) -> impl FnOnce(&Path, &RunControl) -> Result<Made, String> {
        let script = script.to_string();
        move |cwd, _| {
            let mut command = Command::new("sh");
            command.arg("-c").arg(script).current_dir(cwd);
            Ok((command, None))
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_turn_with_a_fake_agent() {
        let req = request();
        let make = fake("cat >/dev/null\necho '# edited' >> blueprint.yaml\necho '  Changed it.  '\n");
        let reply = run_turn_with(&req, Arc::default(), make).unwrap();
        assert_eq!(reply.agent_text, "Changed it.");
        let after = reply.after.unwrap();
        assert!(after.yaml.contains("# edited"));
        assert_ne!(after, req.before.folder);
    }

    #[cfg(unix)]
    #[test]
    fn run_turn_stops_on_cancel() {
        let req = request();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let started = Instant::now();
        let result = run_turn_with(&req, cancelled, fake("sleep 30\n"));
        assert_eq!(result.err().as_deref(), Some("Stopped."));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn run_turn_missing_yaml() {
        let req = request();
        let reply = run_turn_with(&req, Arc::default(), fake("rm blueprint.yaml\necho done\n")).unwrap();
        assert_eq!(reply.after.err().as_deref(), Some("blueprint.yaml is missing."));
    }

    #[cfg(unix)]
    #[test]
    fn run_turn_reports_a_failed_agent() {
        let req = request();
        let result = run_turn_with(&req, Arc::default(), fake("echo oops >&2\nexit 3\n"));
        assert!(result.is_err());
    }
}
