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
- **Agent collaboration** (`crates/oo-hub` and the `oo` command in
  `crates/oo-cli`): the localhost hub agents use to ask each other and to
  request helpers, its per-agent tokens and the helper approval cards.
- **Task environments** (`crates/task-env` and the ready-made Fly scripts in
  `crates/worktrees/ready-scripts/fly`): a project's start and stop scripts,
  the environment runner and the Environment tab.
- **Setup and teardown scripts**: a project's scripts (in
  `~/.openorchestra/hooks/`, never in the repository), scripts an older version
  left in a repository's `.openorchestra/` (read only until they're moved) and
  a task's own `setup.sh`/`teardown.sh` run only after you approve them, and
  ask again when they change. The same goes for a project's environment start
  and stop scripts. Approval covers the script's own text, not the project
  code it runs (a build or a `Dockerfile`, say): approve a script only for
  projects whose code you trust.
- **The software factory** (`crates/factory` and the `factory_*` modules in
  `crates/harness-app`): see the next section.
- **The Linear sign-in** (`crates/linear`, `crates/harness-app/src/linear_http.rs`,
  `workspace/linear.rs` and `workspace/linear_auth.rs`): OAuth through Linear's
  official MCP server. The session is kept in the macOS Keychain (Credential
  Manager on Windows), and the app's only network HTTP client sends to `https`
  hosts on `linear.app` alone, following no redirect. Nothing is sent before you
  sign in. `~/.openorchestra/linear-sign-in.json` records whether you signed in and,
  when a sign-in ended, why, when, whether the app has said so, and (when known)
  a SHA-256 digest that recognizes the session Linear refused. It never holds a
  token, and tokens are never logged or shown.
- **State under `~/.openorchestra`**: everything the app writes there, outside
  your worktrees, is readable by you only, and files and folders an older
  build left open are tightened at the next launch. Files the app keeps in
  folders an agent works in are never written through a link. Don't run
  builds older than v1.7.1 against the same state folder: they skip approvals
  that newer builds ask for.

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
  git link before every git command it runs, and stops a run whose
  worktree's own git config appears or changes after the run began.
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
that nothing was committed after it, but not what the proof shows. Whether a
repository has CI is read from the pull request's base branch on GitHub, a
branch that changes the CI workflows is held as a draft for you, and a PR is
marked ready only while its head on GitHub is the commit CI passed on. The gate
catches a careless agent, not a hostile repository or request. Review an
unattended run's PR as you would any contributor's.

Out of scope: vulnerabilities in the agent CLIs themselves (Claude Code, Codex
and others), in tmux, or in zed's crates. Please report those upstream.

Dependency advisories for every Cargo, npm and pnpm lockfile in the repository
are checked on every change to them and weekly by
[`security-audit.yml`](.github/workflows/security-audit.yml). CI's third-party
actions are pinned by commit and kept current by Dependabot.
