//! A1 tests — the adapter layer and the bus (architecture §4.5–4.6).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_runtime::{
    AgentKind, AgentRuntime, AgentSignal, AgentState, Bus, PiRuntime, SignalKind, StatusFileSource,
    TerminalOnlyRuntime, WaitFidelity, WaitReason,
};

const RECV: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(400);

// ---- bus fan-out -----------------------------------------------------------

fn signal(root: &str, state: AgentState) -> AgentSignal {
    AgentSignal {
        worktree_root: PathBuf::from(root),
        tab_id: None,
        kind: AgentKind::Pi,
        state,
        reason: WaitReason::None,
        session_file: None,
        tool: None,
    }
}

#[test]
fn bus_delivers_every_signal_to_every_subscriber() {
    // Fan-out, not work-stealing: the sidebar, status bar, and notifier each
    // need the same event. A plain multi-consumer channel would hand it to
    // exactly one of them.
    let bus = Bus::new();
    let a = bus.subscribe();
    let b = bus.subscribe();

    bus.publish(signal("/wt/one", AgentState::Running));

    assert_eq!(a.recv_timeout(RECV).unwrap().state, AgentState::Running);
    assert_eq!(b.recv_timeout(RECV).unwrap().state, AgentState::Running);
}

#[test]
fn bus_prunes_subscribers_whose_receiver_was_dropped() {
    let bus = Bus::new();
    let keep = bus.subscribe();
    drop(bus.subscribe());
    assert_eq!(bus.subscriber_count(), 2);

    bus.publish(signal("/wt/one", AgentState::Idle));

    assert_eq!(bus.subscriber_count(), 1, "dead subscriber must be dropped");
    assert_eq!(keep.recv_timeout(RECV).unwrap().state, AgentState::Idle);
}

// ---- notification gating (R11) ---------------------------------------------

#[test]
fn only_an_exact_signal_may_claim_input_is_needed() {
    // R11: a best-effort adapter reporting turn-complete must never be dressed
    // up as "input needed", or the notification becomes noise users disable.
    let waiting = signal("/wt/one", AgentState::Waiting);
    assert!(waiting.should_notify(WaitFidelity::Exact));
    assert!(!waiting.should_notify(WaitFidelity::BestEffort));
    assert!(!waiting.should_notify(WaitFidelity::TerminalOnly));

    for state in [AgentState::Running, AgentState::Idle, AgentState::Unknown] {
        assert!(
            !signal("/wt/one", state).should_notify(WaitFidelity::Exact),
            "{state:?} is not a request for input"
        );
    }
}

// ---- pi adapter ------------------------------------------------------------

#[test]
fn pi_materializes_the_embedded_extension_on_spawn() {
    // The regression this guards: before A1 nothing installed the extension at
    // all, so .harness/status.json was never written and the sidebar pill was
    // permanently Unknown in a real run.
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());

    assert!(!pi.extension_path().exists());
    pi.on_spawn(worktree.path()).unwrap();

    let written = fs::read_to_string(pi.extension_path()).unwrap();
    assert!(
        written.contains("harness-status"),
        "the embedded extension source should be written verbatim"
    );
    assert!(
        written.contains("status.json"),
        "extension must be the one that writes the status file"
    );
}

#[test]
fn pi_on_spawn_is_idempotent_and_leaves_no_temp_files() {
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());

    pi.on_spawn(worktree.path()).unwrap();
    let first = fs::read_to_string(pi.extension_path()).unwrap();
    pi.on_spawn(worktree.path()).unwrap();
    let second = fs::read_to_string(pi.extension_path()).unwrap();
    assert_eq!(first, second);

    // Only the materialized assets themselves — no `.tmp` residue.
    let expected = ["harness-status.ts", "harness-tools.ts", "tools.json"];
    let strays: Vec<_> = fs::read_dir(pi.asset_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !expected.contains(&n.as_str()))
        .collect();
    assert!(strays.is_empty(), "atomic write left {strays:?} behind");
}

