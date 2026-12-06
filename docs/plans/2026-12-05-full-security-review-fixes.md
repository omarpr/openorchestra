# Plan: Full security review, December 2026: fixes

Spec: [docs/specs/full-security-review-fixes.md](../specs/full-security-review-fixes.md).

Eleven pull requests, in build order. Each one builds only on the ones
before it and leaves the app building, tested and working on its own. The
cut follows the spec's six areas, with the larger ones split (see below).

## Changes from the spec's six PRs

The spec (D3) groups the fixes into six PRs by area. Three of those hold
two or more unrelated mechanisms, each with its own tests, which is more
than a reviewer can check in one sitting. This plan splits them and keeps
the spec's order otherwise:

- **Spec PR 1** becomes item 1 (launch-line quoting, S-1, S-14 quoting,
  S-22) and item 4 (typed input, S-5). Both touch `tmux.rs`, but quoting
  and held delivery share no code.
- **Spec PR 2** becomes item 2 (task files, S-2), item 5 (approval dialog,
  S-10) and item 6 (Fly and the environment link, S-9, S-19, S-16).
- **Spec PR 3** becomes item 7 (token transport and storage, S-3, S-13)
  and item 8 (always-allow and connection limits, S-8, S-18).
- **Spec PR 5** is split: its state-file part (S-12, S-14 config writes)
  moves up to item 3, right after the two high findings, so that every
  later item writes new files through a `write_private` that already makes
  private folders. Its read part (S-4, S-21) is item 10.
- **Spec PR 4** stays whole as item 9: its five fixes are each small.
- **Spec PR 6** is item 11, without the CHANGELOG work: by house rule each
  item adds its own CHANGELOG line (see the notes).

The two high findings still ship first (items 1 and 2) and `SECURITY.md`
last.

**S-11 is not in this plan.** The spec leaves it to the owner's answer to
Q3 (D1), and its Validation section has no S-11 entry. If the owner
answers Q3 with a change, it becomes a twelfth item after item 11.

## Notes for the implementer

- **The local record.** Exact test cases, preconditions and code locations
  for each finding are in the local, gitignored record
  `SECURITY-REVIEW-2026-12-05.md` at the root of this run's factory
  worktree (`sec-review-5-dec`, under `~/.openorchestra/worktrees/`).
  An item's branch may not have it; read it from there. If it is missing,
  ask the owner. Do not guess.
- **Disclosure (D5).** Never copy detail from the local record into code
  comments, test names, commit messages, PR text or the CHANGELOG. Public
  text names the defect class and the fix, in user terms ("Hardened …",
  "Fixed …"), as the spec does. Test names describe the property
  ("quoted_text_stays_one_argument_under_fish"), not an attack.
- **Line numbers.** The record's line numbers are from f154111 and will
  drift as items land. Go by function names.
- **Two `write_private`s.** `crates/harness-app/src/state_files.rs` has
  the app's own `write_private` and `secure_dir`; `crates/oo-hub` has a
  crate-private one in `tokens.rs`. Crates below harness-app (worktrees,
  task-env, factory, a2a-broker) can't call the app's helper. Item 3
  decides where a shared one lives (`os-compat` already has
  `restrict_to_user`).
- **Upgrades.** Dev and release builds share `~/.openorchestra` and one
  tmux server. Every item that changes a file's place or format says what
  an existing task, tab or older build sees.
- **House rules.** Follow `CLAUDE.md` and the project memory:
  - build and test `harness-app` from `crates/harness-app` (the root
    workspace skips it);
  - no `cargo fmt` on `harness-app`;
  - add one CHANGELOG Unreleased line per item, under **Security** (or
    **Changed** for a visible behaviour change), in user terms;
  - app text has no em-dashes and no Oxford commas; list dialogs say
    Close;
  - Windows-only parts (D4) are checked by Windows CI only.
- **Regression tests.** Each fix gets a test that fails before it.

## Items

### 1. Quote agent launch lines for the user's login shell

**Goal.** Untrusted text on an agent's launch line stays one literal
argument under every login shell the app supports (S-1, high). Also fixes
the two quoting slips in agent config hooks (S-14, quoting part) and
settles S-22.

**Changes**

