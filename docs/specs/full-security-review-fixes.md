# Full security review, December 2026: fixes

Status: draft, 2026-12-05. Factory run run-1796506697, spec stage.

## Problem

The owner asked for a full security review of openOrchestra and fixes for
what worries us. The last whole-app review was at 9622992 (PR #33). The
102 commits since then added surface nobody has reviewed: `oo` agent
collaboration (`crates/oo-hub`, `crates/oo-cli`, helper spawning), task
environments (`crates/task-env`, the ready-made Fly scripts), PR watch and
merge, GitHub issue picking, runs followed across app instances (#54) and
new agent kinds.

This stage did the audit: six static audits, one per trust boundary, plus
`cargo audit`, `pnpm audit` and `npm audit` on every lockfile. The lead
reviewer then read the code behind every high and medium finding. S-7's
end-to-end effect rests on the auditor's reproduction in a scratch repo.
The result is the ranked list below and the fixes to make.

**Disclosure.** The repository is public and `SECURITY.md` asks for
private reporting. Under a split, this file ships in the first item's pull
request, before later items are fixed. So it names each defect's class,
its area, the fix and what users see, and never gives attack steps. The
full record, with scenarios, preconditions and line numbers, is the local,
uncommitted `SECURITY-REVIEW-2026-12-05.md` at the worktree root.
`.gitignore` already keeps `SECURITY-REVIEW-*.md` out of history. Later
stages read it there; if it is missing, ask the owner, and never copy its
detail into a committed file, PR text or commit message.

**Verdict.** No finding lets someone in from outside without
authentication. The phone server, Linear OAuth, the update check, the
hub's HTTP layer and git/gh argument handling all held up. Two findings
are high. Each breaks a promise the app makes: that untrusted text stays
inert, and that a sandboxed agent stays in its sandbox.

## Findings

IDs match the local record. Severity is the reviewer's. "Fix" means it is
in scope (D1).

| ID | Sev | Area | Defect (class) | Plan |
|---|---|---|---|---|
| S-1 | High | launch | Agent launch lines are quoted in a way that is not safe for every login shell the app supports | Fix |
| S-2 | High | tasks | The app writes and runs its own task files inside a folder an agent works in, without guarding against that agent | Fix |
| S-3 | Med | oo-hub | Agents' `oo` tokens are exposed to other accounts on the Mac | Fix |
| S-4 | Med | status | A transcript path taken from a worktree status file is trusted and read without a bound | Fix |
| S-5 | Med | panes | Text the app types into agent panes is not held back at unsafe moments, and some pane targets are not exact | Fix |
| S-6 | Med | factory | A stage's question text is posted verbatim to the picked GitHub issue or Linear ticket | Fix |
| S-7 | Med | factory | An unattended Codex stage can influence git config that the app's own git honours, in some repositories | Fix |
| S-8 | Med | oo-hub | "Always allow for this task" is broader and longer-lived than its card says; one agent name isn't reserved | Fix |
| S-9 | Med | Fly | The Fly start script can upload untracked secrets | Fix |
| S-10 | Med | scripts | The script approval dialog shows paths, not content (open since 2026-11-20) | Fix |
| S-11 | Med | release | Release builds and signing share an account with unattended agents | Decide (Q3) |
| S-12 | Low | state | Some state files and folders are not private; failing to secure the state folder is only logged | Fix |
| S-13 | Low | oo-hub | The hub's token file stores tokens in the clear | Fix |
| S-14 | Low | agent config | Writes to global Codex/Cursor config can drop user hooks or loosen file modes; two quoting slips | Fix |
| S-15 | Low | PR flow | The CI gate and merge/mark-ready rely on state the agent's branch controls or that can move after the check | Fix |
| S-16 | Low | UI | Two kinds of link open without a scheme check | Fix |
| S-17 | Low | factory | Some run-file and workflow fields aren't validated; one gh call and one read lack the usual hardening | Fix |
| S-18 | Low | hub/broker | Hub connection slots can be held by one caller; the A2A broker trusts a self-claimed tenant | Fix |
| S-19 | Low | Fly | The Fly staleness loop runs git without the usual hardening | Fix |
| S-20 | Low | CI | Actions pinned by tag; some lockfiles not audited; a stale audit ignore; cask update doesn't check the DMG's signature | Fix |
| S-21 | Low | remote | Trusted-network choice on a VPN; pairing request checks; device name characters | Fix |
| S-22 | Low | launch | Relative PATH entries may be kept (suspected) | Confirm, then fix |
| S-23 | Low | state | Builds older than v1.7.1 skip newer gates when they share `~/.openorchestra` | Docs only |

Recorded, not changed (design-level): what a read-only phone can see, the
plain-HTTP setup port serving the CA, same-account writers of `remote.json`,
`trusted.json` and `environments.json`, the merge gate trusting verify's
own report (F-3), and the other accepted items in the local record.

## Behavior

What users see after the fixes. Everything not listed is unchanged.

- **Script approval (S-10).** The approval dialog shows each script's full
  text in a scrollable monospace view. When it asks again because a script
  changed, it shows what changed since the last approval. A script the
  dialog can't show (too large, not text) says so and is not approved by
  default.
- **Task files (S-2).** The coordinator keeps its working folder, and its
  conversations continue as before. `HARNESS_TASK_CONTEXT` points to a new
  path in an app-only folder. Setup and teardown run the exact text you
  approved, even if the file changes afterwards. A changed file asks again
  next time.
- **Typed messages (S-5).** A message, reply or notice for an agent that
  is showing a permission prompt waits until the prompt is answered, then
  arrives. A helper's first prompt is not typed if the helper is no longer
  running; the request then shows "The helper exited before it got the
  request."
- **Always allow (S-8).** "Always allow" on a spawn card covers that task
  and that agent kind only. The card shows the helper's name and kind. A
  task with an always-allow has "Stop always allowing" in its row menu.
  Archiving a task clears it, and a new task with the same name never
  inherits it.
- **Issue and ticket comments (S-6).** When a stage asks a question, the
  issue or ticket gets "openOrchestra is waiting on a question." with no
  question text.
- **Fly (S-9, S-19).** Deploys always leave out `.env*`, `.harness/`,
  `.git`, `*.pem` and `*.key`, on top of the project's own `.dockerignore`.
  The "no .dockerignore" note now says those are left out.
- **Merge (S-15).** If the PR head moved after the merge dialog opened, the
  merge is refused: "This PR changed since you opened this. Reopen it to
  check again." A factory run whose branch changes `.github/workflows/` is
  held as a draft with that reason.
- **Unattended git (S-7).** If a run's per-worktree git config appears or
  changes during the run, the run stops: "The worktree's git config
  changed. Check it, then Retry."
- **Links (S-16).** Only http and https links open from environment cards
  and PR-news cards; others show as plain text.
- **Remote (S-21).** On a full-tunnel VPN, "Add a device" trusts the Wi-Fi
  or Ethernet network, not the VPN.
- **Startup (S-12).** If the app can't make `~/.openorchestra` private, it
  says so in an error note and continues.
- **No visible change:** S-1, S-3, S-4, S-13, S-14, S-17, S-18, S-20,
  S-22.

App text follows the house style: no em-dashes, no Oxford commas, list
dialogs say Close.

## Approach

Six pull requests by area (D3). Each fix gets a regression test that fails
before it. The local record has line numbers, preconditions and the exact
cases each test should cover.

### PR 1: launch lines and typed input (S-1, S-5, S-14 quoting, S-22)

- `crates/harness-app/src/tmux.rs` (`shell_quote`, `agent_command_line`,
  `agent_script`, `send_keys`, `send_key`, `pane_in_mode`,
  `cancel_copy_mode`), `crates/worktrees/src/login_shell.rs`,
  `crates/harness-app/src/terminal_pane.rs`.
- Quote for the login shell that parses the line: POSIX quoting for
  sh-family shells, fish's own rules for fish. For a shell the app doesn't
  know, keep untrusted text (brief, helper prompt, task context, env
  values) off the line: pass each in a `HARNESS_ARG_<n>` variable and
  reference it as `"$HARNESS_ARG_<n>"`. Round-trip tests per shell; the
  fish test runs when fish is installed.
- Every pane command uses `exact_target(name)` plus `:`, and
  `cancel_copy_mode` is built as argv (including `oo-session`'s Windows
  CLI).
- `crates/harness-app/src/workspace/oo_hub.rs` (`tmux_typer`,
  `deliver_to`, the helper-prompt thread), `crates/oo-hub/src/lib.rs`:
  hold delivery while the target is Waiting and retry on tick; re-check
  that the agent (not a shell) is the pane's foreground program right
  before typing. Do not add a prefix character to typed lines: agent CLIs
  give some leading characters a meaning (Claude Code's `#`).
- `crates/agent-runtime/src/configurable.rs`, `codex.rs`: single-quote the
  slug and shim path with the existing `node_command` helper; validate
  slugs when loaded, not only in the UI.
- `crates/harness-app/src/login_env.rs` (S-22): first add a test showing
  whether a relative PATH entry is searched from the child's working
  folder. If it is, drop relative entries when merging. If not, record
  that in the local record and close S-22.

### PR 2: task files and scripts (S-2, S-10, S-9, S-19, S-16 environment link)

- `crates/worktrees/src/tasks.rs`, `hooks.rs`,
  `crates/harness-app/src/workspace/actions/tasks.rs`, `lifecycle.rs`,
  `environments.rs`. The coordinator's working folder stays
  `tasks/<slug>/` (D7).
  - Move `agent-context.md`, the setup runner and the setup exit status
    to an app-only folder no agent starts in. Update every reader
    (`HARNESS_TASK_CONTEXT`, the agent-context path passed to agents, the
    autostart watch).
  - Write the brief and ticket/issue refs by creating a temp file and
    renaming it over the target, so a link there is replaced, not
    followed.
  - Setup and teardown run from an app-only copy of the approved bytes,
    as start and stop already do. The runner is created new (never
    reused) with mode 0700.
- `crates/harness-app/src/workspace/ui/dialogs.rs`, `hooks.rs`: the
  approval dialog shows content, plus a line diff against the last
  approved bytes on re-approval. Approved bytes are kept privately next
  to their hash, with a size cap.
- `crates/worktrees/ready-scripts/fly/start.sh`: generate an ignore file
  outside the worktree (the project's `.dockerignore` plus the fixed
  excludes) and always pass `--ignorefile`; bind `fly proxy` to
  127.0.0.1 explicitly; harden the staleness loop's git as the app's own
  read-only git calls are. Update `crates/worktrees/tests/fly_scripts.rs`.
- `crates/task-env/src/report.rs`, `environments.rs`: http and https only
  for the Open link.

### PR 3: oo-hub tokens and approvals (S-3, S-8, S-13, S-18)

- `crates/harness-app/src/tmux.rs`, `workspace/oo_hub.rs`,
  `crates/oo-cli`: deliver each agent's token without putting it in any
  process's arguments or in the tmux session environment. Preferred:
  write it to a private per-tab file and have the launch line set
  `HARNESS_OO_TOKEN` from it, so agents and the `oo` instructions see no
  change. If that isn't possible for a shell, add
  `HARNESS_OO_TOKEN_FILE`, teach oo-cli to read it, and update the
  instructions that check for the token (`crates/harness-app/src/oo_skill.rs`
  and the task context text in `crates/worktrees/src/tasks.rs`).
- `crates/oo-hub/src/tokens.rs`: store a SHA-256 of each token and
  compare hashes in constant time; per-process temp name; restrict the
  file to the user on Windows, as `crates/remote/src/store.rs` does.
- `crates/oo-hub/src/policy.rs`, `lib.rs`, the spawn card: key
  always-allow by task identity (id plus creation stamp) and agent kind;
  show label and kind; add the revoke action; reserve `coordinator` and
  the `<repo>-<n>` names.
- `crates/oo-hub/src/http.rs`: cap long-polls per identity and keep a
  small separate pool for connections that haven't authenticated.
- `crates/a2a-broker`: the token check returns the identity and the
  route's tenant must match it; refuse a non-loopback bind; add a Host
  check like the hub's; audit log 0600.

### PR 4: factory and PR flow (S-6, S-7, S-15, S-16 PR link, S-17)

- `crates/linear/src/lib.rs` (`Event::comment`): the question comment is
  a fixed line.
- `crates/harness-app/src/workspace/factory_link.rs` (`GitLink::check`):
  record the worktree's own git config state at launch and refuse job git
  when it appears or changes (details in the local record).
- `workspace/factory_ci.rs`: decide whether the repo has workflows from
  the base ref, not the worktree; hold a run whose branch touches
  `.github/workflows/`. `crates/forge/src/gh.rs` and
  `ui/merge_dialog.rs`/`state/pr_news.rs`: merge with
  `--match-head-commit` set to the head read when the dialog opened;
  mark-ready re-reads the PR head and requires it to equal the green
  commit.
- `ui/pr_news.rs`: `link_opens` before `open_url`.
- `crates/factory/src/store.rs` (`run_problem`, snapshot load) and
  `blueprint.rs`, `workspace/factory.rs`: validate the remaining run-file
  fields named in the local record; size-cap the snapshot read; escape
  model and effort for Codex and limit them to `[A-Za-z0-9._:/@\[\]-]`
  (letters, digits and `. _ : - / [ ] @`, no leading `-`); use the
  hardened gh for mark-ready on unattended runs.

### PR 5: state files and untrusted reads (S-4, S-12, S-14 config writes, S-21)

- `crates/harness-app/src/conductor/activity.rs`,
  `crates/remote/src/transcript.rs`: read regular files only, always
  through a byte cap, without blocking. `crates/status-watch` and the
  alerts code: accept a transcript path only under that agent kind's own
  transcript folders, and ignore status files git tracks.
- `crates/harness-app/src/state_files.rs`, `workspace/construct.rs`:
  `write_private` creates folders 0700; the repair pass covers the state
  folder's own subfolders (not worktrees); failure to secure the root
  shows an error note. Route every file listed under S-12 in the local
  record through `write_private`.
- `crates/agent-runtime/src/codex.rs`, `lib.rs` (`install_shim`): write
  global configs as `factory_trust.rs` does (resolve links, keep mode,
  random temp name); report a malformed value instead of resetting it.
- `crates/remote/src/network.rs`, `api.rs`: skip tunnel interfaces when
  choosing the trusted network; check Origin and content type on pairing;
  strip Unicode format characters from device names.

### PR 6: CI, docs and changelog (S-20, S-23, S-11 per Q3)

- `.github/workflows/*.yml`: pin third-party actions by commit SHA with a
  version comment; add Dependabot for actions; audit the `pi-ext`,
  `script/android-grpc-gen` and `script/windows/fxc-shim` lockfiles; drop
  RUSTSEC-2023-0071 from `crates/harness-app/.cargo/audit.toml`.
- `script/update-homebrew-cask.sh`: verify the DMG's signature and team
  before hashing it.
- `SECURITY.md`: add `crates/oo-hub`, `crates/oo-cli`, `crates/task-env`
  and the Fly scripts to scope; make the state-permission sentence true;
  say that start approval covers the script, not the project code it
  runs; say not to run builds older than v1.7.1 against the same state
  folder (S-23).
- `CHANGELOG.md`: one Unreleased line per user-visible change (D5).
- S-11 as the owner decides (Q3).

## Decisions

- **D1. Fix threshold (assumption).** Fix every high and medium finding,
  and every low finding whose fix is local. That covers all of them
  except S-23 (docs only) and S-11 (Q3). Design-level items stay recorded.
  See Q1.
- **D2. Behaviour changes (assumption).** The changes under Behavior are
  allowed. None removes a feature; each adds a check or narrows something
  the app did on its own. See Q2.
- **D3. Split (assumption).** Six pull requests by area, built in the
  order above: the two high findings first, `SECURITY.md` last. So `next`
  is `plan`. See Q4.
- **D4. Windows (assumption).** Fixes in shared code apply to Windows.
  Windows-only parts get the matching small fix (S-13 file ACL, S-5's
  `oo-session` argv) and are checked in CI only. Nothing Windows-specific
  is redesigned.
- **D5. Disclosure (assumption).** Public text (this spec, PR
  descriptions, commit messages, CHANGELOG) names defect classes and
  fixes only, in user terms ("Hardened …", "Fixed …"). Attack detail stays
  in the local record. The owner may publish advisories after the release.
  See Q5.
- **D6. Launch shell (assumption).** Agents keep launching through the
  user's login shell, which is how rc-file PATHs and aliases resolve, with
  per-shell quoting and env-var passing for unknown shells. The
  alternative, launching through `/bin/sh -c`, would change what agents
  see.
- **D7. Task folder (assumption).** Fix S-2 by moving the app's own files
  out of the coordinator's folder and running approved copies, not by
  moving the coordinator. Agent CLIs resume conversations by working
  folder, and eight call sites use that path; moving it would end every
  existing coordinator's conversation.
- **D8. Fly ignore (assumption).** Always exclude a fixed set on top of
  the project's `.dockerignore`, rather than refusing to deploy without
  one. Secrets belong in `fly secrets`.

## Validation

Outcomes per finding. The exact cases for each test are in the local
record. Each test must fail before its fix.

- [ ] S-1: untrusted text in every launch-line position stays one literal
      argument under sh, bash and zsh (and fish when installed); for an
      unknown shell, no untrusted text appears on the line.
- [ ] S-5: every tmux command that targets a pane uses an exact target; a
      line for a Waiting agent is held, then delivered; nothing is typed
      into a pane whose foreground program isn't the agent.
- [ ] S-2: no app write in a task folder follows a link; setup and
      teardown run the approved bytes; the setup status can't be set from
      the coordinator's folder; an existing coordinator still continues
      its conversation after the change.
- [ ] S-10: the dialog shows script text, and a diff when asking again.
- [ ] S-3: no token appears in any argv the app builds or in tmux session
      environment; `oo` works from a new tab and from a tab started by
      the previous build; the `oo` instructions are still accurate.
- [ ] S-13: the token file holds no usable token; tokens still resolve.
- [ ] S-8: always-allow for one kind doesn't cover another, ends at
      archive, isn't inherited by a new task with the same name, and can
      be revoked; `coordinator` can't be taken by a helper.
- [ ] S-18: one identity can't hold more than its share of hub
      connections; the broker refuses another tenant's route and a
      non-loopback bind.
- [ ] S-4: transcript reads are bounded and return promptly for any file
      type; paths outside the agent's own transcript folders and
      git-tracked status files are ignored.
- [ ] S-6: the question comment carries no agent text.
- [ ] S-7: a change to the worktree's own git config during an
      unattended run stops the next job git.
- [ ] S-15: merge is pinned to the head shown; a run touching
      `.github/workflows/` is held; "has workflows" comes from the base
      ref.
- [ ] S-16: only http and https open from environment and PR-news cards.
- [ ] S-17: run files with invalid remaining fields are refused on load;
      blueprint validation rejects model/effort outside the allowed
      characters.
- [ ] S-9/S-19: `fly_scripts.rs` checks the ignore file, proxy bind and
      git hardening.
- [ ] S-12: after a launch, files the app wrote under the state folder
      (outside worktrees) are 0600 and its folders 0700; failure to
      secure the root shows the error note.
- [ ] S-14: global config writes keep links and file modes; malformed
      values are reported, not reset.
- [ ] S-20: actions are pinned by SHA; CI audits the three extra
      lockfiles; `cargo audit` passes with the shorter ignore list.
- [ ] S-21: a tunnel default route doesn't become the trusted network; a
      pairing request from a foreign origin is refused.
- [ ] S-22: confirmed and fixed, or shown not to apply and closed in the
      local record.
- [ ] `SECURITY.md` scope lists oo-hub, oo-cli, task-env and the Fly
      scripts, and its state-permission sentence is true.
- [ ] Each user-visible commit has a CHANGELOG Unreleased line with no
      attack detail.
- [ ] Workspace crate tests and the harness-app build and tests (run from
      `crates/harness-app`) pass; clippy is clean; Windows CI is green.
- [ ] No public text (spec, plan, PR text, commit message, CHANGELOG)
      contains detail from the local record beyond what this spec says.

## Coverage

Read in depth: `crates/remote`, `web/remote`, `crates/oo-hub`,
`crates/oo-cli`, the oo glue in harness-app, `crates/a2a-broker`, the
task-env gate and runner, the Fly scripts, `hooks.rs`, the factory paths
named above, the launch and tmux code, agent-runtime adapters, CI, release
scripts, packaging and the code that writes state. Skimmed or not read:
`pi-client`, forge's poller and watcher, most of `factory.rs` and workflow
chat, task-env `record.rs`/`state.rs`/`watch.rs`, webview bodies,
Windows-only paths (static only), flyctl and Zed's OAuth crate. Worth a
follow-up: whether repository-committed agent settings apply in
pre-trusted factory worktrees.