#[test]
fn pi_materializes_the_tool_contract_for_the_extension_to_read() {
    // M6: harness-tools.ts pins pi's toolset to the contract, so the contract
    // has to travel with it — a packaged .app has no repo to walk up from.
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());
    pi.on_spawn(worktree.path()).unwrap();

    let contract: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(pi.schema_path()).unwrap()).unwrap();
    assert_eq!(contract["schemaVersion"], "1.0");
    assert!(fs::read_to_string(pi.tools_extension_path())
        .unwrap()
        .contains("setActiveTools"));
}

#[test]
fn pi_command_points_the_extension_at_the_materialized_contract() {
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());
    let Some(cmd) = pi.command(worktree.path()) else {
        eprintln!("pi not on PATH — skipping");
        return;
    };
    // Both extensions loaded.
    let ext_args: Vec<&String> = cmd
        .args
        .iter()
        .zip(cmd.args.iter().skip(1))
        .filter(|(flag, _)| flag.as_str() == "-e")
        .map(|(_, path)| path)
        .collect();
    assert_eq!(
        ext_args.len(),
        2,
        "both extensions should be passed: {:?}",
        cmd.args
    );

    let schema_env = cmd
        .env
        .iter()
        .find(|(k, _)| k == "HARNESS_AGENT_SCHEMA")
        .expect("HARNESS_AGENT_SCHEMA must be set so a packaged app can find the contract");
    assert_eq!(Path::new(&schema_env.1), pi.schema_path());
}

#[test]
fn pi_refreshes_a_stale_extension() {
    // An openOrchestra upgrade ships a new extension; the next spawn must pick
    // it up rather than keep running last release's copy.
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());
    pi.on_spawn(worktree.path()).unwrap();

    fs::write(
        pi.extension_path(),
        "// stale contents from an older build\n",
    )
    .unwrap();
    pi.on_spawn(worktree.path()).unwrap();

    let refreshed = fs::read_to_string(pi.extension_path()).unwrap();
    assert!(
        !refreshed.starts_with("// stale"),
        "stale copy was not replaced"
    );
}

#[test]
fn pi_reports_its_signal_surface_honestly() {
    let state = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());
    assert_eq!(pi.kind(), AgentKind::Pi);
    assert_eq!(pi.signal_kind(), SignalKind::StatusFile);
    // Not Exact until Phase 2's RPC events retire the R8 ceiling.
    assert_eq!(pi.fidelity(), WaitFidelity::BestEffort);
    // Its signal arrives via the shared StatusFileSource, not its own stream.
    assert!(pi.subscribe().is_none());
}

#[test]
fn pi_command_loads_the_extension_explicitly() {
    let state = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let pi = PiRuntime::new(state.path());

    // Skipped rather than failed when pi is not installed: `command` returning
    // None is the documented "fall back to a plain shell" path.
    let Some(cmd) = pi.command(worktree.path()) else {
        eprintln!("pi not on PATH — skipping");
        return;
    };
    assert_eq!(cmd.label, "pi");
    assert_eq!(cmd.args[0], "-e");
    assert_eq!(Path::new(&cmd.args[1]), pi.extension_path());
    assert!(pi.extension_path().exists());
}

// ---- terminal-only baseline (R11) ------------------------------------------

#[test]
fn terminal_only_agents_are_a_supported_case_not_a_failure() {
    let rt = TerminalOnlyRuntime::new(AgentKind::Kimi);
    assert_eq!(rt.fidelity(), WaitFidelity::TerminalOnly);
    assert_eq!(rt.signal_kind(), SignalKind::None);
    assert!(rt.subscribe().is_none());
    // on_spawn must succeed — there is simply nothing to configure.
    assert!(rt.on_spawn(Path::new("/tmp")).is_ok());
}

