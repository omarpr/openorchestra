# Polish the phone remote, widen its conversation view, and plan orchestra control

## Problem

The requester: "Let's do a polish pass in the web client for the remote
control. Also, we gotta allow more agents to see the chat view, it only works
with Claude and some others. How we can iterate towards having more control
over the full orchestra? Show some mockups if needed be."

That is three asks:

1. **Polish** the phone/tablet client in `web/remote` (React, Vite, shadcn).
   No defects are named, so this spec picks them (below), each tied to the
   code that causes it.
2. **Conversation view for more agents.** Today it works for Claude Code,
   Codex, OpenCode and pi. Grok, Kimi, Muse, Antigravity and configurable
   (`Other`) agents get the Terminal only, with no explanation.
3. **A path to controlling the whole orchestra** from the phone (tasks,
   factories, starting and stopping agents), with mocks.

This spec details **milestone 1** (asks 1 and 2, two pull requests) and lays
out later milestones for ask 3 at roadmap level. Each later milestone gets its
own spec when it starts.

### What the code does today (facts this builds on)

- The phone lists only tabs the user shared one by one ("Allow remote
  control" in the tab menu, the Remote chip in the title bar, or Settings >
  Remote > Agents on phone). The app publishes a `Snapshot` of shared tabs
  (`build_snapshot`, `crates/harness-app/src/workspace/remote.rs:500`); the
  server (`crates/remote`) serves `/api/agents`, `/api/events`, the
  conversation SSE, `/send`, `/send-screenshot`, voice and the terminal
  WebSocket. Nothing else about tasks or factories reaches the phone.
- A conversation needs three things, and an agent missing any one stays
  Terminal-only:
  1. **A transcript path the app accepts.** The agent's status shim reports
     `sessionFile`; `own_transcript` (`workspace/state/alerts.rs:822`) keeps
     it only if it sits under that kind's folders from `transcript_roots`
     (`alerts.rs:781`), which knows only Claude Code, Codex and pi. Per-tab
     records in `~/.openorchestra/remote/tabs/<session>.json` are read only
     for `claude-code` and `codex` (`apply_tab_record_in`, `remote.rs:610`).
     OpenCode is the exception: its plugin writes normalized entries to
     `~/.openorchestra/remote/opencode/<session>.jsonl` (`server.rs:653`).
  2. **A parser.** `TranscriptKind::from_agent_kind`
     (`crates/remote/src/conversation.rs:25`) maps only `codex`, `opencode`,
     `claude-code` and `pi`; `parse_entries` and `tool_result` branch on it.
  3. **The phone offering the switch.** `canOpenConversation`
     (`web/remote/src/lib/agents.ts`) shows the Conversation/Terminal tabs
     when `has_conversation` is true, or before the first transcript for
     kinds flagged `conversationWhilePending`.
- What each other agent leaves on disk (checked on this Mac, 2026-12-06):

| Agent | Transcript on disk | Tab-to-transcript link | Verdict |
|---|---|---|---|
| Grok | `~/.grok/sessions/<url-encoded cwd>/<session id>/updates.jsonl`, an ACP `session/update` stream (one JSON object per line) | The Grok shim already reports it: real record `remote/tabs/harness_main-hoy-en-pr_847.json` has `"sessionFile": ".../01a2126a-.../updates.jsonl"` | **Ready. Milestone 1.** |
| Muse | `~/.local/share/muse/sessions/YYYY/MM/DD/<id>/session.jsonl`, event-sourced frames (`run.started.prompt`, `assistant_message_committed.text`) | Shim writes `sessionFile: null`; the hook has `session_id` | Every local session is an echo test run (no login), so tool-call shapes are unknown. **Later, after capturing a real session.** |
| Kimi | `~/.kimi-code/sessions/` (empty here) | No hooks at all (`KimiRuntime` is terminal-only) | **Later.** Needs a link from tab to session first (for example `kimi acp`). |
| Antigravity | `~/.gemini/antigravity/conversations/<id>.db`, SQLite with protobuf blobs | Shim writes `sessionFile: null` | **Later, low priority.** Undocumented binary format. |
| Cursor (`cursor-agent`) | `~/.cursor/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`, `{role, message.content[]}` | Not an `AgentKind`, no hook wired | **Later.** Needs an adapter that reports the path. Guessing "newest file for this folder" is out: the phone must never be shown a file the Mac didn't tie to that tab (anti-goal in `docs/superpowers/specs/2026-11-16-remote-conversation-view-design.md`). |

