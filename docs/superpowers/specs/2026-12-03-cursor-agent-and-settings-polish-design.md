# Cursor as a built-in agent, and Settings → Agents polish — design

Approved 2026-12-03: user asked to make Cursor a built-in agent ("someone
important is using Cursor") and approved my pick for the custom-agent rows.

## Intent

Cursor's CLI only works today as a custom agent the user adds by hand, with
two rows of hook settings under it. Pieces already exist (a Cursor icon, a
`~/.cursor/hooks.json` installer, "Auto" mapping the name `cursor` to it).
Making it built-in gives it the same footing as the other eight agents. The
Settings → Agents list also has three visual faults the user spotted.

## Goals

- **Cursor built-in** (`AgentKind::Cursor`, key `cursor`, shown as "Cursor"):
  in agent tabs and as a task's agent, with its icon, sidebar status
  (busy/idle via `beforeSubmitPrompt` and `stop` hooks in `~/.cursor/hooks.json`,
  the existing installer, alongside the user's own hooks), an install link in
  preflight/Settings, and the Remote web UI icon.
- **Launch:** default command `cursor-agent` — not `agent`, because Grok's CLI
  also installs a binary named `agent` and it can be first on PATH (it is on
  the user's machine). Continue a tab's last chat with `cursor-agent resume`.
  Task context is the opening prompt (no system-prompt flag), as for Muse/agy.
  Unattended args `--force`; not factory-supported yet (as Muse/agy).
- **Migration:** a custom agent named `cursor` or `cursor-agent` becomes the
  built-in: its command, enabled flag and order carry over and the custom
  entry goes. Registry/task records with agent `cursor`/`cursor-agent` load as
  Cursor.
- **Docs:** README, site, CHANGELOG and CONTRIBUTING list nine agents,
  alphabetically: Claude Code, Codex, Cursor, Google Antigravity, Grok, Kimi,
  Muse Code, OpenCode, pi.
- **Settings polish:** the name column fits "Google Antigravity" and every
  agent's name has a tooltip; an off switch shows its track (visible outline);
  a custom agent's Status/Hooks rows collapse behind a one-line
  "Status: <value> ▸" toggle, closed by default.

## Non-goals

- Factory support for Cursor; Cursor's IDE; `waiting on you` status
  (`beforeShellExecution` fires for every command, not only approvals, so it
  can't mean waiting).

## Anti-goals

- Touching the user's other `~/.cursor/hooks.json` entries (they have
  Superset hooks there): ours is one marked entry, gated on `HARNESS_AGENT`.

## Approach (one sensible way)

Follow the Muse/Antigravity commit (2f8ddb5) as the template for a new agent,
reusing the existing Cursor hook installer from `configurable.rs` instead of a
new shim. Rejected: keeping Cursor custom with better defaults (still two rows
of setup, no install link, no first-class name).

## My calls

`cursor-agent` as the command; `resume` for continue; best-effort status only;
`--force` for unattended; install commands from Cursor's docs
(`curl https://cursor.com/install -fsS | bash`, Windows
`irm 'https://cursor.com/install?win32=true' | iex`) — verified against
cursor.com before use.

## Left to the builder

Names, test layout, exact tooltip text, the disclosure's look (match the
existing small links in Settings).

## Outcome (2026-12-04)

The Settings polish shipped (6fdaf82). Cursor as a built-in agent was built
and reviewed, then dropped by the user's decision: Cursor's CLI docs now
redirect to Grok Build ("Cursor is now Grok Build"), and Grok is already a
built-in agent. A custom agent named `cursor` stays custom, as before.