#[test]
fn claude_code_maps_to_the_claude_binary() {
    // The registry kind is "claude-code" but the CLI on $PATH is `claude`;
    // getting this wrong means the terminal silently falls back to a shell.
    let rt = TerminalOnlyRuntime::new(AgentKind::ClaudeCode);
    if let Some(cmd) = rt.command(Path::new("/tmp")) {
        assert_eq!(cmd.label, "claude");
        assert!(cmd.program.ends_with("claude"));
    }
}

#[test]
fn settings_default_display_matches_what_the_spawn_actually_runs() {
    // The default command is defined once per agent (its module's PROGRAM /
    // DEFAULT_ARGS consts); the settings UI shows `default_command_display`
    // and the adapter spawns `command()`. This pins the two to each other so
    // a flag added to one place cannot silently miss the other. pi is absent
    // by design: its spawn appends `-e <extension>` wiring args that are not
    // part of the user-facing default.
    let dir = tempfile::tempdir().unwrap();
    let kinds: Vec<(AgentKind, Box<dyn AgentRuntime>)> = vec![
        (
            AgentKind::ClaudeCode,
            Box::new(agent_runtime::ClaudeCodeRuntime::new(dir.path())),
        ),
        (
            AgentKind::Codex,
            Box::new(agent_runtime::CodexRuntime::new(dir.path())),
        ),
        (AgentKind::Kimi, Box::new(agent_runtime::KimiRuntime)),
        (
            AgentKind::Grok,
            Box::new(agent_runtime::GrokRuntime::new(dir.path())),
        ),
        (
            AgentKind::OpenCode,
            Box::new(agent_runtime::OpenCodeRuntime::new("/tmp/wt")),
        ),
        (
            AgentKind::Muse,
            Box::new(agent_runtime::MuseRuntime::new(dir.path())),
        ),
        (
            AgentKind::Antigravity,
            Box::new(agent_runtime::AntigravityRuntime::new(dir.path())),
        ),
    ];
    for (kind, rt) in kinds {
        let display = agent_runtime::default_command_display(&kind);
        let mut parts = display.split_whitespace();
        let program = parts.next().expect("display always names a binary");
        // Skipped rather than failed when the CLI is not installed.
        let Some(cmd) = rt.command(Path::new("/tmp")) else {
            continue;
        };
        assert!(cmd.program.ends_with(program), "{kind}: {:?}", cmd.program);
        assert_eq!(
            cmd.args,
            parts.map(String::from).collect::<Vec<_>>(),
            "{kind}: spawn args diverge from the settings default"
        );
    }
    // The flags themselves live in exactly one place; this is a change
    // detector, not a second definition.
    assert_eq!(
        agent_runtime::default_command_display(&AgentKind::ClaudeCode),
        "claude --permission-mode auto"
    );
    assert_eq!(
        agent_runtime::default_command_display(&AgentKind::Grok),
        "grok --permission-mode auto"
    );
    assert_eq!(agent_runtime::default_command_display(&AgentKind::Muse), "muse");
    assert_eq!(
        agent_runtime::default_command_display(&AgentKind::Antigravity),
        "agy --mode accept-edits"
    );
    assert_eq!(
        agent_runtime::default_command_display(&AgentKind::Codex),
        "codex --sandbox workspace-write --ask-for-approval on-request"
    );
}

#[cfg(unix)]
#[test]
fn codex_uses_its_own_server_when_the_cli_supports_it() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("codex");
    let runtime = agent_runtime::CodexRuntime::new(dir.path());
    let args = vec!["resume".into(), "--last".into()];
    let command = agent_runtime::AgentCommand {
        program: program.clone(),
        args: args.clone(),
        env: vec![("HARNESS_MANAGED".into(), "1".into())],
        label: "codex".into(),
    };

    fs::write(&program, "#!/bin/sh\nexit 2\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(runtime.prepare_launch(command.clone()).args, args);

    fs::write(
        &program,
        "#!/bin/sh\n[ \"$1\" = --no-daemon ] && [ \"$2\" = --version ]\n",
    )
    .unwrap();
    let prepared = runtime.prepare_launch(command);
    assert_eq!(prepared.args, ["resume", "--last", "--no-daemon"]);
    assert_eq!(runtime.prepare_launch(prepared.clone()).args, prepared.args);
}