- `crates/worktrees/src/login_shell.rs`: name the shell family that will
  parse the line (sh-family, fish, unknown).
- `crates/harness-app/src/tmux.rs` (`shell_quote`, `agent_command_line`,
  `agent_script`) and `terminal_pane.rs` (the no-tmux path): quote for that
  family. POSIX quoting for sh, bash and zsh; fish's own rules for fish.
  For an unknown shell, no untrusted text (brief, helper prompt, task
  context, env values) goes on the line: each is passed in a
  `HARNESS_ARG_<n>` variable and referenced as `"$HARNESS_ARG_<n>"`.
  Agents keep launching through the login shell (D6).
- `crates/agent-runtime/src/configurable.rs`, `codex.rs`: single-quote
  the slug and shim path with the helper `node_command` uses; validate
  slugs when prefs load, not only in the UI.
- `crates/harness-app/src/login_env.rs` (S-22): first a test showing
  whether a relative PATH entry is searched from a child's working
  folder. If it is, drop relative entries when merging PATH. If not, add
  a one-line test comment saying so and close S-22 in the local record.
- `.github/workflows/ci.yml`: install fish on the Linux test job so the
  fish round-trip test runs there.

**Done when**

- Round-trip tests show untrusted text in every launch-line position
  (brief, helper prompt, task context, env value) comes back as one
  literal argument under sh, bash and zsh, and under fish where fish is
  installed. CI's Linux job runs the fish case, not skips it.
- A pure unit test pins the fish quoting rules, so the fish case is
  tested on every machine.
- For an unknown shell, a test shows no untrusted text on the line and
  the values arrive through `HARNESS_ARG_<n>`.
- Codex and configurable hook commands quote slug and shim path; an
  invalid slug in prefs is refused on load.
- S-22 is either fixed with a test, or shown not to apply by a test and
  closed in the local record.
- Existing launches (Claude Code, Codex, pi, helpers, factory stages)
  still start and resume as before.

**Files:** `crates/worktrees/src/login_shell.rs`,
`crates/harness-app/src/tmux.rs`, `crates/harness-app/src/terminal_pane.rs`,
`crates/agent-runtime/src/configurable.rs`,
`crates/agent-runtime/src/codex.rs`, `crates/agent-runtime/src/lib.rs`,
`crates/harness-app/src/login_env.rs`, `.github/workflows/ci.yml`,
`CHANGELOG.md`.

### 2. Keep the app's task files out of the coordinator's folder

**Goal.** No file the app writes or runs for a task sits where the
coordinator agent works, and setup and teardown run the exact bytes the
owner approved (S-2, high). The coordinator keeps its working folder
`tasks/<slug>/` and its conversations (D7).

**Changes**

- `crates/worktrees/src/tasks.rs`: move `agent-context.md`, the setup
  runner and the setup exit status to a new app-only folder per task
  that no agent starts in, created 0700. Write the brief and the
  ticket/issue refs to a temp file and rename it over the target, so a
  link there is replaced, not followed.
- Update every reader of the moved files: `HARNESS_TASK_CONTEXT`, the
  agent-context path passed to agents (`crates/agent-runtime/src/lib.rs`,
  `task_context.rs`), `workspace/state.rs`, the environments autostart
  watch in `workspace/environments.rs`.
- `crates/worktrees/src/hooks.rs`, `workspace/actions/tasks.rs`,
  `workspace/lifecycle.rs`: setup and teardown run from an app-only copy
  of the approved bytes, as start and stop already do. The runner is
  created new (never reused) with mode 0700.

**Upgrade.** An existing task's old-path files are no longer read, and
the new build removes them when it next writes the task's context. An
old exit-status file is never trusted. A coordinator already running
keeps its folder and continues its conversation; its
`HARNESS_TASK_CONTEXT` points at the new file from its next launch.

**Done when**

- Tests show no app write in a task folder follows a link there.
- A test shows setup and teardown run the approved bytes even when the
  file changes between the check and the run; a changed file asks again
  next time.
- A test shows the setup status can't be set from the coordinator's
  folder.
- A test or manual check shows an existing coordinator still continues
  its conversation after the change.
- The new folder is 0700 and its files 0600 (the runner 0700).

