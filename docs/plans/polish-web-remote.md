# Plan: polish the phone remote and add Grok to the conversation view

Spec: [`docs/specs/polish-web-remote.md`](../specs/polish-web-remote.md)
(approved: Terminal only label and sheet for agents without a transcript;
task-first remote with Share task as the next milestone; M3 factories, M4
start/stop behind a per-device permission, M5 opt-in Web Push).

This plan covers **milestone 1** only, as the spec's two pull requests in the
spec's order: Grok conversation first, then the polish pass. Grok goes first
so the polish pass writes its "Terminal only" check and its icon map against
the final agent table, with Grok already supported. Each item is one sitting
for a reviewer and leaves the app working on its own. Milestones M2 to M5 and
the agent coverage track (Muse, Cursor, Kimi, Antigravity, the export
contract) are out of scope here: each gets its own spec and plan when it
starts.

## Rules for every item

- Add a `CHANGELOG.md` Unreleased line for each user-visible change.
- App text has no em-dashes and no Oxford commas.
- Rust: run `cargo test -p oo-remote` and `cargo clippy -p oo-remote`, then
  build, clippy and test **from `crates/harness-app`** (the root workspace
  build skips that crate, so a green root build proves nothing). Do not run
  `cargo fmt` on harness-app: the crate is not fmt-clean. `oo-remote` and
  `harness-app` are only checkable on Windows in CI, so keep paths portable
  (no hard-coded `/`, use `Path::join`).
- Web: `pnpm build` (biome, tsc, vite) and `pnpm test` pass in `web/remote`.
- `crates/remote/build.rs` embeds `web/remote/dist` when it exists, and
  `dist` is not committed. To see web changes through the app, run
  `pnpm build` in `web/remote` before building `oo-remote` / `harness-app`.
- Visual checks run in an isolated scratch app (its own .app, `HOME` and a
  short `TMUX_TMPDIR`, `TMUX` unset), never the user's running Dev app, with
  a browser paired to the scratch app's remote server. There is no mock mode
  in `web/remote`: do not add one to the repo. A throwaway stub server in a
  scratch folder is fine for states that are hard to reach (two agents
  waiting, a Kimi tab).
- Manual checks that need a real phone, a logged-in Grok or a trusted Grok
  folder: the PR body lists each one as **done** or **not done** with the
  reason. Do not mark one done without having done it.

## Items

### 1. Grok in the conversation view (spec milestone 1a)

**Goal.** A shared Grok tab offers Conversation | Terminal like a Claude Code
tab. Its conversation is read from the `updates.jsonl` the Grok shim
already reports, by a generic ACP (Agent Client Protocol `session/update`)
reader that later ACP agents can reuse.

**Work.**

