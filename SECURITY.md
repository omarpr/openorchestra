# Security policy

## Reporting a vulnerability

Please **don't** open a public issue. Report it privately through GitHub:
**Security → Report a vulnerability** on this repository
([direct link](https://github.com/omarpr/openorchestra/security/advisories/new)).

Include what you found, how to reproduce it, and what an attacker could do with
it. You'll get an acknowledgement within a few days. Fixes ship in the next
release, and you'll be credited in the advisory unless you'd rather not be.

## Supported versions

Only the latest release gets security fixes. Update with
`brew upgrade --cask omarpr/tap/openorchestra` (the cask lives in the
`omarpr/tap` tap, as in the README's install line) or by downloading the
newest `.dmg`.

## Scope

openOrchestra runs entirely on your Mac. The parts most worth a look:

- **Phone remote control** (`crates/remote`): the HTTPS server, pairing codes,
  device tokens, the local certificate authority, and the LAN-only peer filter.
- **The A2A broker** (`crates/a2a-broker`): the localhost agent-to-agent
  channel.
- **Setup and teardown scripts**: a project's scripts (in
  `~/.openorchestra/hooks/`, never in the repository), scripts an older version
  left in a repository's `.openorchestra/` (read only until they're moved) and
  a task's own `setup.sh`/`teardown.sh` run only after you approve them, and
  ask again when they change.
- **The software factory** (`crates/factory` and the `factory_*` modules in
  `crates/harness-app`): see the next section.
- **The Linear sign-in** (`crates/linear`, `crates/harness-app/src/linear_http.rs`
  and `workspace/linear.rs`): OAuth through Linear's official MCP server. The
  session is kept in the macOS Keychain (Credential Manager on Windows), and the
  app's only network HTTP client sends to `https` hosts on `linear.app` alone,
  following no redirect. Nothing is sent before you sign in.
- **State under `~/.openorchestra`**: written with private permissions.

## The software factory and unattended workflows

A factory run hands a request to agents, stage by stage. Its prompts include
text that can come from the repository being worked on, or from wherever the
request came from: the request brief, a picked Linear ticket's text (attached
under a header saying whose text it is), earlier stages' outputs, and an
instruction to follow the repo's `CLAUDE.md`/`AGENTS.md`. Treat all of it as
untrusted input to an agent that acts with your permissions.

A workflow's `permissions` decide what that means:

- **`guarded`** (the default): each agent asks before doing anything its own
  permission rules don't allow, and you answer in its tab.
- **`unattended`** (opt-in per workflow, with a warning in the editor): Claude
  Code runs with `--permission-mode bypassPermissions`, and Codex with
  `--ask-for-approval never` inside its `workspace-write` sandbox. Prompt
  injection then stops being *a prompt you review* and becomes *code that
  runs while you sleep*, with the Mac kept awake. A Claude Code stage can do
  anything you can; a Codex stage can write only to its worktree and the
  git paths a commit needs. Only use unattended workflows on repositories and
  requests you trust.

What the app does on its own side, whatever the agents do:

- Only the app pushes and opens PRs, never an agent. It checks the worktree's
  git link before every git command it runs.
- For an unattended run, the app's own git commands (rebase, switch, fetch,
  push) run with no hooks, fsmonitor or askpass from the repository's config.
- A verify stage follows a verification skill that the repository supplies,
  or that an earlier verify run wrote, only after you approve its exact
  content.
- Folder trust written into Claude Code's and Codex's configs for an
  unattended run is taken back once the worktree is gone.
- Stage prompts are never written through a `.harness` link the repository
  commits. Run files whose ids, stage names or refs aren't plain are skipped.

What it can't promise: **the merge gate trusts the verify agent's own
report.** Marking a PR ready rests on the verify stage's `works`, `risk` and
proof results, which that agent writes itself, and on the PR's CI being green,
which the repository defines. The app checks that verify changed no code and
that nothing was committed after it, but not what the proof shows. The gate
catches a careless agent, not a hostile repository or request. Review an
unattended run's PR as you would any contributor's.

Out of scope: vulnerabilities in the agent CLIs themselves (Claude Code, Codex
and others), in tmux, or in zed's crates. Please report those upstream.

Dependency advisories are checked on every `Cargo.toml`/`Cargo.lock` change and
weekly by [`security-audit.yml`](.github/workflows/security-audit.yml).