**Files:** `crates/worktrees/src/tasks.rs`, `crates/worktrees/src/hooks.rs`,
`crates/harness-app/src/workspace/actions/tasks.rs`,
`crates/harness-app/src/workspace/lifecycle.rs`,
`crates/harness-app/src/workspace/environments.rs`,
`crates/harness-app/src/workspace/state.rs`,
`crates/agent-runtime/src/lib.rs`, `crates/agent-runtime/src/task_context.rs`,
`crates/harness-app/src/tmux.rs`, `CHANGELOG.md`.

### 3. Private state files and safe agent config writes

**Goal.** Everything the app writes under the state folder (outside
worktrees) is private, and failing to secure the folder is shown, not
only logged (S-12). Writes to global Codex and Cursor config keep links,
modes and the user's own hooks (S-14, config-write part).

**Changes**

- `crates/harness-app/src/state_files.rs`: `write_private` creates
  missing folders 0700; the repair pass covers the state folder's own
  subfolders (not worktrees). Give the crates below harness-app a shared
  private-write helper (see the notes).
- `crates/harness-app/src/workspace/construct.rs`: failure to secure the
  root shows an error note and the app continues.
- Route every file listed under S-12 in the local record through the
  private write, except the brief, refs and context, which item 2 already
  covers. This includes the A2A broker's and oo-hub's audit logs.
- `crates/agent-runtime/src/codex.rs`, `lib.rs` (`install_shim`): write
  global configs as `workspace/factory_trust.rs` does (resolve links,
  keep mode, random temp name). A malformed value is reported, not reset.

**Upgrade.** The repair pass tightens existing files and folders at the
next launch.

**Done when**

- A test shows that after a launch, files the app wrote under the state
  folder (outside worktrees) are 0600 and its folders 0700.
- A test shows failure to secure the root raises the error note.
- Tests show global config writes keep a linked file linked and keep its
  mode, and a malformed hooks value is reported and left as it was.

**Files:** `crates/harness-app/src/state_files.rs`,
`crates/harness-app/src/workspace/construct.rs`, `crates/os-compat/src/lib.rs`,
`crates/agent-runtime/src/codex.rs`, `crates/agent-runtime/src/lib.rs`,
`crates/a2a-broker/src/audit.rs`, `crates/oo-hub/src/lib.rs`,
`crates/task-env/src/lib.rs`, `crates/task-env/src/files.rs`,
`crates/factory/src/store.rs`, `crates/harness-app/src/workspace/oo_hub.rs`,
`crates/harness-app/src/workspace/state/pr_news.rs`,
`crates/harness-app/src/workspace/state/review.rs`,
`crates/harness-app/src/diff_review.rs`, `CHANGELOG.md`.

### 4. Typed messages wait for a safe moment and hit the exact pane

**Goal.** Text the app types into an agent's pane is held while the agent
shows a permission prompt, is never typed into a shell, and always
reaches the pane it was meant for (S-5).

**Changes**

- `crates/harness-app/src/tmux.rs` (`send_keys`, `send_key`,
  `pane_in_mode`, `cancel_copy_mode`): every pane command uses
  `exact_target(name)` plus `:`. `cancel_copy_mode` is built as argv,
  including in `crates/oo-session`'s Windows CLI.