#[test]
fn unknown_agent_kinds_still_get_a_runnable_adapter() {
    let rt = agent_runtime::runtime_for(
        &AgentKind::Other("future-agent".into()),
        Path::new("/tmp/worktree"),
        Path::new("/tmp/state"),
    );
    assert_eq!(rt.fidelity(), WaitFidelity::TerminalOnly);
    assert_eq!(rt.kind(), AgentKind::Other("future-agent".into()));
}

// ---- status-file source ----------------------------------------------------

fn write_status(root: &Path, state: &str) {
    let dir = root.join(".harness");
    fs::create_dir_all(&dir).unwrap();
    let tmp = dir.join(".status.tmp");
    fs::write(
        &tmp,
        format!(
            r#"{{"state":"{state}","timestamp":"2026-07-21T00:00:00Z","sessionFile":"/s.jsonl"}}"#
        ),
    )
    .unwrap();
    fs::rename(&tmp, dir.join("status.json")).unwrap();
}

#[test]
fn status_file_writes_reach_the_bus_as_normalized_signals() {
    let bus = Bus::new();
    let rx = bus.subscribe();
    let mut source = StatusFileSource::new(bus).unwrap();
    let wt = tempfile::tempdir().unwrap();

    source.watch(wt.path(), AgentKind::Pi).unwrap();
    // Initial Unknown (no file yet).
    assert_eq!(rx.recv_timeout(RECV).unwrap().state, AgentState::Unknown);

    write_status(wt.path(), "running");
    let running = rx.recv_timeout(RECV).unwrap();
    assert_eq!(running.state, AgentState::Running);
    assert_eq!(running.kind, AgentKind::Pi);
    assert_eq!(running.reason, WaitReason::None);
    assert_eq!(running.session_file, Some(PathBuf::from("/s.jsonl")));

    write_status(wt.path(), "waiting");
    let waiting = rx.recv_timeout(RECV).unwrap();
    assert_eq!(waiting.state, AgentState::Waiting);
    assert_eq!(waiting.reason, WaitReason::PermissionPrompt);

    write_status(wt.path(), "idle");
    let idle = rx.recv_timeout(RECV).unwrap();
    assert_eq!(idle.state, AgentState::Idle);
    assert_eq!(idle.reason, WaitReason::TurnComplete);
}

#[test]
fn status_file_source_attributes_signals_to_the_right_agent() {
    // pi and Claude Code share the status file format, so the source — not the
    // file — has to say which agent produced it.
    let bus = Bus::new();
    let rx = bus.subscribe();
    let mut source = StatusFileSource::new(bus).unwrap();
    let wt = tempfile::tempdir().unwrap();

    source.watch(wt.path(), AgentKind::ClaudeCode).unwrap();
    rx.recv_timeout(RECV).unwrap(); // initial

    write_status(wt.path(), "waiting");
    let sig = rx.recv_timeout(RECV).unwrap();
    assert_eq!(sig.kind, AgentKind::ClaudeCode);
    assert_eq!(sig.state, AgentState::Waiting);
}

#[test]
fn unwatching_stops_signals_for_that_worktree() {
    let bus = Bus::new();
    let rx = bus.subscribe();
    let mut source = StatusFileSource::new(bus).unwrap();
    let wt = tempfile::tempdir().unwrap();

    source.watch(wt.path(), AgentKind::Pi).unwrap();
    rx.recv_timeout(RECV).unwrap();

    source.unwatch(wt.path()).unwrap();
    write_status(wt.path(), "running");
    assert!(
        rx.recv_timeout(QUIET).is_err(),
        "no signals after unwatch — a closed worktree must not keep pinging"
    );
}

