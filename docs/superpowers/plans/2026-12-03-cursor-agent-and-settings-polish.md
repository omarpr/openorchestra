# Cursor built-in agent and Settings polish Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix three faults in Settings → Agents, then make Cursor's CLI a built-in agent.

**Architecture:** Task 1 is layout-only in `ui/settings.rs`. Task 2 adds `AgentKind::Cursor` end to end, following commit 2f8ddb5 (Muse/Antigravity) file by file, reusing the existing Cursor hook installer from `agent-runtime/src/configurable.rs`.

**Tech Stack:** Rust (agent-runtime, worktrees, harness-app/GPUI), TypeScript (web/remote).

**Spec:** `docs/superpowers/specs/2026-12-03-cursor-agent-and-settings-polish-design.md`

## Global Constraints

- `crates/harness-app` is its own Cargo workspace: from that directory `cargo test --bin harness-app` and `cargo clippy --bin harness-app -- -D warnings`. Never `cargo fmt` there. Root crates: `cargo test -p agent-runtime -p worktrees`, `cargo clippy -p agent-runtime -p worktrees --all-targets -- -D warnings`. web/remote: `npm test` (and its lint, as the Muse commit did).
- Cursor: key `cursor`, display name `Cursor`, default command `cursor-agent`, continue `cursor-agent resume`, unattended args `--force`, not factory-supported. Status from `beforeSubmitPrompt` (busy) and `stop` (idle) in `~/.cursor/hooks.json` via the existing installer (`HARNESS_CURSOR_HOME` override kept), never touching other entries.
- Legacy `cursor` and `cursor-agent` agent names (custom agent prefs, registry and task records) become `AgentKind::Cursor`; a migrated custom pref keeps its command, enabled flag and order.
- Agent lists in docs, alphabetical: Claude Code, Codex, Cursor, Google Antigravity, Grok, Kimi, Muse Code, OpenCode, pi.
- Each user-visible commit adds a line under `## Unreleased` in `CHANGELOG.md` (Added or Fixed).
- Implementers never commit, never change git state, never dispatch subagents, never start the app, never run real agents or touch the user's tmux or real `~/.cursor`.

## Review Focus

1. A user with a custom `cursor` agent set up today: after upgrade, one Cursor row (built-in), their command and on/off kept, no leftover custom row. Test in Task 2.
2. The user's own `~/.cursor/hooks.json` entries (e.g. other tools' hooks) survive our install byte-for-byte apart from our entry. Test in Task 2 (existing installer tests may cover it — extend if not).
3. Old registry/task JSON with agent `"cursor-agent"` loads as Cursor and saves back as `"cursor"`. Test in Task 2.
4. Default command is `cursor-agent`, never `agent`. Test in Task 2.
5. Settings: a custom agent still reaches its Status/Hooks choices (one click). Check in Task 1.

---

### Task 1: Settings → Agents polish

**Files:** Modify `crates/harness-app/src/workspace/ui/settings.rs` (agent name column ~1364, the switch ~50-62, the custom-agent signal rows `render_agent_signal_row` ~1700-1830 and its call ~1640), `crates/harness-app/src/workspace.rs` if a per-agent "expanded" set needs a home, `CHANGELOG.md` (`### Fixed`).

- Name column wide enough for "Google Antigravity" at `text_sm` with its icon (no truncation of any built-in name); every agent's name gets a tooltip with its full name (keep Codex's special tooltip).
- Switch off-state: a visible track — border `hx.border2` (or the theme's stronger border) and a background distinct from `surface2`, so an off switch reads as a switch in dark themes.
- Custom agents: the Status/Hooks rows are replaced by one line `Status: {Off|Best effort|Exact} ▸` (a small link); clicking toggles the two rows open (`▾`). Closed by default; open state is per agent key, in memory only.
- CHANGELOG `### Fixed`: `- Settings → Agents shows Google Antigravity's full name, off switches are visible in dark themes, and a custom agent's status options fold under one line.`
- [ ] Pure test where possible (e.g. a helper producing the `Status: …` label from the pref); otherwise state in the report that it's layout-only.
- [ ] Run app tests + clippy.

### Task 2: Cursor as a built-in agent

**Files:** follow `git show 2f8ddb5 --stat` and mirror each file's change for Cursor: `crates/worktrees/src/registry.rs` (enum, `as_str`, parse incl. legacy `cursor-agent`, `known()` order), `crates/agent-runtime/src/{lib.rs,cursor.rs (new)}` + `configurable.rs` (move `install_cursor_hooks` to a shared function both use), `crates/agent-runtime/tests/{adapters.rs,runtime.rs}`, `crates/harness-app/src/{app_assets.rs,platform.rs,preflight.rs,tmux.rs,workspace/agents.rs,workspace/state.rs,workspace/tab_look.rs}`, Settings prefs migration (where agent prefs load), `web/remote/src/{components/AgentIcon.tsx,lib/agents.ts,lib/agents.test.ts}`, `README.md`, `site/index.html`, `CONTRIBUTING.md`, `CHANGELOG.md` (`### Added`).

- Install fix (verify on cursor.com first and record the URL in the report): macOS/Linux `curl https://cursor.com/install -fsS | bash`; Windows `powershell -NoProfile -Command "irm 'https://cursor.com/install?win32=true' | iex"`.
- Remove the `Other("cursor" | "cursor-agent")` special cases (icon, Auto hook mapping) now that Cursor is built-in, keeping Auto's mapping for other custom names.
- CHANGELOG `### Added`: `- Cursor's CLI (\`cursor-agent\`) runs as a built-in agent, in agent tabs and as a task's agent, with sidebar status. A custom agent named cursor becomes it, keeping your command.`
- Docs: every agent list gets Cursor in alphabetical place (README tagline, intro, Agent and shell tabs; site title, meta/og/JSON-LD descriptions, lede, Bring any agent card, FAQ ×2). Site must still parse and its JSON-LD stay valid.
- [ ] **Failing tests:** `cursor_launches_cursor_agent_with_prompt` (default command, task context as opening prompt), `cursor_continue_uses_resume`, `cursor_hooks_keep_other_entries` (a hooks.json with another tool's entries → only our marked entry added), `legacy_cursor_agent_names_load_as_cursor` (registry + task JSON round trip), `custom_cursor_pref_migrates_to_builtin` (command/enabled/order kept, custom entry removed), web `agents.test.ts` case for cursor.
- [ ] Implement; run all crate tests, app tests + clippy, web tests.
