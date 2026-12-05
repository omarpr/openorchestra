<p align="center">
  <img src="assets/openorchestra_1024.png" width="96" height="96" alt="openOrchestra app icon">
</p>

<h1 align="center">openOrchestra</h1>

<p align="center">
  <a href="https://github.com/omarpr/openorchestra/actions/workflows/ci.yml"><img src="https://github.com/omarpr/openorchestra/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="https://github.com/omarpr/openorchestra/releases/latest"><img src="https://img.shields.io/github/v/release/omarpr/openorchestra?sort=semver&label=release" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License GPL-3.0-or-later"></a>
</p>

<p align="center"><b>A native, local-only agentic development environment (ADE) for running Claude Code, Codex, Google Antigravity, Grok, Kimi, Muse Code, OpenCode and pi in parallel, with a software factory that turns a request into a reviewed draft pull request.</b></p>

<p align="center"><a href="https://omarpr.github.io/openorchestra/">Website</a> · <a href="https://github.com/omarpr/openorchestra/releases/latest">Download</a> · <a href="#openorchestra-vs-conductor-and-claude-squad">Compare</a></p>

openOrchestra is a native macOS app, with Windows in beta. Give its **software
factory** a request and it takes it through spec, implementation, review by a
second agent and a check of the change in your running app. You get back a
draft pull request with screenshots and a merge-risk rating. You can also run
Claude Code, Codex, Google Antigravity, Grok, Kimi, Muse Code, OpenCode, pi or a
custom CLI yourself in parallel Git worktrees, then review their
changes in an embedded Zed editor. Everything runs on your machine: there's no
openOrchestra account and no telemetry. The exceptions are opt-in: once you sign
in to Linear, picking a ticket and commenting on it call Linear's servers, and
with `gh` signed in, New Task lists GitHub issues and the factory comments on
them through it, as the app already reads pull requests and CI. A copy of your
code leaves your machine only through a project script you approved. Task
environments, which are on the way, add ready-made scripts that run a project
on a machine you choose, under the same rule.

![The page-updated task selected in Tasks, with its pi terminal showing commit output and Git history open on the right](docs/screenshots/running-agent.png)

## Install

```sh
brew install --cask omarpr/tap/openorchestra
```

