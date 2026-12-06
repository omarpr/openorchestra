# Rail counters: always there, and on every rail icon that has one

Linear: [OO-9](https://linear.app/minmaxing/issue/OO-9/check-counters-on-the-side-bars)

## Problem

The requester: "On some scenarios the side bars counters aren't showing up.
Can you check it out? For instance, the ports one only shows when you are in
the ports page, they should be always visible. Same with the projects, if
there are projects agents there should be a badge. Do a polish in all of
them."

Every counter is drawn in `crates/harness-app/src/workspace/ui/rail.rs`:
`render_left_rail` (Tasks, Factories, Projects, Archived) and
`render_tool_rail` (Files, Git, Review, Ports, Environment, Devices). Today:

1. **Ports shows a count only while the Ports tab is open.** This was a
   deliberate choice. The Ports design
   (`docs/superpowers/specs/2026-11-18-ports-panel-design.md`) samples
   "every ~3 s, only while the Ports tab is visible". Three gates enforce it:
   - `ports_task_count` (`ui/ports_panel.rs`) returns 0 unless
     `ports_visible()` and the sample is current.
   - The poll loop in `workspace/construct.rs` (the "Listening ports" loop)
     skips the tick unless `ports_wanted()`. That covers the Ports tab or a
     blank browser tab.
   - `finish_ports_scan` runs a queued refresh only if `ports_wanted()`.

   One sample runs `lsof` for listeners, `ps`, `tmux list-panes` and one
   `lsof -d cwd`. It runs `docker context inspect` and `docker ps` only when
   a container engine is listening and its endpoint is local. Each command
   has a 2 s bound and the sample has a 6 s deadline (`ports.rs`). The
   original design measured `lsof` at about 60 ms.
2. **Projects has no badge.** The left rail draws every section except Tasks
   and Factories as `(title, None)`. The Projects list
   (`ui/sidebar/projects.rs`) shows each project's main checkout and its
   plain (task-less) worktrees, each with its agent from
   `agent_look(path)`. The counts exist but nothing adds them up for the
   rail.
3. **Bug: Git shows 0 for a plain worktree.** In `selection_dirty_count`
   (`ui/tool_panel.rs`), the `Selection::Worktree` arm searches only
   `data.tasks[].members`. A plain worktree lives in
   `data.repos[].worktrees`, which has its own `dirty`, so it never matches.
4. **Factories counts only runs that need you.** `factory_summary`
   (`factory_board.rs`) already counts running runs for the panel's second
   line, but the rail drops that count. Tasks shows working when nothing
   needs you, and Factories does not.

## Behavior

### Ports (tools rail)

- The Ports icon shows the number of listening ports in the selected task,
  checkout or worktree. This is the same number as the Ports tab's
  **THIS TASK** list. It shows whenever the tools rail is drawn, whether the
  Ports tab is open, the tools panel is folded or another tool is open.
- Same color (green), tooltip (`Ports · N listening`) and 99+ cap as today.
- Changing the selection updates the count on the next redraw from the
  current sample. It does not wait for a new scan.
- **No current sample:** before the first scan lands, or when the newest
  sample is older than `STALE_AFTER` (10 s) because scans time out, the icon
  shows no badge and its tooltip is just `Ports`. It never shows an old
  number as if it were current.
- **Nothing selected** (`Selection::Main("")`): no badge.
- While a center page (the Factory view or the Workflows page) covers the
  center, the tools rail is not drawn, as today. Sampling pauses then unless
  a blank browser tab is on screen. When the page closes, the next poll
  tick (within one 3 s interval) starts a scan, and the badge returns when
  that scan lands. On macOS and Linux a scan that succeeds lands within the
  6 s scan deadline, so about 9 s after the page closes. A scan that fails
  or times out leaves no badge until a later one succeeds. Windows scans
  read the listener table in process and have no overall deadline, so no
  fixed bound is set there. If the last sample is still under 10 s old when
  the page closes, the badge shows at once from it.

### Projects (left rail)

- The Projects icon gets a badge when an agent in a project's main checkout
  or plain worktree is working or needs you. A plain worktree is one with
  `task_id.is_none()`, the rows the Projects list shows (`project_rows`).
  Task worktrees are not counted: they are listed and counted under Tasks.
- Each checkout or worktree counts once by its `agent_look`. It counts as
  needs you when `look.needs_you()`, and as working when it is
  `Look::Working(_)`.
- The tone rule is the same as Tasks (`tasks_badge`). If any need you, the
  badge shows that number in amber. Otherwise it shows the number working in
  the accent color. With neither, there is no badge.
- The tooltip uses `rail_tip`: `Projects · 1 needs you, 2 working`. The
  existing "showing <name>" suffix is still added when the marker dot shows.
- A collapsed project in the panel still counts. Archived projects are not
  in `data.repos` and do not count.
- **Polish in the Projects panel:** a collapsed project's header shows the
  same small badge text that a folded Tasks card shows (`fold_badge_text`,
  for example `1 needs you` or `2 working`), counted over that project's
  main checkout and plain worktrees. The same amber/accent outline chip
  style is used. An expanded project shows no chip, since each row already
  shows its agent.

### Factories (left rail)

- The badge follows the Tasks rule. Runs that need you show in amber.
  Otherwise, runs working show in the accent color. With neither, there is
  no badge.
- "Working" means the `running` count `factory_summary` already computes:
  runs in `RunState::Running`, not on an archived task, not held through an
  idea. Runs waiting out a usage limit, queued or failed are not counted.
- The tooltip is `rail_tip("Factories", running, needs_you)`, for example
  `Factories · 1 needs you, 2 working`.

### Git (tools rail): plain worktree fix

- With a plain worktree selected (Projects list), Git shows that worktree's
  changed-file count, as it does for a main checkout or a task member.
- Lookup order for `Selection::Worktree(id)`: a task member with that
  `worktree_id` first, since the live count for a task's worktree lives on
  the member. Then `data.repos[].worktrees` with that `id`. Then 0.

### Unchanged (checked, no change)

- **Tasks:** counts each live task once, needs you before working. Correct.
- **Review:** comments for the resolved selection. Correct.
- **Environment:** `env_badge`, selection-scoped plus environments left
  running from removed tasks. Correct.
- **Files, Devices:** no count. Nothing meaningful to count.
- **Archived:** no badge. Archived work is history, and a number there would
  read as something to act on. The panel's rows already show
  `Tasks & worktrees (N)` and `Projects (N)`.
- Badge size, position, 99+ cap and `bg0` text stay as they are. Colors:
  amber for needs you and Git, accent for working and Review, green for
  Ports and the mark color for Environment.

## Approach

All paths are under `crates/harness-app/src/`.

1. **`ports` count without sorting.** Add a pure
   `ports::task_port_count(sample: &PortsSample, scopes: &[Scope]) -> usize`
   that returns `classify(sample, scopes).task.len()`, with no
   `sort_rows`. Rewrite `ports_task_count` (`workspace/ui/ports_panel.rs`)
   to return 0 when there is no sample or it is not `ports_current()`, else
   `task_port_count(sample, &self.ports_scopes())`. Drop the
   `ports_visible()` condition and update its comment. `ports_view()` (two
   sorts) stays for the panel only.
2. **Sample whenever the count can be seen.** Add
   `ports_needed(&self) -> bool { self.ports_wanted() || !self.center_covered() }`
   in `ports_panel.rs`, with a doc comment: the tools rail shows the count
   whenever no page covers the center. Use it in the construct.rs poll loop
   in place of `ports_wanted()`, and in `finish_ports_scan`'s queued-refresh
   check. Keep the 3 s interval and the `ScanGate`. Update the loop's comment
   and the `ports_visible` doc comment ("the only time it samples" is no
   longer true). `set_tool_tab`'s immediate refresh and
   `sync_browser_views` are unchanged.
3. **Pure decision helper for the gate**, so it is testable without gpui.
   Add `fn ports_poll_wanted(ports_tab_shown: bool, blank_browser: bool, center_covered: bool) -> bool`
   in `ports_panel.rs` or `ports.rs`, and have `ports_needed` call it.
4. **Projects badge** (`workspace/ui/rail.rs`):
   - Add `HarnessWorkspace::project_activity_of(&self, repo: &RepoView) -> (usize, usize)`.
     It returns `(working, needs_you)` over the main checkout
     (`repo.repo_root`) and `repo.worktrees` with `task_id.is_none()`, each
     mapped to `Option<BadgeTone>` from `agent_look` and summed with
     `activity_counts`.
   - Add a pure `fn look_tone(look: &Look) -> Option<BadgeTone>` to share.
     `task_activity_of` keeps its any-of logic over several looks, but may
     use it per look.
   - `project_activity(&self)` sums `project_activity_of` over
     `self.data.repos`.
   - In `render_left_rail`, add a `RailSection::Projects` arm like Tasks:
     `rail_tip(title, working, needs_you)` and
     `tasks_badge(working, needs_you)` mapped to amber or accent.
5. **Collapsed project chip** (`workspace/ui/sidebar/projects.rs`,
   `render_repo_group`): when `collapsed`, compute
   `project_activity_of(repo)` and add the chip built from
   `fold_badge_text` and `tasks_badge` tone. Put it in the header after the
   name and worktree count. Factor the chip element out of
   `render_task_card_header` (`ui/sidebar.rs`) into a shared
   `fold_badge_chip(hx, working, needs_you) -> Option<Div>` so both use one
   style.
6. **Factories working count.**
   - Change `factory_summary` (`workspace/factory_board.rs`) to return a
     small struct with `needs_you`, `running` and `line`, or a triple.
   - Change `SummaryCache` (`workspace/factory_load.rs`) and
     `factory_entry_summary` (`ui/factory_view.rs`) to carry it.
   - Update every caller: `render_left_rail`, the Factories panel's line,
     the conductor and the existing tests in `factory_board.rs` and
     `factory_load.rs`.
   - In `render_left_rail`, the Factories arm uses
     `tasks_badge(running, needs_you)` and `rail_tip("Factories", running, needs_you)`.
   - The cache is already cleared when the board changes (`factory_view.rs`
     `factory_summary.get_mut().clear()`), so the count follows the board.
7. **Git fix** (`workspace/ui/tool_panel.rs`): extract a pure
   `fn worktree_dirty(tasks: &[TaskView], repos: &[RepoView], id: &str) -> usize`
   with the lookup order above, and call it from the `Selection::Worktree`
   arm.
8. **Docs.**
   - `docs/architecture.md`, the "Worktree sidebar" bullet (about line 125).
     The tools rail list gains Environment. Say that Ports, Git and Review
     carry counts for the selection, that Projects counts its checkouts' and
     plain worktrees' agents, and that Factories shows needs you, else
     working.
   - Add a note to the Ports design spec that its count now samples
     whenever the tools rail is drawn (OO-9).
   - Add a `CHANGELOG.md` Unreleased line: **Fixed** for Ports and Git,
     **Added** for the Projects badge and the Factories working count. One
     line per user-visible commit, with no em-dashes and no Oxford commas.

## Decisions

| # | Choice | Decision | Source |
|---|---|---|---|
| 1 | Ports visible always | Yes, whenever the tools rail is drawn | Requester |
| 2 | Projects badge when agents are active | Yes | Requester |
| 3 | Ports sampling cadence when the tab is hidden | The same 3 s loop, no slower tick. A slower tick plus the 6 s scan deadline would push past the 10 s stale window and make the badge blink, and a scan is cheap (`lsof` about 60 ms). The resource monitor already polls all the time. | Assumption |
| 4 | Ports while a center page covers the center | Pause sampling, since the rail is not drawn. Not in scope to show the tools rail over center pages. | Assumption |
| 5 | Ports badge when the sample is stale or the scan failed | No badge, tooltip `Ports`. It never shows an old count or a 0 that reads as "no ports". | Assumption |
| 6 | What Projects counts | Main checkouts plus plain worktrees, one each, by agent look. Task worktrees are excluded (no double count), and archived projects are excluded. | Assumption |
| 7 | Projects badge tone and wording | Same as Tasks: needs you (amber) over working (accent), `rail_tip` wording | Assumption |
| 8 | Collapsed project header chip | Added, the same as a folded Tasks card | Assumption (polish) |
| 9 | Factories working count | Added, `running` from `factory_summary`, same tone rule as Tasks | Assumption (polish) |
| 10 | Git for a plain worktree | Fixed (bug) | Assumption (clearly in scope) |
| 11 | Archived, Files, Devices | No badge | Assumption |
| 12 | Badge style (size, 99+, colors) | Unchanged, already consistent | Assumption |

## Validation

- [ ] Ports: with the tools panel folded, or on Files, Git or Review, and
      a task whose agent has a server listening, the Ports icon shows that
      task's listening count within about 3 s. The tooltip reads
      `Ports · N listening`.
- [ ] Ports: switching selection between a task with servers and one
      without changes the badge at once (on redraw) with no new scan
      needed.
- [ ] Ports: with no sample yet, or a sample older than 10 s, there is no
      badge and the tooltip is `Ports`.
- [ ] Ports: while the Factory view or Workflows page is open and no blank
      browser tab shows, no Ports scan runs (`ports_needed()` is false).
      After closing it, a scan starts within one interval (3 s) and the
      badge is back when it lands. On macOS and Linux, with a scan that
      succeeds, that is within about 9 s (one interval plus the 6 s scan
      deadline). A failed scan shows no badge until one succeeds.
- [ ] Ports: `ports_task_count` does not call `ports_view()` or
      `sort_rows`.
- [ ] Ports tab and blank browser tab behave as before (immediate sample on
      open, queued refresh, stale handling).
- [ ] Projects: an agent working in a main checkout shows an accent `1` on
      the Projects icon, and one waiting on you shows amber. Tooltip:
      `Projects · 1 working` or `Projects · 1 needs you`. An agent in a task
      worktree does not change the Projects badge.
- [ ] Projects: a collapsed project with an active agent shows the chip
      (`1 working` or `1 needs you`). Expanded, it shows none.
- [ ] Factories: with a run working and none needing you, the icon shows
      an accent count and the tooltip `Factories · 1 working`. With one
      needing you, an amber count.
- [ ] Git: selecting a plain worktree with changed files shows its count
      on the Git icon. Main checkout, task and task member are unchanged.
- [ ] Counter × selection check, by hand or with the helpers' tests:
      Main checkout, plain worktree, task worktree (`Selection::Worktree`
      of a member), task without a member, task with a member, center page
      open. Git, Review, Ports and Environment each show the right count or
      none.
- [ ] Unit tests for the pure helpers:
      - `task_port_count`
      - `ports_poll_wanted` (all combinations)
      - `worktree_dirty` (member first, plain worktree, unknown id)
      - `look_tone`
      - the Projects count partition (task worktrees excluded)
      - `factory_summary`'s running count (extend the existing tests)
      - `rail_tip("Projects", …)` and `rail_tip("Factories", …)` strings
- [ ] Build and test from `crates/harness-app`, since the root workspace
      skips it: `cargo test` and `cargo clippy` pass. Do not run
      `cargo fmt`.
- [ ] New app text has no em-dashes and no Oxford commas.
- [ ] `CHANGELOG.md` Unreleased has the line, and `docs/architecture.md`
      describes the rails' counts as built.
