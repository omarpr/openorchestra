# Changelog

Notable changes to openOrchestra, newest first. Versions follow
[semver](https://semver.org): patch for fixes, minor for features, major for a
change older builds can't follow.

**How this file is kept:** every commit that changes what users get adds a line
under **Unreleased**, in the group it belongs to (Added, Changed, Fixed,
Security). `make release` turns Unreleased into the new version's section and
puts it at the top of the GitHub release notes. It refuses to release while
Unreleased is empty.

## Unreleased

## 1.13.4 - 2027-01-01

### Changed

- The app's and the phone client's other libraries are updated to newer compatible releases.

### Fixed

- On Windows, an agent status file that is part of the checkout is no longer read for a moment when it's replaced at the same time. The app ignores those files, but could briefly show the old status.

### Security

- The phone client's test tools (jsdom) are updated from 26.1.0 to 31.3.0, which moves their HTML parser (parse5) from 7.3.0 to 8.1.1 for GHSA-wp8c-jm64-5g84. The affected parser only ran in tests and was never part of the app or the phone client.
- The local web server library inside the Zed editor code (tiny_http) is updated from 0.12.0 to 0.12.2 for RUSTSEC-2026-0729 and RUSTSEC-2026-0730.
- On Linux builds, the libraries that talk to the desktop over D-Bus (zbus and zvariant) are updated for RUSTSEC-2026-0724, RUSTSEC-2026-0740, RUSTSEC-2026-0741 and RUSTSEC-2026-0752. The macOS and Windows apps don't include them.
- The tool that lists the phone client's offline files (glob, with minimatch) is updated from 14.0.6 to 15.0.20 for seven advisories. It only ran while building and was never part of the phone client.

## 1.13.3 - 2026-12-23

### Fixed

- Linear works again. Linear replaced the tools of its MCP server, so the ticket picker, picking a ticket and the factory's comments all failed. The app now uses the new tools. The factory label must match Linear's name for it exactly, upper and lower case included.

## 1.13.2 - 2026-12-21

### Security

- The app's WebAssembly runtime (wasmtime, which runs editor language grammars) is updated from 48.0.11 to 48.0.12 for RUSTSEC-2026-0691, -0692 and -0693, where a grammar could crash the app or corrupt its memory.

## 1.13.1 - 2026-12-15

### Changed

- The editor and terminal are built on Zed v1.32.0 (from v1.31.0), and the other dependencies of the app and the phone client are updated to their latest compatible releases. The updates retire two quick-xml security exceptions, since the affected copies are gone.

### Fixed

- The app now tells you when it finds your Linear sign-in gone without you signing out, whatever removed it. A toast says so once, with the reason; signing out yourself shows no warning. New Task shows a warning with a **Sign in with Linear** button, even when gh isn't set up. Settings → Factory names the reason and when it happened. It also stops dropping your sign-in when Linear can't be reached or a renewal fails for a passing reason. Only Linear ending the sign-in signs you out, and a newer sign-in saved by another openOrchestra instance is kept. Signing out in one instance also stops the other from using the sign-in, and a factory comment Linear refused during a renewal elsewhere is sent again. Two instances no longer renew the sign-in at the same time and sign each other out. A factory comment Linear may already have taken is never sent twice: you're told it may not have been posted. The warning stays while the Keychain keeps a sign-in Linear refused, and one ending is announced once. A sign-in Linear ends while a call is timing out is still announced, nothing more is sent to Linear once you sign out, and a refused sign-in the Keychain kept is never used again. When a renewal couldn't be saved and Linear then refuses it, the older saved sign-in is removed, not taken for a newer one. A factory comment waiting behind another request is not sent once another instance signs out, a refused sign-in is never used while its removal waits for the other instance, and a sign-in that can't be renewed is kept until Linear refuses it. A Keychain that can't be read for a moment no longer drops a renewal Linear already made, and Settings and New Task say the read failed. A sign-in found gone as a request leaves is announced even after the call timed out, and a sign-out in another instance clears an old warning here. A ticket picked before the sign-in ended stays in New Task with its ✕. While the Keychain can't be read, nothing is sent to Linear and nothing is renewed, since another instance may have signed out or renewed meanwhile. A renewal that couldn't be saved is saved once the Keychain takes writes again. Signing out records that you did before the Keychain entry goes, so it's never taken for a lost sign-in, and a sign-in whose record couldn't be saved says so. A 401 to a token Linear just issued signs you out even when the retry can't reach Linear.

## 1.13.0 - 2026-12-11

### Added

- New Task's factory step has an **Agent** dropdown next to **Review agent**: pick which agent does the work for this run. It starts on your default agent. A workflow whose stages all name their agent shows that agent, fixed. Both agent lists show every agent turned on in Settings, custom ones too. One the Factory can't run (a custom agent, one not installed or one with a custom launch command) is greyed out with the reason, so it can't be picked and then refused at Create.

### Changed

- Factory questions are easier to answer. A stage's open questions get their own card at the top of its record: each is numbered, in larger text, with its options as full-width choices that wrap, the recommended one tagged and why it is recommended. An agent's question in the footer has a header with Expand and Copy, grows up to a fifth of the window before it scrolls, and its answer box starts at three lines.

## 1.12.3 - 2026-12-10

### Changed

- The architecture notes now match how pi is launched and how each agent's status is reported. Pi's extensions are passed with `pi -e` from the app's state directory.

### Security

- The phone remote's TLS library is updated from rustls 0.23.46 to 0.23.48 (GHSA-2mjx-qc3c-rqvc: a TLS 1.3 server could accept the next handshake message inside an early-data record). The remote leaves early data off and still uses the ring provider. Classical key exchange now prefers P-384. serde 1.0.229, withdrawn from crates.io, is replaced by 1.0.230.
- A hook-approval test that fails no longer prints the unapproved scripts, their review, or a script's error output.

## 1.12.2 - 2026-12-09

### Fixed

- Built-in editor language servers (TypeScript/JavaScript via `vtsls`, ESLint, Rust, Python, Go, C/C++) now start and resolve go-to-definition (⌘-click) out of the box without manual setup: openOrchestra allows HTTPS downloads from official Node.js and GitHub release hosts (keeping Zed telemetry and collab blocked), falls back to Zed's managed Node.js runtime when system Node is missing or older than Node 22, preserves native language manifests (`Cargo.toml`, `pyproject.toml`) and context/toolchain providers instead of shadowing them, and includes `rust-analyzer` in the app's pinned Rust toolchain.

## 1.12.1 - 2026-12-09

### Added

- A **Write report** stage (`does: write_report`) for Factory workflows and a built-in **Report** workflow: an agent researches a task and writes a Markdown (`.md`) or plain-text (`.txt`) report directly to `~/.openorchestra/reports/<repo>/` without pushing a branch or opening a pull request. The Factory Runs list shows `report saved · <file>` and the run header offers **Read report** to open the saved file.

### Changed

- Polished the Factory Schedules editor and detail view: long text stays inside its bounds without overflowing, the task brief can toggle between Markdown and Plain text (with Write and Preview views) and collapse to a single-line preview, and scheduled run names and times use 12-hour AM/PM format.

### Fixed

- Workflow chat with Claude Code now discovers models and reports errors reliably across machines: it forwards your login-shell environment, falls back to `--safe-mode` when `--permission-mode` isn't supported, shows an inline error and retries when model discovery fails, and surfaces Claude CLI error output instead of failing silently.

## 1.12.0 - 2026-12-08

### Added

- A built-in **Autonomous Request to PR** workflow: Claude Code runs triage, spec, plan, implement and verify with no approval stops, and Codex answers the questions a stage asks so that stage carries on with the answer. Code changes come back as a draft PR. Both agent CLIs need to be installed and signed in.
- Factories > Schedules runs a workflow daily, on weekdays or weekly at a time you pick, each run in a fresh task and worktree. Run now tries a schedule and History opens its runs. Schedules use the computer's local time and fire while an openOrchestra window is open and the computer is awake; missed times and times when the previous run is still active are skipped.

### Fixed

- A held run on an archived task can be dismissed: its row and record offer **Dismiss**, which clears the hold without touching git or the PR. Before, it stayed held with no action.
- A held or retried item of an idea that finished building is still loaded after a restart, so Mark ready, Dismiss and Retry work on it and a retried item carries on.

## 1.11.1 - 2026-12-07

### Added

- The Factory view's pipeline has a List view: the `Graph | List` switch beside PIPELINE shows the stages as a list on the left with the stage record beside it, so the record gets more room. Click a stage to open it, double-click for its terminal and use ↑/↓ to move between stages. The choice is kept for every run and across restarts; a pane too narrow for the list shows the graph.
- The Projects icon on the left rail shows how many agents in your projects' main checkouts and plain worktrees need you (amber) or else are working. A collapsed project in the Projects panel shows the same count beside its name. Task worktrees count under Tasks only.
- The Factories icon on the left rail shows how many runs are working when none need you, in the accent color, as Tasks does.
- Start scripts can report `disconnected=1` when they lose their connection to the backend: the environment shows Disconnected in amber, without its link, until they report `disconnected=0`. The Environment rail tooltip counts disconnected environments.
- Run a task's environment on your own machine with no scripts: add it in Settings > Environments (SSH host, user, port, key file and folder; Test connection checks ssh, rsync and Docker Compose 2.24.4 or later there), and a project with a compose file gets a Start button that sends the worktree there over SSH after you confirm. Every Start asks first. The stack runs under the environment's name with no port open on the machine's network, its link is tunnelled to localhost, your edits keep being sent and a lost connection shows Disconnected until the machine answers again. Stop removes the stack, its volumes and the copy.
- A shared Grok tab on your phone or tablet shows its conversation, like Claude Code and Codex: your messages, Grok's thinking and replies, each tool it runs (tap one for the command and its output) and a notice when a request fails, such as when the usage balance runs out. Two Grok tabs in one worktree each show their own. It fills in after Grok's first reply in a folder Grok trusts; until then the Terminal works as before.

### Changed

- The phone and tablet remote names tabs as the Mac does: a factory stage's tab reads "Claude · spec" instead of "Claude", and two tabs of one agent in the same place read "Claude" and "Claude 2". The agent view's header shows that name too, and on a phone it keeps its room ahead of the project and branch.
- On the phone remote, an agent whose conversation openOrchestra can't read yet (Kimi, Muse, Antigravity, Cursor and custom agents) says **Terminal only**; tap it for why. Before an agent's first reply the Conversation view says the conversation shows up after it and offers **Open Terminal**.
- The phone remote's conversation uses plain icons for tools and thinking instead of emoji, so they look the same on every phone and in dark mode. Grok's and Codex's tools get their own icons, and other tools a wrench beside their name.
- With agents waiting for you, the remote's page title reads "(2) <your Mac> · openOrchestra" and the home screen app shows a badge where the browser allows it, without asking for notifications. On a tablet with nothing open, every waiting agent is listed with a button to open it.
- The phone remote says how to share a tab the same way everywhere: on your Mac, click Remote in a tab's title bar, or right-click the tab and choose Allow remote control. Screen readers hear agent names ("Claude Code", "Cursor") instead of their ids.
- A task's finished factory stage tabs fold into one `✓ N finished` chip after the Factory tab instead of filling the tab strip. Its menu shows any of them again or closes them all; the tabs stay open, so their terminals keep working.
- The Factory view's run header is three rows: the title, then chips for the repo, workflow, start and duration, permissions and the verify words (`risk high` in amber, `proof ✓` in green), then the request on one line with Show all. A finished stage's Result reads as a grid of its outputs, summary right after the lead fields and long values cut at three lines with Show all; Copy and the reader still give everything. An attempt's line leaves out `no corrections` and `no nudges`.
- The Factory view's pipeline graph is tidier: fix stages such as `code_review_fixes` sit under the stage they fix with a short loop and a `max N` pill, boxes are smaller and never shrink (the graph scrolls sideways instead), done stages show only their time and a stage run more than once shows `×N`.
- The Review panel's changed-files list groups files under one heading per folder, with only the file name on each row, so same-named files such as `prompt.md` can be told apart. openOrchestra's own `.harness/` files sit in one section at the bottom of each project, collapsed by default and still counted. Click any heading to collapse or expand it; the state lasts until the app quits. The body opens on the first file the list shows, ↑/↓ skip collapsed groups, binary files read `bin` instead of `+0 −0`, the status letter sits beside the counts and the open-in-editor icon shows on hover. Hover a row or heading for its full path.
- The Review panel and a Diff tab lose the `REVIEW <branch>` row: Overview moved into the controls row, and the base button's tooltip names the branch ("Comparing feat/x with main. Click to change"). `Changed files` always reads `d/N reviewed`. The file the body shows gets a header bar that stays put while the diff scrolls, with a Viewed checkbox, its status, folder and name, its counts, the Markdown preview toggle and open in editor; the body no longer repeats the file name.
- The Review panel's diff says where lines are left out: `⋯ 12 lines hidden`, with the function or heading git names, between hunks and above the first one. Click it to show those lines from the file, in unified and split view; they take comments like any other line. A shown gap stays open while the diff refreshes, and a gap holding a comment opens on its own.
- Opening an image in the Review panel shows the picture with its size, such as `After · 1280 × 800 · 214 KB`: Before and After side by side for a changed image (stacked when narrow), Before for a deleted one. PNG, JPEG, GIF, WebP, BMP and ICO files are shown; other binary files read `Binary file not shown · 34 KB` instead of git's one-line notice. SVG stays a text diff.
- The Review panel's diff is syntax highlighted with the editor's colours for the languages the editor colours (Rust, TypeScript, JavaScript, JSON, CSS, Python, Markdown, Go and more). Lines show at once and take their colours a moment later; added and removed tints and the changed-word marks stay, and unchanged lines stay dimmer. Removed lines are coloured from the old file and added ones from the new, so a line inside a long string or comment reads right. Files over 20,000 lines or 1 MB stay plain.

### Fixed

- Enter sends and Shift+Enter starts a new line in the Factory view's Answer and Feedback boxes; they did nothing before. Enter in an open question's Other box sends the answers when Send answers is enabled. Enter never approves.
- The Ports icon on the tools rail shows how many ports the selected task is listening on whichever tool is open or with the tools panel folded. It used to show only while the Ports tab was open. With no recent scan it shows no count rather than an old one.
- The Git icon on the tools rail shows a plain worktree's changed files when that worktree is selected under Projects. It showed none before.
- The Factories icon on the left rail keeps up with runs another openOrchestra instance starts or drives, such as one that stops to ask you or fails. It used to keep its old count until the Factory page was opened. With the Factory page and tabs closed, the board is read again every 30 seconds.

### Security

- `serde_json` is updated from 1.0.154 to 1.0.157 for RUSTSEC-2026-0649 (deserializing a RawValue from a map skipped JSON validation).

## 1.11.0 - 2026-12-06

### Added

- Right-click a failed run in the Factory page list to mark it done. It moves to Done at once, with no confirm. This works on an archived task's failed runs too, which before could never leave Failed, and on a run replaced by a later run: those are marked done on disk only, so no tab, worktree or queued run is touched. A run another openOrchestra instance drives, or an item of a split idea out of its turn, shows the item dimmed with the reason.
- Ready-made Fly scripts: in the scripts editor's Start or Stop phase, **Ready-made** › **Fly** writes a start and stop pair that runs the task's environment on Fly.io. Start sends the worktree folder to Fly's builder, runs it as a private app with no public address and opens it on localhost through `fly proxy`; it shows a snapshot, marked stale when the code changes, and Redeploy updates it. Stop destroys the app. Like any project script, they run only once you approve them. Needs `fly` signed in and a Dockerfile in the project.
- Task environments: a project can have start and stop scripts beside setup and teardown, in the same editor and under the same approval. Start runs the start script in an Environment tab on the task, with its own port, and the new Environment tool tab shows each environment's state and link with Start, Stop, Redeploy and Show output. Archiving or removing a task stops its environments first; one whose stop fails is listed as left running until a Retry stops it. A dot on the task's row shows the state, and a project's Start with the task switch starts its environment once a new or restored task's setup succeeds. Needs tmux.
- Ready-made sbx scripts for task environments: on a project's Start or Stop script, **Use sbx scripts** writes a start and stop pair that runs the environment on Docker Sandboxes, in Docker's cloud by default or in a VM on your Mac with `SBX_CLOUD=0`. Start sends the worktree's files that git does not ignore, keeps the sandbox in sync as you edit and links it privately on localhost. Stop deletes the sandbox and any secrets start stored, and an expired sandbox shows as Ended. Each script's first lines say what it sends where. Set `RUN_CMD` and `APP_PORT` at the top of start.sh, then approve the scripts as usual. Scripts you edited are kept as start.sh.prev and stop.sh.prev.
- Antigravity can run a factory and review its work: pick it as the Review agent in New Task, run an Antigravity task as a factory or name `agent: antigravity` in a workflow. Workflow files also accept `muse`, `opencode` and `kimi`, which the factory will run in a later release.
- The Tasks panel groups tasks by project: each project is a card with its name, task count and a + for a new task in it, and its rows no longer repeat the project name. Click a card's header to fold it; a folded card shows how many of its tasks need you or are working. Tasks spanning several projects stay above the cards. Turn it off with Group by project in the ⇅ panel.

### Changed

- Antigravity tabs and guarded factory stages open `agy` in auto mode (`--mode auto`): it approves edits and the commands it judges safe and asks about the rest. It used to open in accept-edits mode, which asked about every command.
- Script approval shows the text that will run and the lines that changed since the last approval. Scripts without a preview, such as one holding characters that reorder text, need an extra confirmation.
- Setup and teardown scripts now run from a copy of the text you approved, so `$0` names that copy rather than your script file. A project's scripts can find its files through `HARNESS_REPO_ROOT` or `HARNESS_WORKTREE`. A task's own scripts still start in the task folder and get `HARNESS_MEMBER_<PROJECT>` for each project in the task.
- A task's Factory tab stays in view at the left of the tab strip. When a task has more tabs than fit, the others scroll behind it.
- The website, README and contributing guide now say when your code can leave your Mac: only through a project script you approved. Task environments and their ready-made scripts follow the same rule.
- A factory plan that would split an idea into several pull requests now says so on its card, with the plan's reason, and offers **Build as one PR** beside **Split into N PRs**. The sidebar row and the task bar show Review for a plan instead of approving it from there. A plan of one item is built as one pull request, never split. Split ideas read "split into N PRs, one at a time" and their waiting items read "waits for K".
- A message, reply or notice for an agent that is showing a permission prompt now waits until you answer the prompt, then arrives in order. Lines are typed only while the agent itself is running in its tab and always reach that exact tab. A helper whose agent exited before its first prompt gets nothing typed, and its request says "The helper exited before it got the request."
- A helper request's card now shows the helper's name and agent kind, and **Always allow this kind for this task** covers only that agent kind in that task. A task or worktree with a standing allow has **Stop always allowing** in its menu. A task created later under the same name starts without one. Allows saved by an older build are dropped, so the next helper request in that task asks again.
- When a factory stage asks a question, the run's GitHub issue or Linear ticket now gets "openOrchestra is waiting on a question." without the question's text. A factory run whose branch changes `.github/workflows/` is held as a draft for you with the reason "Changes CI workflows". The merge dialog refuses to merge a pull request that changed after it opened: "This PR changed since you opened this. Reopen it to check again." A factory run whose worktree's own git config changed stops with "The worktree's git config changed. Check it, then Retry."
- On a full-tunnel VPN, **Add a device** now trusts the Wi-Fi or Ethernet network you're on instead of the VPN. The setup QR code uses the Mac's address on that network too.

### Fixed

- A factory PR merged by hand while the run watched its CI failed the run with "the PR was closed", and a split idea's next item stayed waiting on it. The run now ends there as done, the PR shown as merged, and the next item starts. A watch that finds the PR already merged, such as on a Retry, pushes nothing to it. A PR closed without merging still fails the run, now saying so.
- A factory stage waiting for you kept Approve, Feedback and Send answers at the bottom of its record, under the review and the attempt's result, so they took scrolling to reach. They now sit in a bar pinned under the record on the Factory page and a task's Factory tab, along with a question's Answer box, a held run's actions and Retry. The Feedback and Answer boxes are shorter and the bar leaves room for the conductor at his usual spot. On a short pane the header and graph scroll so the bar keeps its full height. Scrolling past the end of a result, a review value or a coverage table now carries on into the record instead of stopping.
- A long status in the conductor's bubble, such as a long command an agent is running, could run past the bubble's edge. It is now cut short with an ellipsis inside the bubble, and the time the agent has been at it stays visible.
- A task whose factory stage is running now says RUNNING in the sidebar, even while the stage's agent sits idle between turns, its result is waiting to be read or another openOrchestra instance runs it.
- With two openOrchestra instances open (Dev and release, say), the one that only shows a factory run kept the stage, count and run bar from when it loaded the run. It now follows the other instance within about 5 seconds. When that instance quits, it takes the run over and carries on as a restart would, instead of leaving it stuck. A stage whose agent is still working in the other instance's tab is left to finish first.
- Closing a tab whose session had already ended could end another tab's session whose name started the same way (tab 1 and tab 12, say). Sessions are now ended by their exact name.
- A factory stage whose agent hit a usage limit that resets more than 30 minutes away, or shows no reset, waited for hours or days. It now starts over on another installed agent, such as Claude Code instead of Codex, and says so. A short limit is still waited out, and if no other agent can take over the run waits and then parks as before.

### Security

- Hardened agent collaboration: one agent can no longer hold all of the `oo` hub's connections, a helper can't take the coordinator's name or a project agent's name. A task's A2A broker serves local clients only and refuses requests from web pages. A message is shown only to the agent that sent it and the one it went to, and only the agent it went to can finish it. A message held while its agent showed a prompt now waits for the next agent in that folder if the agent exits. A request the hub refuses is answered at once and holds no connection, and each read of a task's A2A outbox is bounded however the file is filled.
- Agent collaboration credentials now launch through private per-tab files. The hub stores token hashes and keeps existing tabs connected after an upgrade.
- The ready-made Fly template always excludes local secret files, Git metadata and agent state. Its proxy listens on localhost. Environment cards open only web links.
- Hardened how agents are started: a task brief, a helper's request, task context and other launch text now always reach the agent as plain text whatever your login shell is, fish and shells openOrchestra doesn't know included. The status hooks for Codex and custom agents are hardened too. A custom agent with an invalid key in a hand-edited settings file is ignored. The PATH the app builds from your login shell leaves out relative folders.
- Hardened a task's own files: the app now keeps a task's agent context, setup runner and setup status in a private folder of its own, outside the folder the task's coordinator works in, and setup and teardown run copies of exactly the scripts you approved. A script changed after you approved it asks again before it runs. `HARNESS_TASK_CONTEXT` now points to `tasks/.app/<slug>/agent-context.md` in the app's state folder; the coordinator keeps its folder and its conversations. The brief, references, attachments and scripts in the coordinator's folder are read without following a link and only up to a size limit, and a setup or teardown script that is there but can't be read stops with an error instead of asking for approval. Clearing, replacing and removing a task's files never follows a link, and dotfiles in a task's attachments are not copied into its worktrees.
- Hardened the app's state files: everything openOrchestra writes in its state folder (`~/.openorchestra`, outside your worktrees) is now readable by you only, and files and folders older builds left open are tightened at the next launch. Files it keeps in folders an agent works in are never written through a link. If the app can't make its state folder private it now says so in an error note. Updating your global Codex and Cursor hook settings keeps a linked file linked and keeps its permissions, and a hooks setting in a shape the app doesn't expect is reported and left as it was instead of being replaced.
- Hardened the factory and pull request flow: a factory run stops when its worktree's own git config appears or changes while it runs, it decides whether a repository has CI from the pull request's base branch on GitHub and it marks a pull request ready only while GitHub's head is the commit CI passed on. Merges from the merge dialog are pinned to the commit shown when it opened. Pull request news cards open only web links. Run files with invalid fields are ignored and a workflow's `model` and `effort` may use only letters, digits and `.` `_` `:` `-` `/` `[` `]` `@` and must not start with `-`. Unattended runs mark pull requests ready with hardened git settings. Run files naming an agent the factory doesn't run are ignored. A run with no record of its worktree's own git config stops at one until you check it and Retry.
- Hardened agent status and Remote: an agent's conversation is read only from that agent's own conversation folder, only from a regular file and only a bounded amount at a time. Status files committed to a repository are ignored, however the disk spells their names and even when a checkout brings one in later, and a status folder that is a link isn't read. A status folder committed as a submodule is ignored, and when git can't list a checkout's files its status files aren't read. A conversation that can't be read is read again only once it changes. Pairing a device accepts requests only from the Remote page itself. Device names drop invisible formatting characters.
- Hardened the release pipeline: CI's third-party actions are pinned by commit and kept current by Dependabot. The pi extension and the build helpers' lockfiles are audited too. The Homebrew cask update refuses a disk image that isn't signed and notarized by the release team.

## 1.10.1 - 2026-12-05

### Fixed

- A task no longer shows STOPPED while its agent is running when the app was opened from Finder or the Dock. Opened that way the app has no language setting, and tmux then answered in a form the app read as "no agents". For the same reason, an agent tab the app had lost track of came back as a plain shell tab.

## 1.10.0 - 2026-12-05

### Added

- Rail icons carry counts: tasks that need you or are working, and factory runs that need you.

### Changed

- The sidebar is an icon rail (Tasks, Factories, Projects, Archived) with a list panel beside it. Click an icon to show its list there; click it again, or «, to fold the panel. ⌘B still toggles it.
- Factories and Workflows are one rail entry: its panel switches between Runs and Workflows, and the run or workflow you pick gets the full width.
- The tools panel's tabs are an icon rail on the right edge, with counts on Git, Review and Ports; click a tool again to fold the panel. The Device tab is called Devices.
- CPU and memory moved from the sidebar to the top bar, so they show on every screen; click them for each worktree's share. The top bar's sidebar and tools toggles are gone: the rails do that now.
- Archived projects get their own searchable list, like archived tasks and worktrees, where each one can be restored or removed from the list (its files stay on disk). Both lists open from the rail's Archived panel.
- The Archived tasks & worktrees and Archived projects lists close with **Close** instead of **Cancel**.
- App text reads more plainly: em-dashes and serial commas are gone from labels, tips, notes, notifications, the phone remote and `oo`. A request typed into an agent's terminal now ends `(reply with: oo reply <id> "<answer>")`.
- Google Antigravity is called **Antigravity** in the agent menus, Settings and the phone remote. Claude Code now stays first in the agent list out of the box, whatever the other agents are named.

### Security

- The `rsa` library in the app moves to 0.10, fixing a timing side channel that could in theory recover a private key (GHSA-c38w-74pg-36hr). It came in through Zed's sign-in code, which openOrchestra carries but doesn't use.

## 1.9.0 - 2026-12-04

### Added

- Muse Code (Meta's `muse`) and Google Antigravity (`agy`) run as agents: in agent tabs and as a task's agent, with their logos, install commands in the Agents tab, and on the phone remote. A restart after the agent went missing continues its last conversation in that folder. The sidebar shows when each one is working and when its turn ends; Muse also reports what it's doing and when it waits for your approval, from its documented hooks (only the turn signals have been seen from a real run so far). Antigravity has no waiting signal. Muse's status hooks ride on its launch line and write nothing into your project; they would replace any hooks in your own Muse settings for that run, so if you have some, Muse goes without the sidebar status. Antigravity's go in `.agents/hooks.json`, which is excluded from git locally. When your repo tracks that file, or `.agents` or a file of ours in it is a symlink, it's left alone and Antigravity shows no status in the sidebar. Like Kimi, they don't run factory stages, task briefs or reviews yet.
- New Task picks GitHub issues as well as Linear tickets: one box searches both (#123 or 123 finds an issue by number), and a picked issue names the task, fills the brief and is attached for every agent. GitHub goes through gh, so there's nothing new to sign in to. The factory comments its PR on the issue, and the PR closes it when merged, except when the run is split into stacked PRs or the task also has a Linear ticket: then close the issue yourself.
- A task's (or a project's worktree's) pull request is watched: new review comments (from anyone but you, bots included), failing CI and merge conflicts show on the task's or worktree's row and as a notification, and **Send to agent** hands them to its agent. Nothing is typed into a terminal unless you press it. The first time a pull request is watched, the comments already on it show once, as unread.
- Merge a task's or a project's worktree's pull request from its row menu: the dialog offers the repository's allowed merge methods, squash first, and once the pull request is merged offers to archive the task or worktree. In a repository with a merge queue it says the pull request was added to the queue.
- Archived tasks can be restored: **Archived tasks & worktrees** in the sidebar lists them, and Restore brings a task's worktrees back from their kept branches at the same folders (from GitHub if a branch is gone locally), so agents can pick up their earlier conversations. Delete… removes one for good.
- Agents can work together: an `oo` command in every task agent (and every agent in a project's worktree) lists agents, asks one and gets its reply, and asks you to let a helper agent join any task or worktree as a new tab. A short `openorchestra-oo` skill installed for Claude Code, Codex, Antigravity and agents that read `~/.agents/skills` teaches them to use it; Settings → Agents → Teach agents the oo command turns it off and removes it.
- **Agent activity** in a task's or a project's worktree's menu lists what its agents did with `oo`, newest first: who asked whom, what, and how it ended (answered, denied, expired…), including helper requests and your approvals.
- Double-click a stage in a factory run's graph to jump to the terminal of the agent running it.
- In the Factory view, **Expand** on a stage attempt's prompt, inputs or result, and on a value to review, opens it in a reader over the window at full height, with Copy; Esc or × closes it. An attempt's panel also grows with the window, up to most of its height, instead of stopping at ten lines.

### Changed

- In a factory run's graph, the stage you've opened keeps its colour (a finished stage stays green) and gets a ring around it, instead of turning grey.
- The sidebar's section of removed projects is now titled **ARCHIVED PROJECTS**, so it isn't confused with **Archived tasks & worktrees** above it.
- A project's setup and teardown scripts now live in `~/.openorchestra/hooks/<project>/`, never in the repo, so they can't end up in a commit. Projects with scripts in their folder (`.openorchestra/`) get a one-click move, from a notice in the sidebar or the scripts editor. Copies already committed are left alone and stop being used once moved; other copies are removed from the project folder. The editor no longer has a Repo | Local switch, and **Clear** (after asking) removes all of a project's scripts.
- Agents in a multi-repo task hand work to each other with `oo` instead of the `delegate.sh`, `complete.sh`, `status.sh` and `reject.sh` scripts, which are no longer written (old copies are deleted). The task's A2A broker accepts each agent's own `oo` token instead of a per-task key, and the old key file is deleted when the broker starts. Agents started before updating don't have `oo`: restart them to use it.

### Fixed

- In the Factory view, scrolling inside a stage's result, prompt or a value to review no longer scrolls the whole record with it; a box that fits leaves the wheel to the page. An open picker on the Workflows page keeps the wheel too, so the page under it stays put.
- Settings → Agents shows Google Antigravity's full name, off switches are visible in dark themes, and a custom agent's status options fold under one line.
- In New Task's Ticket box, Enter no longer picks a ticket from the previous search while the new one is still loading; it waits for the results.
- A project's `+` makes a plain worktree again, listed under that project, instead of a one-project task under Tasks, and it stays there after a restart. Its row shows its ahead/behind/changed counts. An archived one is listed in **Archived tasks & worktrees** in the sidebar by when it was archived, to restore or delete, and a new worktree can't take its name meanwhile: the form says so and stays open. Restore is turned off, saying why, while the project isn't in the sidebar.

### Security

- A repository can no longer make openOrchestra write, overwrite or delete files outside it through symlinks in `.claude`, `.grok`, `.agents` or `.harness`, run its own git fsmonitor when an Antigravity tab opens, or crash it with a malformed `.claude/settings.local.json`.
- The app's WebAssembly runtime (wasmtime, which runs editor language grammars) is updated from 48.0.9 to 48.0.11 for RUSTSEC-2026-0633 to -0643 and -0646 to -0648, two of them critical.

## 1.8.1 - 2026-12-03

### Added

- An agent's spinner shows what it is doing: a small animated mark for thinking, searching or reading, writing, running a command, handing work to a helper or using another tool, on its tab, its sidebar row and the conductor's caption. A tab's spinner names the activity on hover. When it waits on you, the sidebar row and the caption show a question mark if it asked you something and a padlock if it needs your OK; a tab shows the question mark too, and leaves a permission prompt to the sidebar. Agents that report no tools keep the plain spinner.

### Changed

- The editor and terminal are built on Zed v1.31.0 (from v1.28.1), and the other dependencies of the app and the phone client are updated to their latest compatible releases. On this version the status bar under a file tab shows Zed's file tree and Git buttons again; they have no effect there.

### Fixed

- A dropdown or ⋯ menu near the bottom of the window opens above its button when it doesn't fit below, instead of being cut off or covering the button.
- A task's brief now starts its main agent: on a multi-project task, the coordinator starts on it once Start agents finishes or is skipped; on a one-project task, the first agent tab you open starts on it. This works with Claude Code, Codex and Pi (a very long brief is pointed to rather than pasted); with other agents, and in factory runs, nothing changes. Before, Claude Code got the brief only as background context and sat waiting.

## 1.8.0 - 2026-12-02

### Added

- Workflows: a chat panel changes a custom workflow from a description. The agent edits a working copy and replies in formatted Markdown; the app checks the change, lists what it would change, saves it only when you answer Yes, and each change can be undone; it can't make a workflow unattended or change approval steps. For now the chat is available on macOS, with Codex or Claude Code. The page also reloads when a workflow's files change on disk; with unsaved changes it asks first.
- Mark a stuck factory run as done from its ⋯ menu; it closes the run without counting it as failed.
- A task started as a factory run has a Factory tab first in its tab strip, showing its run, graph and stage records in place.
- The sidebar can sort projects and tasks by name, A→Z or Z→A, from their reorder panels; new ones land in place.

### Changed

- A factory run asks you to approve its verification skill as soon as it starts, so verify doesn't have to stop for it, and shows the skill (or what changed in it since you last approved) right in the run.

### Fixed

- A workflow stage that runs an app job and is marked for approval now waits for your approval, as an agent stage does.
- The review overview no longer waits past its time limit when an agent leaves a process running.
- A workflow file that is huge or not a regular file no longer stalls the Workflows page; it shows as unreadable.

## 1.7.4 - 2026-12-01

### Security

- The phone remote's build tools are updated: terser to 5.51.4 (GHSA-6jpm-p5cq-9q44: source maps could leak the input source) and tar to 8.0.4 (GHSA-25mm-r35j-6hgm: a sync extraction that never completes). Both run only while building or installing the phone client.

## 1.7.3 - 2026-12-01

### Changed

- Workflow stages pick their model from a dropdown of the chosen agent's models.
- Sidebar: a single-repo task is one compact card, a branch named after its task is hidden, and a stopped agent shows a quiet ring.
- Sidebar: a task's avatar (initials and colour) can be edited again by clicking it.
- Sidebar: a task's worktrees are listed only under TASKS.
- Factory: a long pipeline scrolls to the open stage, with a scroll bar under it.

### Fixed

- A task no longer shows STOPPED while its agent runs behind a wrapper script or a shell without job control.
- Factory: the merge-risk report uses the record's text size, and a failed attempt's reason no longer overflows its card.

## 1.7.2 - 2026-12-01

### Fixed

- New Task's Linear picker shows tickets again. It read none of Linear's current replies, so it always said no tickets matched.
- New Task's Linear picker finds tickets by team and number: `MIN` lists the team's tickets, and `MIN-5`, `min 5` or `5` find the ticket, with the team's tickets that start with that number shown while you type. It shows every ticket found (up to 50) in a scrolling list, not just the first 8.
- A factory run started from a Linear ticket comments on it again; Linear renamed the tool the app posted comments with.
- New Task no longer drops "Run as factory" without a word when you tick a second project. While it's on, Projects picks one project (a pick swaps it).

### Changed

- New Task puts the Linear ticket first when you're signed in to Linear, with the cursor in it, since picking one names the task and fills the brief.
- New Task's Linear picker lists tickets in a box: each shows its number, in bold, beside its title and a status chip, and its labels below in their Linear colors. ↑/↓ move through them and Enter picks one. With an empty search it lists only the factory label's open tickets.
- STATS is back at the top of the sidebar, above Factories.
- Workflows shows a workflow's or stage's settings under the graph instead of in a column beside it, so the graph gets the page's full width. The graph stays put at the top; only the problems and settings under it scroll.
- New Task is less crowded. Projects, Workflow and Review agent are dropdowns (↑/↓, Space, Enter and Esc work from the keyboard). Review agent shows each agent's icon, and which agent "Other agent" and "Same as the task" come to. The workflow's permission level is a tag on its box. Help that sat under fields moved into an ⓘ beside each label, the stages share one "Ask me before moving on" heading, and Branch now comes before Run as factory.

### Added

- New Task's Linear picker says when a ticket is blocked right now: “Blocked by” with each open blocker's number and title, in the list and on the picked ticket.
- New Task's Linear picker shows each ticket's assignee: their Linear photo, or their initials until it loads.
- The Factory view's run list has a **New run** button, like the empty view's **Start a factory run**.
- Picking a Linear ticket fills the brief with its title and where its text is: “Implement Linear ticket ENG-123: Fix login. Its full text is attached as linear-ENG-123.md. Meet its acceptance criteria, and ask if anything is unclear.”

## 1.7.1 - 2026-11-30

### Added

- A factory run started from a Linear ticket comments on it once per event: when it opens its draft PR, when the PR is marked ready, and when it waits on a question or your approval.
- New Task picks a Linear ticket: it lists open tickets with your factory label and searches by text or number (ENG-123). Picking one names the task after it and fills the brief with “Execute the ticket ENG-123 and follow its acceptance criteria.”, both still yours to edit; text you typed is never overwritten.
- Settings → Factory → Linear: sign in with Linear (in your browser, through Linear's official MCP server; nothing is sent to Linear until you do) and set the factory label New Task's ticket picker lists first (`factory` by default).
- New Task's factory step lets you choose who reviews the run: the other agent (as before), the same agent as the task, or a named one. Request to Ready PR no longer needs Codex installed when you review with the task's own agent.

### Security

- The Linear sign-in is kept in the system credential store, and the app's one network HTTP client sends only to `https` hosts on `linear.app`, following no redirect.
- SECURITY.md now describes what unattended factory workflows trust, what the app guards on its own side, and what the merge gate can't promise.
- Your machine-local hooks (`~/.openorchestra/hooks/<repo>.toml`) and a task's own `setup.sh`/`teardown.sh` now ask for approval before they run, like a project's committed hooks: any program running as you, agents included, can write them. You'll be asked again if they change.
- A factory verify stage waits for your approval before following a verification skill the repository supplies, or one an earlier verify run wrote, until you approve its exact content with Approve skill. A changed skill asks again.
- The folder trust an unattended factory run adds to Claude Code's and Codex's configs is taken back once its worktree is archived or deleted. Trust you set yourself is never touched; trust written by 1.7.0 isn't tracked and stays.
- An unattended factory workflow's own git commands run no hooks, fsmonitor or askpass the repository configures. Guarded workflows still run your hooks (pre-push checks, git-lfs).
- A factory run file whose id, stage names or branch refs aren't plain names is skipped on load instead of steering file paths or git commands.
- Factory stage prompts are never written through a `.harness` link a repo commits; the stage fails instead of writing outside the worktree.

### Changed

- A factory task's sidebar row is quieter: instead of a chip per stage, it shows where the run is (`5/13`, or `2/4 · 6/13` on an idea's item) and a thin progress bar, both in the run's state colour. Hover over the count for the stage.

### Fixed

- Reopening phone setup right after its port was freed no longer reports "another app" using the port.

## 1.7.0 - 2026-11-30

### Added

- Factory runs (preview): tick "Run as factory" in New Task to triage, implement and open a draft PR on their own, following the built-in Request to PR workflow.
- Each factory run keeps the workflow it started with, even if you edit your blueprint while it runs.
- Answer a factory agent's question and it carries on in the same session.
- The Factory view, from the sidebar's Factories entry: every run, including archived tasks' runs, with its request, repo, task and how long it has run, with its controls in the header, each run's progress, its workflow drawn with the path it took and what each stage does, every attempt (older ones collapsed, each opened or collapsed from its header) with its prompt, inputs and result shown as formatted text (as are the values a stage gives for review), and whether a stage's agent is starting, working, quiet or paused.
- Choose which factory stages wait for your approval when you start a run; a stage waiting for it says what to review, and a spec lists its open questions with options and a recommendation.
- Factory stage tabs are named for their agent and stage, finished ones are ticked, and task rows show a run's stages.
- Stop, pause, resume or nudge a factory run from the Factory view: Stop ends it (Retry restarts the stage), Pause interrupts the agent, Resume and Nudge tell it to carry on; a stalled run offers Nudge only while its agent is still there to hear it.
- The factory has a second workflow, Request to Ready PR: a second agent reviews the change, the app opens the PR and watches CI, and hands it over marked ready for review. Pick it in New Task.
- A Workflows page under Factories edits factory workflows: duplicate a built-in, change its stages, routes, agents and prompts, and save only what the factory can run.
- Task briefs take images: drop or paste them into New Task's Brief, and every agent on the task sees them.
- The factory plans big ideas into a stack of small PRs, built one after another, and queues runs beyond 3 at a time.
- Factory runs keep going overnight: unattended workflows, waits for usage limits, agent-resolved rebase conflicts and a morning summary.
- Factory PRs carry proof from the running app and a merge-risk rating; risky or unproven ones wait for you as drafts.

### Changed

- The sidebar's CPU and memory stats sit at its bottom, with CPU in cores.
- The conductor's badge says which factory run needs you and opens it.
- The New Task dialog's project list is easier to read, with full-size checkboxes.
- Deleting a task that has factory runs warns that their history goes with it and offers Archive instead.
- PROJECTS lists only worktrees no task owns; a task's worktrees are under TASKS, with an "N in tasks" line under their project.

### Fixed

- Messages openOrchestra types into a Codex agent (agent messages, restart nudges, factory answers) are submitted, instead of being left in Codex's input box.
- Deleting or archiving a task no longer fails with "is not a working tree" when its worktree folder was already removed; the app no longer recreates a removed worktree's folder when it starts.
- After a restart, a worktree whose editor, chat or diff tab was the one shown opens on that tab again, instead of on another tab.
- Sidebar task rows line up: a task's repo rows sit under its title, the guide line runs under the avatar, the selected row's highlight spans the tile evenly and badges end at the tile's right padding.
- The task list uses the sidebar's free space when Projects is collapsed, instead of stopping at 30% of its height.
- Git and GitHub CLI errors name the exit code in words ("exit code 128", "stopped by a signal") instead of showing "exit Some(128)", and no longer repeat "forge command failed:" before the gh message.

### Security

- Phone remote pairing and quick-reply requests use size-bounded, strict JSON deserialization.

## 1.6.0 - 2026-11-25

### Added

- **Device tab** (macOS): watch a running iOS simulator live from the tools panel, picked from every simulator on the Mac. Falls back to about 2 frames a second when this Xcode's simulator display API isn't available.
- Boot and shut down simulators from the Device tab.
- **Device tab controls** (macOS): rotate, Home, dark/light appearance, text size and copy-screenshot buttons under the live simulator view.
- The Device tab draws the iPhone's frame and rounded screen (toggle with Show frame).
- Click, drag, scroll and type on the Device tab's live view to use the simulator directly.
- Android emulators in the Device tab: live picture, picked from the same list as iOS simulators, and stopped AVDs boot from the picker.
- Click, scroll, type, and the Device bar's controls (plus Back) on Android emulators.
- Android emulators get their device frame in the Device tab.

### Fixed

- Android boot errors show the launcher’s first failure message.
- Android boot can be retried if the launched emulator exits before the picker sees it.
- Android input stays tied to the verified emulator connection if its port is reused.
- Android keyboard and paste stay available when the emulator screen size is unknown.
- The Device tab retries when an Android stream cannot produce a usable first frame.
- The Device tab clears the Android picture and touch area when the display goes inactive.
- A replaced Android screenshot stream cannot stop its replacement after a resize.
- Android settings and graceful shutdown stay tied to the selected emulator run.
- An Android shutdown confirmation expires when the emulator restarts.
- The Device tab replaces the picture and its controls together when an AVD restarts.
- The Device tab tracks simultaneous Android boots independently.
- Android boot offers stay busy until the picker sees the emulator running.
- The Device picker keeps its last AVD inventory and reports Android listing failures.
- The iOS screenshot fallback stays active while listing simulators fails.
- Android live-view retries continue when listing iOS simulators fails.
- The Device tab returns keyboard focus and backs off when input cannot start.
- An unknown tools-panel tab in prefs.json no longer resets every setting.

## 1.5.0 - 2026-11-22

### Added

- **Windows** (beta): openOrchestra runs natively on Windows 10 and 11,
  built from source. `.\make setup`, `.\make run` and `.\make install` (or `make.cmd`) build
  it with the GNU toolchain, without Visual Studio or admin rights, and
  `.\make dist` and `.\make uninstall` package and remove it. Agents and
  shells run in the bundled `oo-session.exe`, so they keep running after you
  quit, their tabs reattach when you reopen the app, and the phone remote
  attaches to them. Browser tabs use Edge WebView2, notifications are
  Windows toasts, and ⌘ shortcuts are Alt (Ctrl in the editor), shown with
  Windows labels and remappable in **Settings → Shortcuts**.
- **First-time Checks** has an **Agents** tab: every agent CLI the app
  drives, with its version or its vendor's installer. Each fix command has
  **Copy** and **Run in shell**, which types it into a shell tab in the
  selected worktree. An agent that is installed but won't start says why
  (and asks for a newer Node.js when that is the cause) instead of offering
  to install it again.

### Changed

- The Claude Code and Grok status hooks report only sessions the app
  launched, so an agent you start yourself in the same worktree no longer
  drives the task's status.

### Fixed

- First-time Checks shows the version of a tool that prints it on stderr
  (pi).
- The app menu's tooltip no longer covers About, and **Add a device** fits
  smaller windows, so Done stays visible.
- A task's setup says so when it couldn't be typed into its shell tab,
  instead of reporting "setup finished", and waits at most 4 seconds for
  that shell to appear, however slowly tmux answers.
- An agent tab's status and notifications come only from that agent: a
  test suite or another agent CLI run inside a Codex tab no longer has it
  announced as "pi finished" or shown as Grok.

### Security

- `url` is updated to 2.5.9 (RUSTSEC-2026-0592: a stack overflow in
  `Url::origin()` on nested `blob:` URLs).

## 1.4.0 - 2026-11-20

### Added

- **Browser** tabs (＋ → Browser): a WebKit page next to your shells and
  agents, with back, forward, reload and Open in default browser. A blank
  browser tab lists the servers running in the task and the project's recent
  pages, a click away. Each
  project remembers the pages its browser tabs open, and the address bar
  suggests them as you type (↑/↓ and Enter to pick one). **Settings ›
  General › Clear browsing history** forgets them. The conductor stays
  visible over a browser page, with the page showing right up to his
  outline, and can be dragged there. Browser tabs have
  Developer tools (Web Inspector) from the address bar and from right-click
  → Inspect Element. Developer tools open docked in the tab (bottom by
  default; dock left/right or in a window from the inspector's toolbar,
  remembered).
- Links to local addresses (localhost, your network, Tailscale) and ports
  opened from the current project or task open in a browser tab. Other links
  still use your default browser. Change it in **Settings › General**.
  A server printed as `0.0.0.0` or `[::]` opens through loopback, which
  WebKit can reach.
- Drag agents by their grip in **Settings › Agents** to reorder them. The
  order is used in the **+** menu and the new-task picker. New tasks start
  with your starred agent, else your last-used agent, else the top of the
  list; the filled ★ on a row marks which one that is.
- Star an agent in **Settings › Agents** to make it the default for new tasks.
- Agent tabs show a spinner while that agent is running. With several agents
  in one task or project, each tab shows its own.
- In the Review panel, ↑ and ↓ move between changed files once you've
  clicked one.
- In a changed line, the words that changed get a stronger highlight, in
  both unified and split view.

### Changed

- Sidebar rows leave a little more room between the status pill and the
  badges (PR, ahead/behind, CI) below it.
- Review Overview tabs show their icon first and the same running spinner as
  agent tabs.
- Settings are tidier. The long explainer above Agents is gone; its useful
  parts are now tooltips on the command field and the Codex row. A built-in
  agent with an edited command has a ↺ button that restores the default.
  On/off settings use switches. A custom agent's status and hook options are
  now visible choices instead of chips you click to cycle.
- A new **General** settings pane, where Settings now opens, holds Terminals
  on quit and the always-on conductor. "Show gitignored files" moved to
  **Editor**, and the Diff pane is now called **Review**.
- With no saved order, agents are listed alphabetically in Settings, the **+**
  menu and the new-task picker, and the top one (Claude Code out of the box)
  is the default for new tasks.
- The **+** menu lists Shell and Editor first, then your agents under their
  own **Agents** heading in Settings order, and every item's label now lines
  up. Terminal is now Shell.
- Tabs show a colored icon for every kind and title-case names (Shell,
  Editor, Diff, Claude, Codex, …) instead of the stored lowercase titles, and
  the phone UI uses the same names. An agent tab's running spinner sits after
  its icon. Editor and file tabs show Zed's logo in Zed blue, Shell's `❯_` is
  cyan and Diff's `⑂` is pink.

### Fixed

- OpenCode tabs show when the agent is running or waiting again (OpenCode 2
  moved its server; the app now reads status from inside each OpenCode
  session).
- OpenCode tabs can be used from your phone when your OpenCode `cli.json`
  has comments or trailing commas. The app used to skip its plugin for those
  files.
- Tab and Shift-Tab cycle through controls in Settings, New Task, and New
  Worktree with a visible focus indicator. Settings scrolls the focused
  control into view. macOS accessibility exposes Settings navigation, agent
  switches, and the task form.
- New Task and New Worktree show a missing-name error beside Name, focus
  the field, and clear the error as soon as you enter a name.
- Settings keeps its navigation and close button in place when changing panes.
  Agent names match the tab menu and the default marker leaves room for the
  full name.
- The tools panel labels Git's count as changed files. Review shows the comment
  count with its comment actions and in the tab tooltip.
- The selected file in the Review panel's file list is now clearly
  highlighted.
- Added and removed lines in the diff are tinted across the full width
  instead of stopping where the text ends.
- The update prompt for Homebrew installs now gives the full cask name,
  `brew upgrade --cask omarpr/tap/openorchestra`, so the copied command
  targets the openOrchestra tap.
- Status messages are shown in red only when something failed. A success
  message that happens to name something like "Error Phone" stays in the
  normal color.
- When you change a keyboard shortcut in **Settings › Shortcuts**, pressing a
  key combination that already does something, like ⌘W, now records it
  instead of running it.

## 1.3.0 - 2026-11-19

### Added

- Open **Overview** from the Review panel to generate a review with Codex,
  Claude Code, pi, or Grok. It reviews branch commits and local changes,
  including staged, unstaged, and untracked files. For a multi-repository task,
  it uses each repository's configured base. You can cancel a run or refresh
  the report.
- Review Overview shows a recommended reading order when the report provides
  one. Each step says what to look for, marks your place as you follow it, and
  links to changed files in the editor. The writeup also links recognized
  file references to the editor.
- Choose the review CLI and model in Settings → Diff. **Chat about this**
  opens the report in a fresh agent tab with the same CLI and model for
  Codex, Claude Code, and pi.
- Grok is a built-in agent in Settings → Agents and appears in the agent
  picker when enabled. It uses the locally installed `grok` CLI and opens a
  plain shell if the CLI is missing from `PATH`. Grok starts in auto permission
  mode, receives task context, and can resume the latest session in the
  current directory. Grok's status and notifications require trusting the
  folder in Grok. Shared Grok tabs show the Grok name and icon on the phone.

### Fixed

- An agent started from inside an agent tab but working in another worktree
  now reports status for that worktree instead of the parent tab.
- The Review Overview tab shows the CLI and model chosen in Settings as soon
  as they change.
- With Review Overview focused, ⌘W closes its tab and ⌘Q quits openOrchestra.
- The sidebar shows pull request and CI badges for open pull requests,
  including drafts, opened by the signed-in GitHub user.
- Renamed worktree rows in the Projects sidebar leave the second line for Git
  and pull request badges. Hover over the row to see its branch.
- Review Overview restores the last completed report and its tab after a
  restart, even when an older build shares the same pane settings.
- Review Overview reports a missing CLI when generating a report or opening
  **Chat about this**. If the CLI was removed after generation, the completed
  report stays available.
- An agent tab recovered at startup shows the status that tab last saved.
- Review model lists open from the last saved catalog. **Reload models** asks
  the CLI for an updated list.
- Agent status, alerts, and waiting-tab navigation follow the tab that produced
  them when several agents share a worktree. The collapsed Conductor badge
  counts running agent tabs.
- Starting to watch several worktrees no longer blocks status updates on Linux.
- Notifications can arrive while another agent tab is selected, the app window
  is inactive, or a maximized tools panel covers the center pane.
- A closed or exited agent clears its own activity. Running agents keep their
  status when a tmux pane listing fails.
- Closing a file preview keeps the neighboring tab selected. Clicking an
  already open file in the Explorer brings that file's tab forward.
- An untracked file named `-` is included in a Review Overview diff, and a
  failed untracked diff with no patch counts as an omission. The report shows
  patch omissions and truncation, and explains when the snapshot uses an empty
  tree or falls back to uncommitted changes because it cannot find a merge base.
- Built-in Codex launches use `--no-daemon` when supported so the Conductor
  and notifications receive Codex's status updates.
- Closing the active tab selects the next tab to the right, or the tab to the
  left when closing the last one.

### Security

- Update the desktop app's Wasmtime and heapless dependencies to patch
  advisories reported by RustSec.
- Review Overview configures each CLI to restrict tool access during its
  one-shot snapshot review.

### Known Issues

- Opening an agent tab while a file tab is open can return focus to the editor.

## 1.2.1 - 2026-11-19

### Fixed

- Keep native macOS menu items (`About openOrchestra`, `Check for updates…`,
  `Settings…`, `First-time Checks…`, `Go`, and `View`) enabled and responsive
  even when no pane or editor is focused, and restore workspace focus after
  closing dialogs.
- Run startup tool-requirement checks off the UI thread so the desktop window
  opens and responds immediately without waiting on CLI version probes.

## 1.2.0 - 2026-11-18

### Added

- Attach PNG, JPEG, or WebP screenshots up to 8 MiB from the phone agent
  composer, with an optional caption. Codex receives an image attachment and
  other agents receive the file path on the Mac.
- Dictate editable phone replies with on-device transcription on supported Macs
  running macOS 26 or newer. Development and release builds compile the helper
  with the macOS 26 SDK or later, and app bundles include and sign it.
- Shared OpenCode 2.x tabs show the active session in the phone web app’s
  Conversation view. The view becomes available when the first export arrives.
- Desktop project and worktree rows show clickable pull request numbers and CI
  chips. The right-click menu opens the pull request, and the CI chip opens its
  Checks tab.

### Changed

- Settings → Agents defaults to `codex --sandbox workspace-write --ask-for-approval on-request`
  for new Codex launches. Codex uses its normal hook trust prompts.
- Desktop project and worktree rows have equal padding and a consistent height
  with or without status badges and Git details. Chips show commits ahead or
  behind and the number of changed files.
- Desktop and phone checkout rows show the checked-out branch. The default
  branch appears only while it is checked out.
- The phone Conversation view shows one live Thinking indicator, hides empty
  reasoning history, and aligns tool rows across agents and shells. Codex command
  details show the executed command and its output.
- The phone agent list puts elapsed time next to the status badge, aligns agent
  and shell icons, and removes the duplicate shell prompt glyph.
- Desktop agent launch preparation runs in the background to keep the app
  responsive while hooks and terminals are set up.

### Fixed

- Reuse the same task or worktree name and Git branch across projects, including
  standalone projects. New slugs include the task, home project, and branch.
- Pull request and CI status follow the checked-out branch in each repository,
  even when multiple projects use the same branch name. Repositories awaiting
  their first commit display the current branch name.
- Starting multiple specialists keeps their panes open until their tmux sessions
  are ready and delivers queued messages after startup.
- Concurrent OpenCode launches can install the phone integration safely. The
  export recreates missing transcripts and preserves Unicode when truncating
  long entries.
- The phone web app keeps its controls available if a view fails to load, renders
  basic Markdown on older browsers, and retries temporary device lookup failures.
- Long phone drafts wrap and scroll. Dictation is available on supported
  languages, can retry transcription from the same recording, and keeps Stop and
  Cancel available during an active recording.
- Canceled or failed screenshot sends clean up files that never reached the
  agent. A file stays available once its path may have reached the agent.
- Address Rust lint warnings in headless remote builds without web assets.

### Security

- Screenshot uploads validate image structure and dimensions, limit concurrent
  uploads, and time out slow requests. Delivery rechecks device write access,
  session sharing, and the target agent before sending. Dictation also rechecks
  write access before starting the transcription helper.
- Disabling phone remote stops shell and OpenCode transcript exports, even if the
  agent list is refreshing. OpenCode exports are cleared when a tab is unshared.
- Phone setup diagnostics omit local listener details and the certificate
  directory from app logs.
- The CI and dependency audit workflows use read-only repository access.

## 1.1.0 - 2026-11-18

### Added

- **Ports tab** in the tools panel: the servers a task is running, with Open in
  browser and Copy URL, plus the rest of the Mac's listening ports under
  "Other on this Mac".
- Ports published by Docker containers show the container (Compose service and
  project, or the container name) with a Docker icon and the port inside it.
  Compose containers started from a task's folder appear under that task, as
  do containers with a folder from the task mounted in. A plain `docker run`
  container whose name starts with the project's (`comicchat-ergo` for
  `comic-chat`) is listed there too, marked "matched by name".
- A server that's no longer under the task's terminals (started in the
  background, its shell gone) is still listed under the task when it runs from
  inside the task's folder. Hovering a row shows its folder.
- Ports tab rows can be sorted by port or name, ascending or descending, from
  two dropdowns; the choice is remembered. Its "This task" and "Other on this
  Mac" lists collapse like the sidebar's sections and remember their state.
- File tabs show the editor's `{ }` mark, so it's clear they are the zed
  editor.
- Syntax highlighting for the rest of zed's built-in languages: Markdown, C,
  C++, JSONC, `.env`, diffs, git commit messages, go.mod/go.work, JSDoc and
  regular expressions.

### Fixed

- The Review base menu on a project's main checkout read "vs HEAD" and showed
  the same files as Uncommitted. It now reads "vs origin/<default branch>" and
  shows everything the checked-out branch changes.
- The Markdown preview (eye) button showed on the preview itself, where it did
  nothing. It now shows only on the Markdown file.
- The Markdown preview (eye) button did nothing in a file's own tab when focus
  was elsewhere, for example after opening the file from the Git panel or a
  commit. It now always previews the file it sits above.

## 1.0.1 - 2026-11-17

### Added

- **About openOrchestra** in the app menu: the standard macOS About panel with
  the logo, the version and a link to the repository.
- **Check for updates…** in the app menu. It asks GitHub for the latest release
  only when you click it (there is no background check). Homebrew installs get
  the `brew upgrade` command to copy; other installs get a download link.
- `make release` asks whether to bump the version (patch, minor or major) and
  shows the current and latest released versions first.

### Changed

- Release tags now point at the exact commit that was built.

### Security

- The phone remote server sends `nosniff`, `no-referrer` and
  `X-Frame-Options: DENY` on every response, including the API and the setup
  page (the web pages already had a Content-Security-Policy).
- Pairing results are logged: each successful pairing, each wrong code, and
  each address locked out after repeated wrong codes.
- Updated the phone client's build tools (vite 6.4.6, vitest 4.1.12, and glob
  14 under workbox), clearing 20 of 21 advisories that affected only
  development, not the shipped app. The last one (picomatch) has no fix yet.
- CI audits the phone client's shipped dependencies on every lockfile change and
  weekly, alongside the existing Rust dependency audit.

## 1.0.0 - 2026-11-17

First public release: a native macOS app to run Claude Code, Codex, OpenCode,
pi and Kimi in parallel git worktrees, with Zed's editor built in, agents that
survive restarts in tmux, multi-repo tasks with a coordinator agent, diff review
made for agents, and phone remote control on your home network.