- `crates/harness-app/src/workspace/oo_hub.rs` (`tmux_typer`,
  `deliver_to`, the helper-prompt thread), `crates/oo-hub/src/lib.rs`:
  hold delivery while the target is Waiting and retry on tick. Right
  before typing, re-check that the agent (not a shell) is the pane's
  foreground program. Do not add a prefix character to typed lines
  (agent CLIs give some leading characters a meaning, such as Claude
  Code's `#`).
- A helper whose CLI has exited doesn't get its first prompt; the request
  shows "The helper exited before it got the request."

**Done when**

- A test shows every tmux command that targets a pane uses an exact
  target.
- A test shows a line for a Waiting agent is held, then delivered once
  the prompt is answered.
- A test shows nothing is typed into a pane whose foreground program
  isn't the agent, and the helper request shows the exited message.

**Files:** `crates/harness-app/src/tmux.rs`,
`crates/harness-app/src/workspace/oo_hub.rs`, `crates/oo-hub/src/lib.rs`,
`crates/oo-session/src/win/cli.rs`, `CHANGELOG.md`.

### 5. The script approval dialog shows the script

**Goal.** The approval dialog shows each script's full text, and a diff
when it asks again (S-10).

**Changes**

- `crates/worktrees/src/hooks.rs`: keep approved bytes privately next to
  their hash, with a size cap.
- `crates/harness-app/src/workspace/ui/dialogs.rs`: each script's full
  text in a scrollable monospace view. When it asks again because a
  script changed, a line diff against the last approved bytes. A script
  the dialog can't show (too large, not text) says so and is not
  approved by default.

**Upgrade.** Approvals made before this item have a hash but no stored
bytes. Re-approval for those shows the full text with a note that the
earlier version wasn't kept, instead of a diff.

**Done when**

- Tests show the dialog's model holds each script's text, a diff on
  re-approval and the "can't show" state for an oversized or binary
  script, which is unchecked by default.
- Stored approved bytes are 0600 and capped.
- Manual check in a scratch build: the dialog renders text and a diff.

**Files:** `crates/worktrees/src/hooks.rs`,
`crates/harness-app/src/workspace/ui/dialogs.rs`, `CHANGELOG.md`.

### 6. Fly deploys leave out local secrets; environment links are checked

**Goal.** The ready-made Fly start script never uploads local secret
files, and its staleness loop runs git hardened (S-9, S-19). Environment
cards open only http and https links (S-16, environment part).

**Changes**

- `crates/worktrees/ready-scripts/fly/start.sh`: generate an ignore file
  outside the worktree (the project's `.dockerignore` plus `.env*`,
  `.harness/`, `.git`, `*.pem` and `*.key`) and always pass
  `--ignorefile` (D8). Bind `fly proxy` to 127.0.0.1 explicitly. Harden
  the staleness loop's git as the app's own read-only git calls are. The
  "no .dockerignore" note says those files are left out.
- `crates/task-env/src/report.rs`,
  `crates/harness-app/src/workspace/environments.rs`: only http and https
  for the Open link; others show as plain text.

**Upgrade.** The ready-made script is the project's own copy, so this
reaches new scripts written from Ready-made. Existing copies change only
when the owner rewrites them (and approves the new text).

**Done when**

- `crates/worktrees/tests/fly_scripts.rs` checks the ignore file (with
  and without a project `.dockerignore`), the proxy bind and the git
  hardening.
- A test shows a non-web environment link doesn't open.

**Files:** `crates/worktrees/ready-scripts/fly/start.sh`,
`crates/worktrees/tests/fly_scripts.rs`, `crates/task-env/src/report.rs`,
`crates/harness-app/src/workspace/environments.rs`, `CHANGELOG.md`.

### 7. oo tokens stay out of process arguments and are stored hashed

**Goal.** Agents' `oo` tokens appear in no process's arguments and no
tmux session environment (S-3), and the hub's token file holds no usable
token (S-13).

**Changes**

- `crates/harness-app/src/tmux.rs`, `workspace/oo_hub.rs`,
  `terminal_pane.rs`: write each agent's token to a private per-tab file
  (0600, in a 0700 folder) and have the launch line set
  `HARNESS_OO_TOKEN` from it, quoted per item 1, so agents and the `oo`
  instructions see no change. If a shell can't do that, add
  `HARNESS_OO_TOKEN_FILE`, teach `crates/oo-cli` to read it and update
  the text that checks for the token (`crates/harness-app/src/oo_skill.rs`
  and the task context text in `crates/worktrees/src/tasks.rs`).
- `crates/oo-hub/src/tokens.rs`: store a SHA-256 of each token and
  compare in constant time; per-process temp name; restrict the file to
  the user on Windows, as `crates/remote/src/store.rs` does.

**Upgrade.** A token file in the old format is hashed on load, so tabs
started by the previous build keep working. An older build reading the
new file finds no token and its `oo` calls fail closed; they work again
once that build's tabs are relaunched by it.

**Done when**

- A test shows no token in any argv the app builds or in the tmux
  session environment.
- A test shows the token file holds hashes only and tokens still
  resolve, including from an old-format file.
- `oo` works from a new tab and from a tab started by the previous build
  (manual check in a scratch build); the `oo` instructions are still
  accurate.

**Files:** `crates/harness-app/src/tmux.rs`,
`crates/harness-app/src/workspace/oo_hub.rs`,
`crates/harness-app/src/terminal_pane.rs`, `crates/oo-hub/src/tokens.rs`,
`crates/oo-cli/src/lib.rs`, `crates/harness-app/src/oo_skill.rs`,
`crates/worktrees/src/tasks.rs`, `CHANGELOG.md`.

### 8. Narrower always-allow, and hub and broker limits

**Goal.** "Always allow" covers one task and one agent kind, can be
revoked and ends with the task (S-8). One caller can't hold the hub's
connections, and the A2A broker checks the tenant against the token
(S-18).

**Changes**

- `crates/oo-hub/src/policy.rs`, `lib.rs`: key always-allow by task
  identity (id plus creation stamp) and agent kind. Reserve `coordinator`
  and the `<repo>-<n>` names.
- The spawn card (`crates/harness-app/src/workspace/ui/spawn_card.rs`)
  shows the helper's name and kind. A task with an always-allow has
  "Stop always allowing" in its row menu. Archiving clears it.
- `crates/oo-hub/src/http.rs`: cap long-polls per identity and keep a
  small separate pool for connections that haven't authenticated.
- `crates/a2a-broker`: the token check returns the identity and the
  route's tenant must match it; refuse a non-loopback bind; add a Host
  check like the hub's.

**Upgrade.** Always-allows saved under the old key are dropped on load:
the next spawn in that task asks again.

**Done when**

- Tests show always-allow for one kind doesn't cover another, ends at
  archive, isn't inherited by a new task with the same name and can be
  revoked; `coordinator` can't be taken by a helper.
- Tests show one identity can't hold more than its share of hub
  connections, and the broker refuses another tenant's route and a
  non-loopback bind.

**Files:** `crates/oo-hub/src/policy.rs`, `crates/oo-hub/src/lib.rs`,
`crates/oo-hub/src/http.rs`, `crates/harness-app/src/workspace/ui/spawn_card.rs`,
`crates/harness-app/src/workspace/oo_hub.rs`, `crates/harness-app/src/workspace/a2a.rs`,
`crates/a2a-broker/src/credentials.rs`,
`crates/a2a-broker/src/http.rs`, `CHANGELOG.md`.

### 9. Factory and PR flow hardening

**Goal.** Issue and ticket comments carry no agent text (S-6); an
unattended run stops if the worktree's own git config changes (S-7); the
CI gate and merge rely on state the agent's branch can't control (S-15);
PR-news links are checked (S-16, PR part); the remaining run-file and
blueprint fields are validated (S-17).

**Changes**

- `crates/linear/src/lib.rs` (`Event::comment`): the question comment is
  the fixed line "openOrchestra is waiting on a question."
- `crates/harness-app/src/workspace/factory_link.rs` (`GitLink::check`):
  record the worktree's own git config state at launch and refuse job git
  when it appears or changes, with "The worktree's git config changed.
  Check it, then Retry." (details in the local record).
- `workspace/factory_ci.rs`: decide whether the repo has workflows from
  the base ref, not the worktree; hold as a draft, with that reason, a
  run whose branch changes `.github/workflows/`.
- `crates/forge/src/gh.rs`, `workspace/ui/merge_dialog.rs`,
  `workspace/state/pr_news.rs`: merge with `--match-head-commit` set to
  the head read when the dialog opened; refuse with "This PR changed
  since you opened this. Reopen it to check again." Mark-ready re-reads
  the PR head and requires it to equal the green commit.
- `workspace/ui/pr_news.rs`: `link_opens` before `open_url`.
- `crates/factory/src/store.rs` (`run_problem`, snapshot load),
  `blueprint.rs`, `workspace/factory.rs`: validate the remaining run-file
  fields named in the local record; size-cap the snapshot read; escape
  model and effort for Codex and limit them to `[A-Za-z0-9._:/@\[\]-]`
  (letters, digits and `. _ : - / [ ] @`, no leading `-`); use
  the hardened gh for mark-ready on unattended runs.

**Done when**

- A test shows the question comment carries no agent text.
- A test shows a change to the worktree's own git config during an
  unattended run stops the next job git.
- Tests show merge is pinned to the head shown, a run touching
  `.github/workflows/` is held and "has workflows" comes from the base
  ref.
- A test shows only http and https open from PR-news cards.
- Tests show run files with invalid remaining fields are refused on load
  and blueprint validation rejects model or effort outside the allowed
  characters.

**Files:** `crates/linear/src/lib.rs`,
`crates/harness-app/src/workspace/factory_link.rs`,
`crates/harness-app/src/workspace/factory_ci.rs`, `crates/forge/src/gh.rs`,
`crates/harness-app/src/workspace/ui/merge_dialog.rs`,
`crates/harness-app/src/workspace/state/pr_news.rs`,
`crates/harness-app/src/workspace/ui/pr_news.rs`,
`crates/factory/src/store.rs`, `crates/factory/src/blueprint.rs`,
`crates/harness-app/src/workspace/factory.rs`, `CHANGELOG.md`.

### 10. Bounded transcript reads and remote pairing checks

**Goal.** A transcript path from a worktree status file is read only
when it is the agent's own, always through a cap and without blocking
(S-4). The trusted network, pairing requests and device names are
checked (S-21).

**Changes**

- `crates/harness-app/src/conductor/activity.rs`,
  `crates/remote/src/transcript.rs`: read regular files only, always
  through a byte cap, without blocking.
- `crates/status-watch` and the alerts code (`workspace/state/alerts.rs`): accept a transcript path
  only under that agent kind's own transcript folders, and ignore status
  files git tracks.
- `crates/remote/src/network.rs`: skip tunnel interfaces when choosing
  the trusted network, so "Add a device" on a full-tunnel VPN trusts the
  Wi-Fi or Ethernet network.
- `crates/remote/src/api.rs`: check Origin and content type on pairing;
  strip Unicode format characters from device names.

**Done when**

- Tests show transcript reads are bounded and return promptly for any
  file type, and paths outside the agent's own transcript folders or
  from git-tracked status files are ignored.
- Tests show a tunnel default route doesn't become the trusted network
  and a pairing request from a foreign origin is refused.

**Files:** `crates/harness-app/src/conductor/activity.rs`,
`crates/remote/src/transcript.rs`, `crates/status-watch/src/lib.rs`,
`crates/harness-app/src/workspace/state/alerts.rs`, `crates/remote/src/network.rs`,
`crates/remote/src/api.rs`, `CHANGELOG.md`.

### 11. CI pinning, dependency audits and SECURITY.md

**Goal.** CI's third-party actions are pinned and every lockfile is
audited (S-20), the cask update checks the DMG's signature, and
`SECURITY.md` matches the app (S-23 and the scope list).

**Changes**

- `.github/workflows/*.yml`: pin third-party actions by commit SHA with
  a version comment; add Dependabot for actions; audit the `pi-ext`,
  `script/android-grpc-gen` and `script/windows/fxc-shim` lockfiles.
- `crates/harness-app/.cargo/audit.toml`: drop RUSTSEC-2023-0071.
- `script/update-homebrew-cask.sh`: verify the DMG's signature and team
  before hashing it.
- `SECURITY.md`: add `crates/oo-hub`, `crates/oo-cli`, `crates/task-env`
  and the Fly scripts to scope; make the state-permission sentence true
  (item 3 made it so); say start approval covers the script, not the
  project code it runs; say not to run builds older than v1.7.1 against
  the same state folder (S-23).
- Check that every earlier item added its CHANGELOG line and that no
  public text carries record-only detail.

**Done when**

- Actions are pinned by SHA; CI audits the three extra lockfiles;
  `cargo audit` passes with the shorter ignore list.
- The cask script refuses a DMG whose signature or team doesn't match.
- `SECURITY.md` scope lists oo-hub, oo-cli, task-env and the Fly
  scripts, and its state-permission sentence is true.

**Files:** `.github/workflows/ci.yml`, `.github/workflows/pages.yml`,
`.github/workflows/security-audit.yml`, `.github/dependabot.yml` (new),
`crates/harness-app/.cargo/audit.toml`, `script/update-homebrew-cask.sh`,
`SECURITY.md`, `CHANGELOG.md`.

## Coverage

Every Behavior, Decision and Validation entry of the spec, and the items
that deliver it.

| Requirement | Items |
|---|---|
| Behavior: script approval dialog shows text and a diff (S-10) | 5 |
| Behavior: task files; coordinator keeps its folder, new context path, setup/teardown run approved text (S-2) | 2 |
| Behavior: typed messages wait out a prompt; exited helper message (S-5) | 4 |
| Behavior: always allow per task and kind, card shows name and kind, revoke, cleared at archive (S-8) | 8 |
| Behavior: issue and ticket comments without question text (S-6) | 9 |
| Behavior: Fly always leaves out secret files; note updated (S-9, S-19) | 6 |
| Behavior: merge refused when the PR head moved; workflow-changing runs held (S-15) | 9 |
| Behavior: unattended run stops when worktree git config changes (S-7) | 9 |
| Behavior: only http and https links open from environment and PR-news cards (S-16) | 6, 9 |
| Behavior: VPN doesn't become the trusted network (S-21) | 10 |
| Behavior: startup error note when the state folder can't be made private (S-12) | 3 |
| Behavior: no visible change for S-1, S-3, S-4, S-13, S-14, S-17, S-18, S-20, S-22 | 1, 3, 7, 8, 9, 10, 11 |
| Behavior: app text follows the house style | 2, 3, 4, 5, 6, 8, 9, 10 |
| D1: fix every high and medium and every local low (S-23 docs only; S-11 waits on Q3) | 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 |
| D2: the Behavior changes are allowed | 2, 3, 4, 5, 6, 8, 9, 10 |
| D3: split by area, highs first, SECURITY.md last | 1, 2, 11 |
| D4: Windows gets shared fixes plus the small Windows-only ones (S-13 ACL, S-5 argv) | 4, 7 |
| D5: public text names defect classes and fixes only | 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 |
| D6: agents keep launching through the login shell with per-shell quoting | 1 |
| D7: S-2 fixed by moving the app's files, not the coordinator | 2 |
| D8: Fly always excludes a fixed set on top of `.dockerignore` | 6 |
| S-11: release builds and signing (waits on Q3; the spec leaves it out until the owner decides) | (none) |
| Validation S-1: launch-line text stays literal under sh, bash, zsh, fish; unknown shell gets none | 1 |
| Validation S-5: exact targets; Waiting agent held then delivered; nothing typed into a non-agent pane | 4 |
| Validation S-2: no task-folder write follows a link; approved bytes run; setup status not settable; coordinator continues | 2 |
| Validation S-10: dialog shows text and a diff | 5 |
| Validation S-3: no token in argv or tmux env; `oo` works from new and old tabs; instructions accurate | 7 |
| Validation S-13: token file holds no usable token; tokens resolve | 7 |
| Validation S-8: per-kind, ends at archive, not inherited, revocable; `coordinator` reserved | 8 |
| Validation S-18: per-identity connection share; broker refuses other tenant and non-loopback bind | 8 |
| Validation S-4: bounded, prompt reads; foreign paths and tracked status files ignored | 10 |
| Validation S-6: question comment carries no agent text | 9 |
| Validation S-7: worktree git config change stops the next job git | 9 |
| Validation S-15: merge pinned; workflow-touching run held; "has workflows" from base ref | 9 |
| Validation S-16: only http and https open from environment and PR-news cards | 6, 9 |
| Validation S-17: invalid run-file fields refused; model/effort charset enforced | 9 |
| Validation S-9/S-19: `fly_scripts.rs` checks ignore file, proxy bind and git hardening | 6 |
| Validation S-12: state files 0600 and folders 0700 after launch; error note on failure | 3 |
| Validation S-14: config writes keep links and modes; malformed values reported | 1, 3 |
| Validation S-20: actions pinned; three extra lockfiles audited; `cargo audit` passes | 11 |
| Validation S-21: tunnel route not trusted; foreign-origin pairing refused | 10 |
| Validation S-22: fixed, or shown not to apply and closed | 1 |
| Validation: `SECURITY.md` scope and state-permission sentence | 11 |
| Validation: a CHANGELOG Unreleased line per user-visible commit, no attack detail | 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 |
| Validation: workspace and harness-app builds and tests pass, clippy clean, Windows CI green | 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 |
| Validation: no public text carries detail beyond the spec | 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 |