- `crates/remote/src/conversation.rs`
  - `TranscriptKind::Acp`; `from_agent_kind("grok")` returns it. Grep every
    `match` on `TranscriptKind` in `crates/remote/src` (`parse_entries`,
    `tool_result`, the server's callers) and add the arm.
  - `acp_entries(text, cwd)`: for each line, unwrap `params.update` when
    `method` is `session/update` or `_x.ai/session/update`, and map by
    `sessionUpdate`:
    - `user_message_chunk` → `User`; `agent_message_chunk` → `Assistant`;
      `agent_thought_chunk` → `Thinking` (text from `content.text`).
    - `tool_call` → `Tool`. Name: `_meta["x.ai/tool"].label` when present,
      else `title`. Summary: `tool_summary` over `rawInput` (from the call
      or any of its updates). Status: `Pending` until the latest
      `tool_call_update` for that `toolCallId` with a `status` says
      `completed` (`Ok`) or `failed` (`Error`).
    - `_x.ai/session/update` with `retry_state` and `type: "failed"` →
      `Notice` with its `message`.
    - Everything else (`hook_execution`, `turn_completed`, `plan`,
      `memory_dream_*`, unknown) is skipped.
    - Consecutive chunks of the same kind with nothing between them merge
      into one entry.
    - Entry `id`: `params._meta.eventId` when present, else the line index.
      Entry `at`: `timestamp_us` as RFC 3339.
  - **Icon key for the polish pass.** The phone picks a tool's glyph from
    `ToolLine.name`, and a Grok label like "Run Command" can't be mapped
    reliably by name. So `ToolLine` gains an optional
    `kind: Option<String>` (`#[serde(default, skip_serializing_if =
    "Option::is_none")]`), set to the ACP `kind` (`execute`, `read`,
    `edit`, `search`, `fetch`, `think`, …) for ACP tools and `None` for
    every other reader. Mirror it in `web/remote/src/lib/conversation.ts`
    (`tool.kind?: string`). Nothing reads it yet; item 2 does. Existing
    readers and their JSON output stay byte-for-byte the same.
  - `tool_result` for `Acp`: the last `tool_call_update` for the id that has
    a `status`. Output is the `text` items of its `content` joined; a `diff`
    item adds its `path` then its `newText`. `input` is `rawInput.command`
    for `execute` tools. The existing caps apply.
  - `tool_summary`: add the ACP `rawInput` keys the existing rules miss
    (`path` / `file_path` for any tool, `command`, `pattern`, `query`,
    `url`), without changing what existing names produce.
- `crates/remote/tests/fixtures/grok-updates.jsonl` (new): trimmed from a
  real session. It holds a user chunk, a thought, a message, one `execute`
  tool with both updates, one `edit` tool with a `diff` item, one
  `hook_execution` line and a `retry_state` failure. **Scrub it**: replace
  home paths and the URL-encoded cwd with `/home/user/project`, and replace
  prompt and reply text with neutral text.
- `crates/harness-app/src/workspace/state/alerts.rs`
  - `transcript_roots`: `AgentKind::Grok => ("GROK_HOME", "sessions",
    &[".grok", "sessions"])`.
  - `own_transcript_in`: for Grok, also require the file name
    `updates.jsonl` (so `chat_history.jsonl` and anything else is refused).
- `crates/harness-app/src/workspace/remote.rs`: `apply_tab_record_in`
  accepts `"grok"` next to `"claude-code"` and `"codex"`. The record's
  `sessionFile` already goes through `own_transcript_in`, and
  `grok-status.mjs` already calls `recordTab` and reports
  `transcript_path`, so the shim does not change. A record with
  `sessionFile: null` means "no transcript yet".
- `web/remote/src/lib/agents.ts`: `grok: { name: "Grok",
  conversationWhilePending: true }`.
- `docs/remote-control.md`: the supported list reads "Claude Code, Codex,
  OpenCode 2.x, pi and Grok".

**Done when.**

- Tests (automated):
  - `oo-remote` unit tests on the fixture: entry order and kinds; thinking
    and assistant text; tool name from the label; summary from `rawInput`;
    status pending, then ok on `completed` and error on `failed`;
    `retry_state` failure as a notice; `hook_execution` and the other
    skipped types absent; consecutive chunks merged; `ToolLine.kind` set
    for ACP and absent for Claude Code, Codex, OpenCode and pi output.
  - `tool_result` for an `execute` tool (input and output) and an `edit`
    tool with a `diff` item (path and new text), capped like the others.
  - `alerts.rs`: `own_transcript_in` for Grok accepts
    `<root>/<enc cwd>/<id>/updates.jsonl` under `~/.grok/sessions` and
    under `GROK_HOME/sessions`, and refuses `chat_history.jsonl`, a path
    outside both roots and a path with `..`.
  - `remote.rs`: a Grok tab record with a valid `sessionFile` sets the
    tab's transcript; one with `sessionFile: null` leaves it unset; two
    Grok tabs in one worktree each get their own record's transcript.
  - Every existing `oo-remote`, `remote.rs` and `alerts.rs` test passes
    unchanged; `pnpm test` passes.
- Manual (PR body says done or not done):
  - A shared Grok tab in a trusted folder shows Conversation | Terminal.
    After one prompt it shows the user message, thinking, tool rows and the
    reply, and a new turn appears live.
  - Tool rows go from spinner to ✓; tapping one shows Executed (for a
    command) and Output.
  - Before the first hook, and in an untrusted folder, the tab shows the
    waiting state, not an error.
  - Claude Code, Codex, OpenCode, pi and shell tabs behave as before.
  - The real-phone checklist in
    `docs/superpowers/plans/2026-11-16-oo-remote-manual-checklist.md`
    (pairing, list, conversation, terminal, reply) still passes.
- `docs/remote-control.md` lists Grok; changelog line; Rust and web checks
  from the rules pass.

**Files.** `crates/remote/src/conversation.rs`,
`crates/remote/src/server.rs` (only if it matches on `TranscriptKind`),
`crates/remote/tests/fixtures/grok-updates.jsonl` (new),
`crates/harness-app/src/workspace/state/alerts.rs`,
`crates/harness-app/src/workspace/remote.rs`,
`web/remote/src/lib/agents.ts`, `web/remote/src/lib/conversation.ts`,
`docs/remote-control.md`, `CHANGELOG.md`.

### 2. Polish pass on the phone remote (spec milestone 1b)

**Goal.** The nine polish items from the spec: tab titles that tell tabs
apart, a header that names the tab, an explained Terminal only state, a
useful waiting state, monochrome lucide icons in the conversation, display
names for screen readers, an attention count in the page title and app
badge, one sentence for "share", and a tablet shortcut that lists every
waiting agent.

**Work.**

1. **Titles.** `build_snapshot` (`crates/harness-app/src/workspace/remote.rs`)
   sets `title` from `terminal_tab_label(kind, stored title)` using the
   middle element of the `MarkSource` tabs tuple (the tab's stored title,
   already filled from live panes and from saved panes). A factory stage
   tab then reads "Claude · spec". On the phone, a helper in
   `lib/agents.ts` numbers duplicate titles within one group in tab order
   ("Claude Code", "Claude Code 2", …), used by `AgentList` / `AgentCard`.
2. **Header.** `AgentHeader`'s `Where` shows the (numbered) tab title in
   place of the agent name when they differ; it stays the agent name
   otherwise.
3. **Terminal only.** `lib/agents.ts` gets `hasConversationSupport(kind)`
   (true for `claude-code`, `codex`, `opencode`, `pi`, `grok`). For any
   other agent kind, `AgentToolbar` shows a muted **Terminal only** label
   with an info mark; tapping it opens a small sheet: "<Agent name> doesn't
   share its conversation with openOrchestra yet. Everything works in the
   terminal." Shell tabs show no label.
4. **Waiting copy.** `AgentView` replaces "Waiting for a transcript for this
   tab. You can use Terminal in the meantime." with "The conversation shows
   up after the agent's first reply." and an **Open Terminal** button that
   switches the view. Update the assertion in `ConversationView.test.tsx`.
5. **Icons.** `EntryRow` drops the emoji `GLYPHS` (and the 💭 thinking
   glyph) for lucide icons in `text-muted-foreground`: FileText (read),
   Pencil (edit, write, multiedit, notebookedit), SquareTerminal (bash,
   `$`, execute), Search (grep, glob, search), Globe (webfetch, websearch,
   fetch), Bot (task, agent), ListChecks (todowrite), Brain (thinking,
   think), Wrench (anything else). It looks up `tool.kind` first (item 1),
   then the lowercased name, and also maps `run_terminal_command`,
   `read_file`, `search_replace`, `exec_command` and `apply_patch`.
6. **Accessible names.** `AgentIcon`'s `aria-label` uses `agentName(kind)`.
   `AGENTS` gains `cursor-agent` and `cursor` (name "Cursor").
7. **Attention badge.** New `hooks/useAttentionBadge.ts`, used from
   `App.tsx`'s `Main`: with N shared agents waiting, the document title is
   `(N) openOrchestra`, and plain `openOrchestra` at 0. It calls
   `navigator.setAppBadge(N)` / `clearAppBadge()` only when they exist and
   swallows any rejection. It never asks for notification permission.
8. **One "share" sentence.** `AgentList`'s empty state and `NoSelection` both
   say "On your Mac, click Remote in a tab's title bar, or right-click the
   tab and choose Allow remote control."
9. **Tablet shortcut.** `NoSelection` with one waiting agent keeps today's
   single shortcut. With two or more it says "N agents need you" and lists
   each as a button that opens that agent.

Small fixes found while taking screenshots may ride along if the PR body
lists each with its before and after. No other visual restyling, no new
settings and no server API change beyond the snapshot title.

**Done when.**

- Tests (automated, vitest and Testing Library next to each file, plus one
  Rust test):
  - `build_snapshot` gives a factory stage tab its stage title ("Claude ·
    spec") and a plain agent tab its agent label.
  - Duplicate titles in one group are numbered in tab order; titles in
    different groups are not.
  - The header shows the tab title when it differs from the agent name.
  - Terminal only shows for `kimi`, `muse` and `antigravity` (and opens its
    sheet with the agent's name), and not for `claude-code`, `grok` or a
    shell.
  - The waiting state shows the new copy, and Open Terminal switches to the
    terminal.
  - No emoji left in `EntryRow.tsx`; Grok (by `kind`) and Codex tool names
    get the right icons; an unknown tool gets Wrench.
  - `AgentIcon`'s `aria-label` is the display name ("Claude Code", "Cursor").
  - With 2 waiting the title is "(2) openOrchestra"; at 0 the prefix goes;
    badge calls happen only when the API exists, with a stubbed `navigator`,
    and a rejected call does not throw.
  - `NoSelection` with 0, 1 and 2 waiting agents.
  - `pnpm build` and `pnpm test` pass; harness-app build, clippy and tests
    pass from `crates/harness-app`.
- Screenshots: before and after for each of the nine items at 390 px
  (phone) and 1024 px (tablet), light and dark, attached to the PR.
- Manual (PR body says done or not done): the real-phone checklist in
  `docs/superpowers/plans/2026-11-16-oo-remote-manual-checklist.md`
  (pairing, list, conversation, terminal, reply) still passes.
- New and changed app text has no em-dashes or Oxford commas; changelog
  lines.

**Files.** `crates/harness-app/src/workspace/remote.rs`,
`web/remote/src/lib/agents.ts`, `web/remote/src/components/AgentCard.tsx`,
`web/remote/src/components/AgentList.tsx`,
`web/remote/src/components/agent/AgentHeader.tsx`,
`web/remote/src/components/agent/AgentToolbar.tsx`,
`web/remote/src/components/AgentView.tsx`,
`web/remote/src/components/EntryRow.tsx`,
`web/remote/src/components/AgentIcon.tsx`,
`web/remote/src/components/NoSelection.tsx`,
`web/remote/src/hooks/useAttentionBadge.ts` (new), `web/remote/src/App.tsx`,
`web/remote/src/components/ConversationView.test.tsx` and the tests next to
each file, `CHANGELOG.md`.

## Coverage

| Requirement (spec) | Items |
| --- | --- |
| 1a: a shared Grok tab offers Conversation and Terminal, waiting state before the first hook, then live updates | 1 |
| 1a: user chunk as a user bubble, agent chunk as Markdown, thought as a collapsed Thinking row | 1 |
| 1a: tool row name from the `x.ai/tool` label else title, summary from `rawInput`, status from the latest update | 1 |
| 1a: `retry_state` failure as a notice row | 1 |
| 1a: `hook_execution`, `turn_completed`, `plan`, `memory_dream_*` and unknown types skipped | 1 |
| 1a: consecutive chunks of one kind merge | 1 |
| 1a: tool sheet Executed (command) and Output (text items, diff path and new text), existing caps | 1 |
| 1a: two Grok tabs in one worktree each get their own conversation | 1 |
| 1a edge: untrusted folder stays in the waiting state, no trust change | 1 |
| 1a edge: older records with `sessionFile: null` mean no transcript yet | 1 |
| 1a edge: long sessions tail the last 8 MiB | 1 |
| 1a edge: a path that is not `updates.jsonl` or not under a Grok root is refused | 1 |
| 1b-1: snapshot title from `terminal_tab_label`; duplicates numbered per group | 2 |
| 1b-2: header shows the tab title when it differs from the agent name | 2 |
| 1b-3: Terminal only label and sheet for kinds without support; shells get none | 2 |
| 1b-4: new waiting copy and an Open Terminal button | 2 |
| 1b-5: lucide icons in place of emoji, Grok and Codex names and ACP kinds mapped | 1, 2 |
| 1b-6: `aria-label` uses display names; Cursor names added | 2 |
| 1b-7: `(N) openOrchestra` title and guarded app badge | 2 |
| 1b-8: one "share" sentence in the list and on the tablet | 2 |
| 1b-9: tablet lists every waiting agent when two or more wait | 2 |
| 1b scope: no restyling, settings or API changes beyond the title; ride-along fixes listed in the PR | 2 |
| D1: Grok is the only agent added to the conversation view in milestone 1 | 1 |
| D2: the Grok reader is a generic ACP reader | 1 |
| D3: agents without a readable transcript stay Terminal only and say so | 2 |
| D4: only `updates.jsonl` under `GROK_HOME/sessions` or `~/.grok/sessions` is accepted | 1 |
| D5: milestone 1 is two PRs, Grok then polish | 1, 2 |
| D6: phone title from the desktop's `terminal_tab_label` | 2 |
| D7: attention badge is best effort, no permission prompt | 2 |
| D8: roadmap M2 task-first read-only with Share task (out of scope here, own spec later) | [] |
| D8: roadmap M3 factories on the phone (out of scope here, own spec later) | [] |
| D8: roadmap M4 start and stop agents behind a per-device permission (out of scope here, own spec later) | [] |
| D8: roadmap M5 opt-in Web Push with a content-free payload (out of scope here, own spec later) | [] |
| Roadmap: agent coverage track for Muse, Cursor, Kimi, Antigravity and the export contract (out of scope here, own spec later) | [] |
| D9: text mocks in the spec, visual mocks in the private artifact | 1, 2 |
| Validation 1a: Grok tab shows the conversation live after one prompt | 1 |
| Validation 1a: tool rows spinner to ✓, sheet shows Executed and Output | 1 |
| Validation 1a: `retry_state` failure as a notice | 1 |
| Validation 1a: two Grok tabs, two conversations | 1 |
| Validation 1a: waiting state before the first hook or untrusted | 1 |
| Validation 1a: `own_transcript_in` refusals tested | 1 |
| Validation 1a: fixture parser tests, `oo-remote`, `remote.rs` and `alerts.rs` tests pass | 1 |
| Validation 1a: other agents' conversations unchanged | 1 |
| Validation 1a: `docs/remote-control.md` lists Grok | 1 |
| Validation 1b: before and after screenshots at 390 px and 1024 px, light and dark | 2 |
| Validation 1b: factory stage tab reads "Claude · spec", duplicates numbered | 2 |
| Validation 1b: Terminal only for Kimi, Muse, Antigravity, not Claude Code or a shell | 2 |
| Validation 1b: no emoji in `EntryRow.tsx`, Grok and Codex tool icons | 2 |
| Validation 1b: screen reader names are display names | 2 |
| Validation 1b: "(2) openOrchestra" with two waiting, guarded badge calls | 2 |
| Validation 1b: app text style | 1, 2 |
| Validation 1b: `pnpm build` and `pnpm test` pass | 2 |
| Validation both: changelog line per user-visible change | 1, 2 |
| Validation both: real-phone manual checklist still passes | 1, 2 |