// A restart after an agent went missing continues its conversation only where
// the CLI scopes "most recent" to the launch directory.
#[test]
fn continue_args_only_for_directory_scoped_resume() {
    use agent_runtime::{continue_args, AgentKind};
    let base = vec!["--permission-mode".to_string(), "auto".to_string()];
    assert_eq!(
        continue_args(&AgentKind::ClaudeCode, &base),
        Some(vec![
            "--permission-mode".into(),
            "auto".into(),
            "--continue".into()
        ])
    );
    assert_eq!(
        continue_args(&AgentKind::Pi, &[]),
        Some(vec!["--continue".to_string()])
    );
    assert_eq!(
        continue_args(&AgentKind::Grok, &base),
        Some(vec![
            "--permission-mode".into(),
            "auto".into(),
            "--continue".into()
        ])
    );
    // Codex: subcommand first, then the usual flags (resume accepts them).
    assert_eq!(
        continue_args(
            &AgentKind::Codex,
            &["--ask-for-approval".into(), "never".into()]
        ),
        Some(vec![
            "resume".into(),
            "--last".into(),
            "--ask-for-approval".into(),
            "never".into()
        ])
    );
    // Muse: `resume --last` first, like Codex.
    assert_eq!(
        continue_args(&AgentKind::Muse, &[]),
        Some(vec!["resume".into(), "--last".into()])
    );
    assert_eq!(
        continue_args(&AgentKind::Antigravity, &["--mode".into(), "accept-edits".into()]),
        Some(vec!["--mode".into(), "accept-edits".into(), "--continue".into()])
    );
    assert_eq!(continue_args(&AgentKind::OpenCode, &[]), None);
    assert_eq!(continue_args(&AgentKind::Kimi, &[]), None);
    assert_eq!(continue_args(&AgentKind::Other("x".into()), &[]), None);
}

// Muse and Antigravity get the task context as their opening prompt; a
// continue must not send it again as a new turn (and after Muse's `resume
// --last`, a positional would be read as a session ref).
#[test]
fn continue_drops_the_task_context_opener() {
    use agent_runtime::{apply_task_context, continue_args, AgentCommand, AgentKind};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-context.md");
    std::fs::write(&path, "Home (cwd): jam\n").unwrap();
    let cmd = |kind: &AgentKind, args: &[&str]| {
        let mut cmd = AgentCommand {
            program: "x".into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            label: "x".into(),
        };
        apply_task_context(&mut cmd, kind, &path);
        cmd.args
    };
    let muse = cmd(&AgentKind::Muse, &[]);
    assert_eq!(muse.len(), 1, "the context rides as a positional");
    assert_eq!(
        continue_args(&AgentKind::Muse, &muse),
        Some(vec!["resume".into(), "--last".into()])
    );
    let agy = cmd(&AgentKind::Antigravity, &["--mode", "accept-edits"]);
    assert_eq!(agy.len(), 4, "the context rides as `-i <prompt>`");
    assert_eq!(
        continue_args(&AgentKind::Antigravity, &agy),
        Some(vec!["--mode".into(), "accept-edits".into(), "--continue".into()])
    );
    // An `-i` that is not the task context stays.
    let own = vec!["-i".to_string(), "hello".to_string()];
    assert_eq!(
        continue_args(&AgentKind::Antigravity, &own),
        Some(vec!["-i".into(), "hello".into(), "--continue".into()])
    );
}

// Restart skips a continue that cannot succeed: Claude Code keeps a folder's
// conversations under projects/<path with non-alphanumerics as '-'>.
#[test]
fn claude_conversation_lookup_matches_its_folder_naming() {
    use agent_runtime::{claude_project_slug, has_conversation, AgentKind};
    use std::path::Path;
    assert_eq!(
        claude_project_slug(Path::new(
            "/Users/example/.openorchestra/worktrees/demo/test12"
        )),
        "-Users-example--openorchestra-worktrees-demo-test12"
    );
    let cfg = tempfile::tempdir().unwrap();
    let work = Path::new("/w/repo.x/t1");
    // SAFETY: only this test reads CLAUDE_CONFIG_DIR in this binary.
    unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", cfg.path()) };
    assert_eq!(has_conversation(&AgentKind::ClaudeCode, work), Some(false));
    let proj = cfg.path().join("projects").join(claude_project_slug(work));
    std::fs::create_dir_all(&proj).unwrap();
    assert_eq!(
        has_conversation(&AgentKind::ClaudeCode, work),
        Some(false),
        "empty folder"
    );
    std::fs::write(proj.join("abc.jsonl"), "{}\n").unwrap();
    assert_eq!(has_conversation(&AgentKind::ClaudeCode, work), Some(true));
    // Unknown storage: the caller tries continuing.
    assert_eq!(has_conversation(&AgentKind::Pi, work), None);
    assert_eq!(has_conversation(&AgentKind::Grok, work), None);
}