Grok's `updates.jsonl` uses the Agent Client Protocol's `session/update`
shapes (`user_message_chunk`, `agent_message_chunk`, `agent_thought_chunk`,
`tool_call`, `tool_call_update`, `plan`) plus Grok's own `_x.ai/session/update`
extras (`hook_execution`, `turn_completed`, `retry_state`, `memory_dream_*`).
In the stored file each chunk is a whole message (no run of consecutive chunks
was found in a 2.6 MB session), and each `tool_call` has exactly two
`tool_call_update`s: one with `kind`, `title`, `rawInput`, `content` and one
with `status: "completed"`, `content` (`text` or `diff` items) and
`rawOutput`. Writing the reader against ACP, not "Grok", means any later agent
that records ACP (Kimi through `kimi acp` is the obvious one) reuses it.

## Behavior

### Milestone 1a: Grok in the conversation view

- A shared Grok tab offers **Conversation | Terminal** like a Claude Code tab.
  Before Grok's first hook fires it shows the waiting state (below); once the
  hook reports `updates.jsonl`, the conversation fills in and live-updates.
- Entries, oldest first:
  - `user_message_chunk` text: a user bubble.
  - `agent_message_chunk` text: an assistant message (Markdown).
  - `agent_thought_chunk` text: a collapsed "Thinking…" row.
  - `tool_call`: a tool row. Name: `_meta["x.ai/tool"].label` when present
    (for example "Run Command"), else `title`. Summary: from `rawInput`
    (`command`, `path`/`file_path`, `pattern`, `query`, `url`) through the
    existing `tool_summary` rules. Status: pending until a `tool_call_update`
    with `status` `completed` (ok) or `failed` (error).
  - `_x.ai/session/update` `retry_state` with `type: "failed"`: a notice row
    with its `message` (for example "API error (status 402 Payment Required):
    Grok Build usage balance exhausted"). This is how the phone learns a turn
    died.
  - Everything else (`hook_execution`, `turn_completed`, `plan`,
    `memory_dream_*`, unknown types) is skipped.
- Consecutive chunks of the same kind with nothing between them merge into one
  entry (ACP permits streaming deltas even though Grok writes whole messages).
- Tapping a tool row opens the existing tool sheet: **Executed** shows
  `rawInput.command` for `execute` tools; **Output** shows the text items of
  the final update's `content` joined, and for `diff` items the path followed
  by the new text. Truncation uses the existing caps.
- Two Grok tabs in one worktree each get their own conversation, as Claude
  Code and Codex do, through the per-tab records.
- Edge cases:
  - **Untrusted folder.** Grok runs project hooks only in a trusted folder
    (`grok.rs` header). Without trust no status and no transcript ever
    arrive; the tab stays in the waiting state and the copy (below) points
    to the Terminal. No change to trust handling.
  - **Older records** with `sessionFile: null` (seen in
    `harness_main-comic-chat_727.json`): treated as "no transcript yet".
  - **Long sessions.** The reader tails the last 8 MiB (`READ_CAP`); most of
    a Grok file is `hook_execution` noise, so very long sessions show only
    their recent part. Accepted.
  - **A path that is not `updates.jsonl`**, or not under a Grok sessions
    root, is refused like any other foreign path.

### Milestone 1b: polish pass

Each item names the cause. App text follows the house style (no em-dashes,
no Oxford commas).

1. **Factory and duplicate tabs read the same.** The phone's tab title is
   `terminal_label(kind)` (`remote.rs:539`), so a factory stage tab shows
   "Claude Code", not "Claude · spec" as on the desktop, and two Claude tabs
   in one worktree are identical cards. Use `terminal_tab_label` (the
   desktop's own label, `tab_look.rs:106`) for the snapshot title. Where two
   cards in one group still share a title, the phone adds " 2", " 3" in tab
   order.
2. **Header hides which tab this is.** `AgentHeader`'s `Where` shows
   `project · branch · <agent name>` and puts the title only in a tooltip
   (`components/agent/AgentHeader.tsx:63`). When the tab title differs from
   the agent name (a factory stage, a numbered duplicate), show the title in
   place of the agent name.
3. **Silent Terminal-only.** For a kind with no conversation support (Kimi,
   Muse, Antigravity, unknown kinds) the toolbar has no switch and no reason
   (`AgentToolbar.tsx`, `useViewChoice.ts`). Add a muted **Terminal only**
   label in the toolbar; tapping it opens a small sheet: "Kimi doesn't share
   its conversation with openOrchestra yet. Everything works in the
   terminal." (agent name filled in). Shells keep no label.
4. **The waiting copy is a dead end.** "Waiting for a transcript for this
   tab. You can use Terminal in the meantime." (`AgentView.tsx:143`) says
   "transcript" and offers no action. Replace it with "The conversation
   shows up after the agent's first reply." and an **Open Terminal** button.
5. **Emoji glyphs in the conversation.** Tool rows and thinking use emoji
   (📄 🔍 🌐 🤖 💭 ✎ ☑, `EntryRow.tsx:7`), which render differently per OS
   and clash with the lucide icons beside them (✓ ✗ spinner) and in dark
   mode. Use lucide icons, monochrome `text-muted-foreground`: FileText
   (read), Pencil (edit/write), SquareTerminal (bash, execute), Search
   (grep/glob/search), Globe (web), Bot (task/agent), ListChecks (todo),
   Brain (thinking), Wrench (anything else). Also map tool names Grok and
   Codex use (`run_terminal_command`, `read_file`, `search_replace`,
   `exec_command`, `apply_patch`) and ACP `kind`s (`execute`, `read`,
   `edit`, `search`, `fetch`, `think`).
6. **Accessible names.** `AgentIcon` labels the mark with the raw kind
   (`aria-label="claude-code"`, `AgentIcon.tsx:51`). Use `agentName(kind)`.
   Add `cursor-agent` and `cursor` to `AGENTS` in `lib/agents.ts` (names
   "Cursor") so they have a display name; the icons already exist.
7. **Nothing shows that an agent needs you when you're elsewhere.** Set the
   document title to `(N) openOrchestra` when N shared agents are waiting,
   and call `navigator.setAppBadge(N)` / `clearAppBadge()` where the API
   exists, ignoring any error (iOS needs notification permission and simply
   won't badge; that is fine).
8. **Three ways to say "share".** The empty list says "click Remote at the
   top of a tab", the tablet says "Tabs you mark for Remote", the docs say
   "Allow remote control". Use one sentence everywhere: "On your Mac, click
   Remote in a tab's title bar, or right-click the tab and choose Allow
   remote control." (`AgentList.tsx`, `NoSelection.tsx`).
9. **Tablet shortcut picks only the first waiting agent.** `NoSelection`
   names one. With two or more waiting, say "2 agents need you" and list
   each as a button.

Out of the polish pass: visual restyling beyond the items above, new
settings and server API changes other than the snapshot title. Small fixes
found while taking the before/after screenshots may ride along if the PR body
lists each with its before/after.

### Text mocks (phone, 390 px)

Current list (two Claude tabs in a factory task):

```
openOrchestra Remote                     ◐
mac.lan
-----------------------------------------
SANDBOX · POLISH-WEB                    3
 ✳ Claude Code            WAITING  2m
 ✳ Claude Code            RUNNING  5m
                         run_terminal...
 ◇ Grok                   RUNNING  1m
```

Milestone 1:

```
(1) openOrchestra                [tab title]
openOrchestra Remote                     ◐
mac.lan
-----------------------------------------
SANDBOX · POLISH-WEB                    3
 ✳ Claude · spec          WAITING  2m
 ✳ Claude Code            RUNNING  5m
 ✕ Grok                   RUNNING  1m
                              Run Command
```

Agent view, Grok, milestone 1:

```
‹  sandbox · polish-web · Grok    RUNNING
[Conversation] Terminal
-----------------------------------------
                      ┌─────────────────┐
                      │ fix the failing │
                      │ test            │
                      └─────────────────┘
 🧠 Thinking… The test expects a sorted…
 ✓ ▣  git status
 ✓ ✎  src/lib/sort.ts
 The test compared unsorted keys. I sorted
 them in `sortAgents` and it passes now.
-----------------------------------------
 ••• Working…  Run Command
[ Message Grok                   ] (mic)(➤)
```

Agent view, Kimi, milestone 1:

```
‹  sandbox · polish-web · Kimi    RUNNING
A− 14 A+                    Terminal only ⓘ
-----------------------------------------
 (live terminal)
```

Visual mocks of milestone 1 and of the roadmap milestones are published as a
private artifact; its link is in this stage's result, not here.

## Approach

### PR 1: Grok conversation (Rust and a little TS)

- `crates/remote/src/conversation.rs`
  - Add `TranscriptKind::Acp`; `from_agent_kind("grok")` returns it.
  - `acp_entries(records, cwd)`: unwrap `params.update` from each line
    (`method` `session/update` or `_x.ai/session/update`), map per Behavior.
    Entry `id`: `params._meta.eventId` when present, else the line index.
    Entry `at`: `timestamp_us` as RFC 3339. Tool status comes from the latest
    `tool_call_update` with a `status` for that `toolCallId`.
  - `tool_result` branch for `Acp`: the last `tool_call_update` for the id
    that has a `status`; text from its `content`; `input` from
    `rawInput.command` (on the call or any update) for `execute`.
  - Extend `tool_summary` with the ACP `rawInput` keys if the existing rules
    miss them (`path` is already handled for read/edit names only).
- `crates/harness-app/src/workspace/state/alerts.rs`: `transcript_roots`
  gets `AgentKind::Grok => ("GROK_HOME", "sessions", &[".grok", "sessions"])`.
  `own_transcript_in` additionally requires, for Grok, the file name
  `updates.jsonl`.
- `crates/harness-app/src/workspace/remote.rs`: `apply_tab_record_in`
  accepts `"grok"` too (the Grok shim already writes per-tab records through
  `recordTab`). No shim change: `grok-status.mjs` already reports
  `transcript_path`.
- `web/remote/src/lib/agents.ts`: `grok: { name: "Grok",
  conversationWhilePending: true }`.
- `docs/remote-control.md`: the supported list becomes "Claude Code, Codex,
  OpenCode 2.x, pi and Grok".
- Tests: a fixture `crates/remote/tests/fixtures/grok-updates.jsonl` (or
  inline) trimmed from a real session with a user chunk, thought, message,
  one `execute` tool (two updates), one `edit` tool with a `diff` item, a
  `hook_execution` line and a `retry_state` failure. Unit tests for entries,
  merge of consecutive chunks, tool status pending→ok/error, `tool_result`
  input/output, and `own_transcript_in` for Grok (accepts
  `<root>/<enc>/<id>/updates.jsonl`, refuses `chat_history.jsonl` and paths
  outside the root, honors `GROK_HOME`). A `remote.rs` test that a Grok tab
  record yields its transcript.

### PR 2: polish pass (mostly TS)

- `crates/harness-app/src/workspace/remote.rs` `build_snapshot`: title from
  `terminal_tab_label(kind, stored title)` (the `MarkSource` tabs tuple
  already carries the stored title).
- `web/remote/src`: `lib/agents.ts` (names, a `hasConversationSupport(kind)`
  helper, duplicate numbering helper), `components/AgentCard.tsx`,
  `components/AgentList.tsx`, `components/agent/AgentHeader.tsx`,
  `components/agent/AgentToolbar.tsx` (Terminal only label and its sheet),
  `components/AgentView.tsx` (waiting copy and button),
  `components/EntryRow.tsx` (icons), `components/AgentIcon.tsx`,
  `components/NoSelection.tsx`, and a small `hooks/useAttentionBadge.ts`
  used from `App.tsx`'s `Main`.
- Tests next to each (vitest, Testing Library): titles and numbering,
  Terminal only label shows for kimi and not for claude-code or a shell,
  waiting copy and button switches view, icon map (no emoji left in
  `EntryRow`), `aria-label` uses names, document title and badge calls with
  a stubbed `navigator`, NoSelection with 0, 1 and 2 waiting.

### Later milestones (roadmap, each its own spec)

The order follows the app's Tasks-first model: tasks are the unit, factories
run on tasks, Projects is legacy.

- **M2: Task-first remote (read-only orchestra view).** The snapshot carries
  each tab's task (id, name, member role: coordinator, factory stage,
  worker). The phone groups by task name (plain worktrees stay grouped by
  project · worktree, below the tasks). A **Share task** action on the Mac
  (task context menu and Settings > Remote) shares every terminal tab in the
  task, including ones opened later, until turned off. `remote.json` gains a
  task-level mark next to the tab marks; ids stay opaque and resolve only
  through current marks. A task header on the phone shows its agents and
  their states at a glance.
- **M3: Factories on the phone.** For a shared task with a factory run: the
  stage list with each stage's state, the current stage's agent one tap away,
  and the run's `ask` questions and approval gates answerable from the phone
  (full devices only; Watch only devices see them read-only).
- **M4: Start and stop agents.** In a shared task: start a new agent tab
  (pick a kind, optional first message), stop or restart a stopped one.
  Needs a new per-device permission, off by default, and a confirmation on
  the phone. Lifts the 2026-11-16 non-goal "starting/stopping/creating
  agents or tabs from the phone".
- **M5: Notifications.** Web Push when an agent waits, a factory asks, or a
  run finishes. Leaves the LAN through Apple's or Google's push service, so
  opt-in per device with a content-free payload.
- **Agent coverage track (parallel, small PRs).** Muse (after recording a
  real session with tools), Cursor (adapter plus hook that reports the
  transcript, Claude-like JSONL reader), Kimi (through `kimi acp` reusing the
  ACP reader), Antigravity (only if its store gets documented). Plus a
  documented **export contract**: generalize the OpenCode export folder to
  `remote/exports/<session>.jsonl` holding normalized `Entry` lines, so a
  configurable agent's own hook or plugin can feed the conversation view
  without a parser in openOrchestra.

Roadmap text mocks:

```
M2 task-first list                 M3 factory on a task
-----------------------------      -----------------------------
TASKS                              ‹ Polish web          RUNNING
 Polish web          ● 1 waits     Factory run 1796602191
   ✳ Claude · spec   WAITING        ✓ triage    ✓ spec
   ✳ Coordinator     IDLE           ● plan      ○ implement
 Fix login           ● running      ○ review
   ✕ Grok            RUNNING       -----------------------------
PROJECTS                           The plan stage asks:
 sandbox · main                    "Split into two PRs?"
   ▣ Shell                          [ Yes ] [ No ] [ Reply… ]
```

```
M4 start an agent (sheet)          M5 notification
-----------------------------      -----------------------------
New agent in Polish web            openOrchestra
 ✳ Claude Code      ✕ Grok         An agent needs you
 ▢ Codex            π pi           (no task or message text)
First message (optional)
[                          ]
            [ Start agent ]
```

## Decisions

- **D1. Milestone 1 adds Grok only to the conversation view** (assumption).
  It is the one agent whose transcript is both readable and already tied to
  its tab. Muse, Kimi, Antigravity and Cursor are on the coverage track with
  the reason each is blocked.
- **D2. The Grok reader is a generic ACP reader** (assumption), so future
  ACP-recording agents reuse it.
- **D3. Agents without a readable transcript stay Terminal-only and say so**
  (assumption; open question Q1). No chat built from the terminal screen.
- **D4. Only `updates.jsonl` is accepted for Grok** (assumption). It is the
  file Grok's hook reports and Grok's documented authoritative log;
  `chat_history.jsonl` is the model's input and wraps prompts in
  `<user_query>` markup.
- **D5. Milestone 1 is two PRs**: Grok conversation, then polish (assumption;
  the plan stage may reorder). They touch different files except
  `lib/agents.ts` and `remote.rs`.
- **D6. The phone title comes from the desktop's own tab label**
  (`terminal_tab_label`) rather than a new field (assumption).
- **D7. Attention badge is best-effort** (assumption): document title always;
  app badge only where the browser allows without a prompt. No notification
  permission prompt in milestone 1.
- **D8. Roadmap order is M2 task-first read-only, M3 factories, M4
  start/stop, M5 push** (assumption; open questions Q2 to Q4). Each needs its
  own spec.
- **D9. Mocks follow the diff-viewer precedent**: text mocks here, visual
  mocks in a private artifact linked from the stage result.

## Validation

Milestone 1a (Grok):

- [ ] A shared Grok tab in a trusted folder shows Conversation | Terminal;
      after one prompt the conversation shows the user message, thinking,
      tool rows and the reply, and new turns appear live.
- [ ] Tool rows go from spinner to ✓ when Grok's update says `completed`;
      tapping one shows Executed (for commands) and Output.
- [ ] A `retry_state` failure shows as a notice row.
- [ ] Two Grok tabs in one worktree each show their own conversation.
- [ ] A Grok tab before its first hook (or in an untrusted folder) shows the
      waiting state, not an error.
- [ ] `own_transcript_in` refuses a Grok path that is not `updates.jsonl` or
      not under `GROK_HOME/sessions` / `~/.grok/sessions`; tests cover it.
- [ ] Parser unit tests from a fixture trimmed from a real `updates.jsonl`
      pass; `cargo test -p oo-remote` passes; `harness-app` tests for
      `remote.rs` and `alerts.rs` pass when built from `crates/harness-app`.
- [ ] Claude Code, Codex, OpenCode, pi and shell conversations behave as
      before (existing tests unchanged and green).
- [ ] `docs/remote-control.md` lists Grok.

Milestone 1b (polish):

- [ ] Each of the nine items is visible in before/after screenshots at 390 px
      wide (phone) and 1024 px (tablet), light and dark, attached to the PR.
- [ ] A factory stage tab reads "Claude · spec" (or its stage) on the phone;
      duplicate titles in one group are numbered.
- [ ] A Kimi, Muse or Antigravity tab shows "Terminal only" with its sheet; a
      Claude Code tab and a shell do not.
- [ ] No emoji remain in `EntryRow.tsx`; Grok and Codex tool names get icons.
- [ ] Screen reader names for agent marks are display names.
- [ ] With 2 agents waiting the page title is "(2) openOrchestra" and drops
      the prefix when none wait; badge calls are guarded.
- [ ] New and changed app text has no em-dashes or Oxford commas.
- [ ] `pnpm build` (biome, tsc, vite) and `pnpm test` pass in `web/remote`.

Both PRs:

- [ ] A `CHANGELOG.md` Unreleased line per user-visible change.
- [ ] Manual check on a real phone against the checklist in
      `docs/superpowers/plans/2026-11-16-oo-remote-manual-checklist.md`
      (pairing, list, conversation, terminal, reply) still passes.