Or download the signed, notarized universal DMG for Apple Silicon and Intel.
[GitHub Releases](https://github.com/omarpr/openorchestra/releases/latest)

Requires **macOS 12 or later**, **Git**, and **tmux**. Homebrew installs tmux with
the app. Install and sign in to the agent CLI you want to use. Install and
authenticate `gh` to show pull request and CI status and to pick GitHub issues.

**Windows 10/11 (beta):** there is no download yet; build and install it from
source as described in [Windows (beta)](#windows-beta). It needs
[Git for Windows](https://git-scm.com/download/win) (agents run through Git
Bash) and no tmux.

## openOrchestra vs Conductor and Claude Squad

Many tools run coding agents in parallel worktrees. openOrchestra also takes
work from a request to a verified pull request and gives you a real editor to
review it in.

| | openOrchestra | Conductor | Claude Squad |
|---|---|---|---|
| Form | Native desktop app (Rust + GPUI) | Mac app | Terminal UI (Go) |
| Request → spec → build → agent review → in-app check → draft PR | **Yes, the software factory** | Not documented (Routines run a saved prompt from a webhook) | No |
| Editing in the app | **Embedded Zed, with language servers and project search** | Diff viewer; open the workspace in your IDE | Diff tab |
| Agents keep running after you quit | Yes (tmux; a bundled session host on Windows) | Not documented | Yes, through tmux |
| One task across several repos, with a coordinator agent | Yes; agents ask each other with the `oo` command | Not documented | Not documented |
| Telemetry | **None** | Usage analytics and crash logs | Not documented |
| License | GPL-3.0-or-later | Proprietary | AGPL-3.0 |
| Platforms | macOS, Windows (beta) | macOS | Not stated; needs tmux |

Checked against each project's own docs and README on 2026-11-30. "Not
documented" means we couldn't find it in their docs, not that it's missing.
Claude Squad is a good fit if you'd rather stay in the terminal, and Conductor
offers cloud workspaces for teams, which openOrchestra doesn't.

openOrchestra isn't related to Open Orchestrator, a separate Python CLI for
worktrees and agents.

## Features

![The completed page-updated factory run with its pipeline and the verification stage’s desktop and mobile screenshots](docs/screenshots/factory-run.png)

- **Software factory.** Hand openOrchestra a request and a workflow carries it
  from triage through spec, implementation and a review by a second agent to a
  draft pull request, then watches CI until it's green. A plan stage can split a
  big idea into stacked PRs: its card says why, and you split it or build it as
  one PR. Each workflow sets the agent, model and effort per
  stage, and can run unattended. A verify stage tests the change in the running
  app and attaches screenshots to the PR with a merge-risk rating. High-risk or
  unproven PRs stay drafts until you decide. Edit or duplicate workflows in the
  Workflows view. Start a task from a Linear ticket or a GitHub issue: New Task
  lists the ones with your factory label or finds one by search or number,
  attaches its text, and the run comments the PR link back on it. A GitHub
  issue is closed by the PR when it merges, except when the run is split into
  stacked PRs or the task also has a Linear ticket: then close the issue
  yourself. The factory is in preview.
- **Parallel tasks.** Press `⌘N` to start a task on its own branch and worktree.
  Multi-repository tasks can run a specialist in each repo and a coordinator
  that hands each repo its part with `oo`. Setup and teardown hooks can prepare
  or clean up worktrees. Archived tasks keep their branches and can be
  restored from the Archived panel in the sidebar.
- **Agents work together.** Every agent you open in a task or a project's
  worktree gets an `oo` command: it lists the agents there, asks one a question
  and gets the answer typed into its terminal, and can ask you to let a helper
  agent join any task or worktree. A helper opens as a new tab only once you
  approve it. The row's menu has an Agent activity view of who asked whom. A short `openorchestra-oo` skill teaches
  Claude Code, Codex, Antigravity and other agents that read `~/.agents/skills`
  how to use it; Settings → Agents turns it off.
- **Agent and shell tabs.** Run Claude Code, Codex, Google Antigravity, Grok, Kimi,
  Muse Code, OpenCode, pi or a custom CLI. tmux keeps sessions running when you quit and lets you reattach
  when you reopen the app. The sidebar tracks agent activity, Git changes, pull
  requests, and CI. Native notifications take you back to agents that need input.
  A task's or worktree's pull request is watched for review comments, failing
  CI and merge conflicts, and you can merge it from its row's menu.
- **Embedded Zed editor.** Open the editor with `⌘E`. Browse files, quick-open
  with `⌘P`, search the project, preview Markdown, and use syntax highlighting
  and language-server support.
- **Diff review.** Choose a comparison base, switch between unified and split
  diffs, mark files reviewed, and leave line comments. Copy comments into an
  agent prompt or save them as Markdown.
- **Review Overview.** Generate a branch and working-tree review with Claude
  Code, Codex, Grok or pi. Follow the report’s links into the editor and open
  a follow-up chat with supported agents.
- **Local development servers.** The Ports panel finds listening services,
  including Docker-published ports, and lets you open or copy their URLs.
  WebKit browser tabs can open local development links alongside the editor and
  terminals.
- **Phone and tablet access.** Share individual agent or shell tabs on your
  local network. Follow conversations or use the terminal, send replies and
  screenshots, and dictate on supported Macs. [Remote setup](docs/remote-control.md)
- **Resource monitoring.** See CPU and memory usage for the app and its
  worktrees, including agent processes.

<details>
<summary>Factory checkpoint, editor and diff review screenshots</summary>

![A factory run paused at its self-review stage, waiting for approval, with the review's verdict and Send feedback and Approve buttons](docs/screenshots/factory-approval.png)

![The embedded editor showing report.py with Python syntax highlighting and the file selected in the Files rail](docs/screenshots/inside-editor.png)

![The Review panel listing changed files and showing the two lines added to index.html](docs/screenshots/embedded-diff.png)

</details>

## Develop

Run `make run` for the debug app or build a local app bundle.

```sh
make setup && make app && open dist/openOrchestra.app
```

View or rebind shortcuts in **Settings → Shortcuts** (`⌘,`).
[Development setup and contribution guide](CONTRIBUTING.md#development-setup)

### Windows (beta)

The app also builds natively on Windows 10/11, with no admin rights and no
Visual Studio: rustup with the GNU toolchain as its default (`rustup default
stable-x86_64-pc-windows-gnu`) and [WinLibs](https://winlibs.com) GCC (POSIX
threads, MSVCRT) in `~\tools\mingw64` or `$env:OO_MINGW`. From PowerShell:

```powershell
.\make setup     # check the toolchain
.\make run       # build and run the debug app
.\make install   # release build, installed per user with a Start menu entry
```

Browser tabs use Edge WebView2 and notifications are Windows toasts. Agents
launch through Git Bash. There is no tmux on Windows: the app bundles
`oo-session.exe`, which keeps agents and shells running after you quit, and
their tabs reattach when you reopen the app. Closing a tab ends its session.
⌘ shortcuts are Alt in the app and Ctrl in the editor (**Settings →
Shortcuts**, `Alt+,`).

## Community

Join the [Slack community](https://join.slack.com/t/openorchestra-group/shared_invite/zt-4h5n9li83-bbPit9xyTUvizQt7wh9bgQ),
report bugs or request features in [GitHub Issues](https://github.com/omarpr/openorchestra/issues),
or follow the [security reporting policy](SECURITY.md).

## Contributors

<table>
  <tr>
    <td align="center">
      <a href="https://github.com/omarpr">
        <img src="https://avatars.githubusercontent.com/u/4412916?v=4" width="88" height="88" alt="omarpr"><br>
        <sub><b>omarpr</b></sub>
      </a>
    </td>
    <td align="center">
      <a href="https://github.com/joeswiggin">
        <img src="https://avatars.githubusercontent.com/u/4819705?v=4" width="88" height="88" alt="joeswiggin"><br>
        <sub><b>joeswiggin</b></sub>
      </a>
    </td>
    <td align="center">
      <a href="https://github.com/jakesorce">
        <img src="https://avatars.githubusercontent.com/u/801470?v=4" width="88" height="88" alt="jakesorce"><br>
        <sub><b>jakesorce</b></sub>
      </a>
    </td>
  </tr>
</table>

See all [contributors](https://github.com/omarpr/openorchestra/graphs/contributors).

[Changelog](CHANGELOG.md) · [Code of Conduct](CODE_OF_CONDUCT.md) · [GPL-3.0-or-later](LICENSE)