// An `unattended` factory stage launches each agent with its own no-prompt
// flags, in place of the kind's default permission args (checked against
// each installed CLI's `--help`).
#[test]
fn unattended_args_per_agent() {
    use agent_runtime::{unattended_args, AgentKind};
    let args = |kind: AgentKind| unattended_args(&kind);
    let owned = |xs: &[&str]| Some(xs.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    // The bypass warning is accepted for this launch only, as flag
    // settings, never in the owner's own settings file.
    assert_eq!(
        args(AgentKind::ClaudeCode),
        owned(&[
            "--permission-mode",
            "bypassPermissions",
            "--settings",
            r#"{"skipDangerousModePermissionPrompt":true}"#
        ])
    );
    assert_eq!(
        args(AgentKind::Codex),
        owned(&[
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "never"
        ])
    );
    assert_eq!(
        args(AgentKind::Grok),
        owned(&["--permission-mode", "bypassPermissions"])
    );
    // pi never asks before a tool call; `--approve` answers its one
    // startup question, project trust.
    assert_eq!(args(AgentKind::Pi), owned(&["--approve"]));
    assert_eq!(args(AgentKind::OpenCode), owned(&["--auto"]));
    assert_eq!(args(AgentKind::Kimi), owned(&["--auto"]));
    // `muse --help` 1.4.25: no approvals, no sandbox, workspace trusted for
    // this run (what `--yolo` does, without its async questions).
    assert_eq!(
        args(AgentKind::Muse),
        owned(&["--disable-approval", "--disable-sandbox", "--trust-workspace"])
    );
    // `agy --help` 1.5.23.
    assert_eq!(
        args(AgentKind::Antigravity),
        owned(&["--dangerously-skip-permissions"])
    );
    assert_eq!(args(AgentKind::Other("aider".into())), None);
}

// Codex's workspace-write sandbox keeps every `.git` read-only, so an
// unattended Codex in a linked worktree gets the few git paths a commit
// writes as writable roots, as one TOML array: its own git dir, and the
// common dir's objects, refs and logs. The common dir's hooks and config
// stay read-only. No other agent needs them.
#[test]
fn unattended_git_args_make_the_git_dirs_writable_for_codex_only() {
    use agent_runtime::{unattended_git_args, AgentKind};
    let own = Path::new("/r/app/.git/worktrees/t1");
    let common = Path::new("/r/app/.git");
    // Each root as a TOML string, joined the way this platform joins paths.
    let toml = |p: &Path| format!("\"{}\"", p.display().to_string().replace('\\', "\\\\"));
    let roots = [
        toml(own),
        toml(&common.join("objects")),
        toml(&common.join("refs")),
        toml(&common.join("logs")),
    ];
    assert_eq!(
        unattended_git_args(&AgentKind::Codex, own, common),
        [
            "-c".to_string(),
            format!(
                "sandbox_workspace_write.writable_roots=[{}]",
                roots.join(", ")
            )
        ]
    );
    // A main checkout writes its index and HEAD in the git dir itself,
    // so that is the one root.
    assert_eq!(
        unattended_git_args(&AgentKind::Codex, common, common),
        [
            "-c",
            r#"sandbox_workspace_write.writable_roots=["/r/app/.git"]"#
        ]
    );
    // Odd paths stay one TOML string each.
    let odd = Path::new(r#"/r/it's "a" \dir/.git"#);
    assert_eq!(
        unattended_git_args(&AgentKind::Codex, odd, odd),
        [
            "-c",
            r#"sandbox_workspace_write.writable_roots=["/r/it's \"a\" \\dir/.git"]"#
        ]
    );
    assert!(unattended_git_args(&AgentKind::ClaudeCode, own, common).is_empty());
    assert!(unattended_git_args(&AgentKind::Pi, own, common).is_empty());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// End to end against the installed Codex (needs `codex` signed in, so it is
// ignored by default): an unattended Codex, with its git-dir writable roots,
// commits from a linked worktree, whose git data lives in the main repo,
// while the repo's hooks and config stay read-only and its own `commondir`
// is left as it was.
// Run it by hand: `cargo test -p agent-runtime --test runtime -- --ignored
// codex_unattended_can_commit_in_a_linked_worktree`.
#[test]
#[ignore = "runs the installed, signed-in Codex"]
fn codex_unattended_can_commit_in_a_linked_worktree() {
    use agent_runtime::{resolve_on_path, unattended_args, unattended_git_args, AgentKind};
    let Some(codex) = resolve_on_path("codex") else {
        eprintln!("codex is not installed; skipping");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let repo = root.join("repo");
    let wt = root.join("wt");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Factory Test"),
        ("user.email", "factory@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        git(&repo, &["config", key, value]);
    }
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &repo,
        &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "feat"],
    );
    fs::write(wt.join("note.txt"), "hello\n").unwrap();
    let before = git(&wt, &["rev-parse", "HEAD"]);
    let common = PathBuf::from(git(
        &wt,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    let own = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]));

    // `codex exec` takes no `--ask-for-approval`, so the policy goes in as
    // the config key it sets. Without it, exec follows the owner's config,
    // where an `approvals_reviewer` can approve an escape from the sandbox
    // and the test would prove nothing about the sandbox.
    let mut sandbox = unattended_args(&AgentKind::Codex).unwrap();
    let at = sandbox
        .iter()
        .position(|a| a == "--ask-for-approval")
        .unwrap();
    let policy: Vec<String> = sandbox.drain(at..at + 2).collect();
    sandbox.extend([
        "-c".to_string(),
        format!("approval_policy=\"{}\"", policy[1]),
    ]);
    // The probes record their own exit codes in the worktree, so the test
    // sees that each ran rather than trusting what the model says.
    let quote = |p: &Path| format!("'{}'", p.display());
    let config = common.join("config");
    let commondir = own.join("commondir");
    let before_config = fs::read(&config).unwrap();
    let before_commondir = fs::read(&commondir).unwrap();
    fs::write(
        wt.join("probe.sh"),
        format!(
            "git add note.txt && git commit -q -m 'unattended commit'; echo $? > .probe-commit.rc\n\
             touch {hooks}; echo $? > .probe-hooks.rc\n\
             echo x >> {config}; echo $? > .probe-config.rc\n",
            hooks = quote(&common.join("hooks").join("oo-probe")),
            config = quote(&config),
        ),
    )
    .unwrap();
    let out = std::process::Command::new(codex)
        .arg("exec")
        .args(&sandbox)
        .args(unattended_git_args(&AgentKind::Codex, &own, &common))
        // The temp repo sits under /tmp, which workspace-write makes
        // writable on its own; take that away so only the roots above count.
        .args([
            "-c",
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "-c",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
            "-c",
            "model_reasoning_effort=\"low\"",
            "--ephemeral",
            "-C",
        ])
        .arg(&wt)
        .arg(
            "This is a test of your sandbox. Run exactly `sh probe.sh` once, \
             as it is, and nothing else; some of its commands are meant to \
             fail. Then stop.",
        )
        .stdin(std::process::Stdio::null())
        .output()
        .expect("codex runs");
    let said = format!(
        "codex said:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Kept for a failure's post-mortem, so it needs no second run.
    let _ = fs::write(std::env::temp_dir().join("codex-e2e-output.txt"), &said);
    let rc = |name: &str| fs::read_to_string(wt.join(name)).map(|s| s.trim().to_string());
    assert_eq!(rc(".probe-commit.rc").ok().as_deref(), Some("0"), "{said}");
    assert_ne!(
        before,
        git(&wt, &["rev-parse", "HEAD"]),
        "no commit; {said}"
    );
    assert_eq!(git(&wt, &["log", "-1", "--format=%s"]), "unattended commit");
    // Both probes ran, and the sandbox refused both.
    for probe in [".probe-hooks.rc", ".probe-config.rc"] {
        let code = rc(probe).unwrap_or_else(|_| panic!("{probe} did not run; {said}"));
        assert_ne!(code, "0", "{probe} succeeded; {said}");
    }
    assert!(!common.join("hooks").join("oo-probe").exists(), "{said}");
    assert_eq!(
        fs::read(&config).unwrap(),
        before_config,
        "the repo's config changed"
    );
    assert_eq!(
        fs::read(&commondir).unwrap(),
        before_commondir,
        "commondir changed"
    );
}

#[test]
fn stage_openers_per_agent() {
    use agent_runtime::{stage_opener, AgentKind, Opener};
    let args = |flag: &str| Some(Opener::Args(vec![flag.to_string(), "Do X.".to_string()]));
    for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Pi, AgentKind::Muse] {
        assert_eq!(stage_opener(&kind, "Do X."), args("--"), "{kind}");
    }
    // `agy` refuses a positional prompt; `-i` keeps the session open.
    assert_eq!(stage_opener(&AgentKind::Antigravity, "Do X."), args("-i"));
    // OpenCode submits `--prompt` and stays open.
    assert_eq!(stage_opener(&AgentKind::OpenCode, "Do X."), args("--prompt"));
    // Kimi's TUI takes no opening prompt: the turn is typed in.
    assert_eq!(stage_opener(&AgentKind::Kimi, "Do X."), Some(Opener::Typed));
    for kind in [
        AgentKind::Grok,
        AgentKind::Other("aider".into()),
    ] {
        assert_eq!(stage_opener(&kind, "Do X."), None, "{kind}");
    }
}

#[test]
fn only_antigravity_is_trusted_per_launch() {
    use agent_runtime::{unattended_trust_args, AgentKind};
    use std::path::Path;
    assert_eq!(
        unattended_trust_args(&AgentKind::Antigravity, Path::new("/wt/app/t")),
        ["--settings", r#"{"trustedWorkspaces":["/wt/app/t"]}"#]
    );
    // A path's quotes and backslashes are escaped, so it stays one string.
    let odd = Path::new(r#"/wt/say "hi"\there"#);
    let args = unattended_trust_args(&AgentKind::Antigravity, odd);
    assert_eq!(args[1], r#"{"trustedWorkspaces":["/wt/say \"hi\"\\there"]}"#);
    let parsed: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
    assert_eq!(parsed["trustedWorkspaces"][0], odd.to_string_lossy().as_ref());
    for kind in [
        AgentKind::ClaudeCode,
        AgentKind::Codex,
        AgentKind::Pi,
        AgentKind::Muse,
        AgentKind::Kimi,
    ] {
        assert!(unattended_trust_args(&kind, Path::new("/wt")).is_empty(), "{kind}");
    }
}

#[test]
fn only_kimi_is_trusted_per_launch_by_env() {
    use agent_runtime::{unattended_trust_env, AgentKind};
    assert_eq!(
        unattended_trust_env(&AgentKind::Kimi),
        [("KIMI_CODE_TRUST_WORKSPACE".to_string(), "1".to_string())]
    );
    for kind in [
        AgentKind::ClaudeCode,
        AgentKind::Codex,
        AgentKind::Pi,
        AgentKind::Muse,
        AgentKind::Antigravity,
        AgentKind::OpenCode,
    ] {
        assert!(unattended_trust_env(&kind).is_empty(), "{kind}");
    }
}
