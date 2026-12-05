# Group the Tasks panel by project

Mockups: https://claude.ai/artifact/9uUHzXovrEz5eJ1kiWFDr4 (Design canvas).
The requester chose **option C, project cards**, made **foldable like option
A's headers**. The canvas's C artboard draws multi-project tasks as a last
"Multi-project" card and no fold caret; the requester has since decided the
multi-project tasks sit **ungrouped at the top** and the cards fold, so the
ASCII below is the reference for the build where the two differ.

## Problem

The Tasks panel is one flat list. A task that has only one project folds that
project onto the row's second line, so in the requester's screenshot (OO-1,
OO-7 and OO-8, all in `omar-harness`) the same word is printed three times and
the branch and badges fight it for room. The requester asks: "This view
deserve a group by project if theres only one, right? Any mockuip ideas?"

Reading of "if there's only one": **tasks that have only one project are
grouped under that project**. The requester confirmed the list is grouped
even when every task is in the same project (the screenshot): one card, one
project name, instead of the name on every row. Multi-project tasks have no
single project and stay ungrouped, above the cards.

Tasks stay the main model (Projects is the legacy view): a card is a light
frame around task rows, not the Projects panel's repo tree.

## Behavior

### Project cards

The screenshot's list:

```
Tasks                                ⇅  +  «
╭──────────────────────────────────────────╮
│ ▾ [OH] omar-harness                3  +  │
│  [01] OO-1                         5/13  │
│                 PR #41  ↑15 ~7  ▸ RUNNING│
│       ━━━━━━━━━━─────────────────────────│
│  [07] OO-7                   1/4 · 4/13  │
│   feat/oo-7-remote-sync  ↑5 ~11 ▸ RUNNING│
│       ━━━━━━━────────────────────────────│
│  [08] OO-8                         2/13  │
│                               ▸ RUNNING  │
│       ━━━━───────────────────────────────│
╰──────────────────────────────────────────╯
```

A multi-project task and two projects, `website` folded:

```
Tasks                                ⇅  +  «
 [12] OO-12 Remote API
      feat/remote-api            ▸ RUNNING
      │ omar-harness             ▸ RUNNING
      │ website                  ○ IDLE
╭──────────────────────────────────────────╮
│ ▾ [OH] omar-harness                3  +  │
│  [01] OO-1 …                             │
│  [07] OO-7 …                             │
│  [08] OO-8 …                             │
╰──────────────────────────────────────────╯
╭──────────────────────────────────────────╮
│ ▸ [WE] website   1 needs you       1  +  │
╰──────────────────────────────────────────╯
```

- **A card per project** that has at least one active single-project task.
  The card is a 1px rounded border (`hx.border`, radius 9px) with 8px outer
  side margin and 6px between cards; its task rows sit inside with their usual
  row margin, so a selected or hovered row's background stays inside the card.
- **Card header**, one line (28px): a fold caret (`▾` open, `▸` folded,
  `text_xs`, `tx2`, as the Projects panel and section headers draw it), a
  16px rounded square with the project's monogram (two letters, see
  Decisions) in neutral colors (`hx.surface2` background, `tx1` text, bold
  9px), the project name (`text_xs`, semibold, `tx1`, truncates first), then
  on the right its task count (`tx2`) and a `+`. The `+` opens the New task
  dialog with that project already chosen; tooltip "New task in <project>".
- **Folding**: clicking anywhere on the header except the `+` folds or unfolds
  the card; tooltip "Collapse group" / "Expand group". A folded card keeps its
  border around the header alone; its rows are hidden. The fold state is saved
  per project and survives a restart.
- **Folded badge**: a folded card whose tasks include one that needs you or is
  working shows a small badge after the name: "1 needs you" / "N need you" in
  amber, else "N working" in the accent color (same words, colors and
  precedence as the rail's Tasks badge and tooltip, counted over this card's
  tasks only). Nothing when all are idle, and nothing on an open card.
- **Rows in a card**: a single-project task's second line drops the project
  name. It shows the branch (when it does not repeat the task name, as today)
  and the badges (PR, counts, agent pill). The row stays two lines even when
  only the pill is left (OO-8), so rows keep one height and the pill keeps its
  place.
- **Multi-project tasks**: their tiles come first, above every card, with no
  header and no frame, exactly as today (coordinator row, then one row per
  repo naming the repo).
- **A project whose task's repo is no longer in the app** (archived or
  removed): it still gets a card under its repo name, without the `+`.
- **Projects with no task** get no card.
- **Empty list**: unchanged (the existing empty-state line and button).
- **Grouping off** (see the switch below): today's flat list, project name back
  on the second line, no cards, exactly as now. Saved fold states are kept and
  apply again when grouping comes back on.

### Selection and folding

- A task in a folded card cannot be clicked. When a task becomes selected any
  other way (keyboard cycling, a notification, opening it from the Factory
  view, creating it, including from a folded card's `+`), its card unfolds so
  the selected row is on screen, and the unfold is saved.
- Folding the card that holds the selected task is allowed: the row hides, the
  task stays selected and the center keeps showing it.
- Keyboard cycling (`navigation_targets`) still visits tasks in folded cards,
  in the same order as today; landing on one unfolds its card (rule above).
- Fold state is its own set, separate from the Projects panel's collapse set:
  folding `website` in Tasks does not fold it in Projects, and the reverse.

### The switch: "Group by project"

The `⇅` reorder panel gains a row under the sort choices: **Group by project**
with an on/off switch. On by default, saved in prefs. With grouping on, the
panel lists the multi-project tasks first with no label, then each project's
rows under a plain upper-case label, in the same order as the panel. A row can
be dragged only onto another row of its own group (the multi-project rows are
one group); a drop on another group's row does nothing and that row shows no
drop highlight. With Name A→Z or Z→A the rows sort within each group.

```
REORDER TASKS
[ Manual | Name A→Z | Name Z→A ]
Group by project              (●)
  OO-12 Remote API             ⠿
OMAR-HARNESS
  OO-1                         ⠿
  OO-7                         ⠿
  OO-8                         ⠿
WEBSITE
  Pricing page                 ⠿
              Done
```

The `⇅` button still appears only with two or more tasks, so with a single
task the switch is out of reach; that is fine (one task, one card, nothing to
reorder). Grouping stays on or off as last saved. The reorder panel ignores
folding: a folded card's rows are listed there like any other.

### Order

- **Multi-project tasks** first, in `tasks_sort` order among themselves.
- **Cards** follow the Projects panel's order (`repos_shown()`: its manual
  order or its name sort). Cards for repos not in `data.repos` follow the
  known projects, sorted by name.
- **Tasks within a card** follow `tasks_sort`: the saved manual order
  (tasks.json order filtered to the card) or by name.
- Keyboard cycling (`navigation_targets`) is unchanged.

## Approach

All in `crates/harness-app`.

1. **Prefs** (`src/workspace/prefs.rs`): `tasks_grouped: bool` with
   `#[serde(default = "default_true")]` (the helper is already in prefs.rs):
   absent in older prefs means grouped; older builds ignore the key. And
   `collapsed_task_groups: BTreeSet<String>`, `#[serde(default)]`, keyed by
   project (repo) name: only folded cards are recorded, like `collapsed`.
   Both set in `Default`. Round-trip tests next to the existing `tasks_sort`
   and `collapsed` ones, including a prefs JSON without either key loading as
   grouped with nothing folded.
2. **Grouping, pure** (new `src/workspace/task_groups.rs`, declared next to
   `mod sidebar_sort;` in `src/workspace.rs`):
   ```rust
   pub(crate) enum GroupKey { Multi, Project(String) }
   pub(crate) struct TaskGroup<'a> { key: GroupKey, tasks: Vec<&'a TaskView> }
   pub(crate) fn group_tasks<'a>(tasks: &'a [TaskView], repo_order: &[&str],
       sort: SidebarSort) -> Vec<TaskGroup<'a>>
   pub(crate) fn project_monogram(name: &str) -> String
   ```
   Sort first with `sidebar_sort::sorted_by_name` (today's rules), then
   bucket: `members.len() >= 2` goes to `Multi`; one member to that member's
   `repo`; no members (should not happen) to `Multi`, so it never disappears.
   Output: the `Multi` group first when non-empty, then project groups in
   `repo_order`, then unknown repos by name. Unit tests: the screenshot's one
   project gives one group; group order follows `repo_order`; unknown repos
   follow, by name; `Multi` first; manual order kept within a group; name sort
   within a group; monograms (`omar-harness` → `OH`, `website` → `WE`,
   `a` → `A`, `my_cool.app` → `MC`).
3. **Panel** (`src/workspace/ui/sidebar.rs`):
   - `render_tasks_list`: when `prefs.tasks_grouped`, iterate `group_tasks`
     (with `repos_shown()` names as `repo_order`). `Multi` rows are emitted as
     today. Each project group becomes one `flex_none` card element: header
     then, unless its repo is in `prefs.collapsed_task_groups`, its rows.
     Otherwise the current loop.
   - New `render_task_card_header(hx, group, known, folded, cx)`: caret,
     monogram, name, folded badge (only when `folded`), count, `+` (only when
     `known`). The header's `on_click` toggles the repo in
     `collapsed_task_groups` (insert to fold, remove to unfold, set-not-map
     like `collapsed`), then `save_prefs` and `notify`; the `+` stops
     propagation so it does not also fold. Element ids built with
     `repo_element_id` so two projects never share an id.
   - `render_task_row` takes `in_card: bool` and, when true, leaves out the
     repo name `div` in `single_line`. Keep the row's two lines.
4. **Folded badge** (`src/workspace/ui/rail.rs`): factor the per-task body
   of `task_activity` into `fn task_activity_of(&self, task: &TaskView) ->
   Option<BadgeTone>` (needs-you over working, coordinator included for
   multi-project tasks) and build `task_activity` on it, unchanged in result.
   The card header counts its tasks with it and passes `(working, needs_you)`
   to `tasks_badge` for the tone and to a new pure `fold_badge_text(working,
   needs_you) -> Option<String>` ("1 needs you", "2 need you", "3 working",
   `None` for idle; needs-you wins, so only one phrase shows), unit tested
   like `rail_tip`.
5. **Unfold on select** (`select` in `src/workspace/actions.rs`): every way
   of selecting a task comes through `select`, but some callers re-select the
   task already selected (`agent_restart.rs` restarting its agent,
   `start_specialists.rs` opening each member then the coordinator). So
   before `self.selection = sel`, note the old selection's task id; then,
   only when `prefs.tasks_grouped` is on, the new selection is a
   `Selection::Task` whose `task_id` differs from the old one (switching
   between members of one task does not count), and that task has exactly one
   member, remove the member's repo from `prefs.collapsed_task_groups` and
   `save_prefs` if it was there.
6. **New task in a project**: add `open_new_task_in_project(repo, window, cx)`
   in `src/workspace/actions/tasks.rs`: set `new_task_repos = [repo]`,
   `new_task_home = repo`, `new_target_repo = repo`, then `open_new_task`
   (the New task dialog, not the New worktree form of
   `open_new_task_for_repo`). Does nothing if `repo` is not in `data.repos`.
7. **Reorder panel** (`src/workspace/ui/sidebar/projects.rs`,
   `render_reorder_panel`): for `ReorderList::Tasks`, a switch row
   "Group by project" under the sort choices that flips
   `prefs.tasks_grouped` and saves prefs. When grouped, rows come from
   `group_tasks` with a plain label row per project group (none for `Multi`);
   `DraggedReorderRow` gains the dragged task's `GroupKey` (or `None` for
   projects) so `drag_over` and `on_drop` ignore other groups. `move_task`
   itself is unchanged: moving within a group keeps every other task's
   relative order. `render.rs` adds the label rows and the switch row when it
   sizes the panel (`reorder_panel_origin`).
8. **CHANGELOG.md**: one line under Unreleased, Added.

## Decisions

Made by the requester:

- **Layout: option C, each project as a bordered card.**
- **Cards fold, like option A's headers**: caret, folded state saved, a
  needs-you or working badge on a folded card, selecting a task unfolds its
  card.
- **Always group, one card even when all tasks share one project.**
- **Multi-project tasks: ungrouped, at the top.**
- **Grouping is on by default, with a Group by project switch in the reorder
  panel** (saved in prefs).

Assumptions:

- **"If there's only one" means tasks with only one project are grouped by
  that project.** Confirmed by the screenshot and the answers above.
- **Card header: caret, monogram, name, count, `+` (New task with that
  project chosen).** As drawn in C, plus A's caret.
- **Fold state is its own prefs set (`collapsed_task_groups`), not the
  Projects panel's `collapsed`.** The two panels answer different questions;
  sharing the set would fold one when you fold the other.
- **Folding the selected task's card is allowed** and leaves the selection
  alone; only selecting a different task unfolds, and only while grouped.
- **Multi-project tasks do not fold**: they have no card or header.
- **The reorder panel ignores folding** and lists every row.
- **Fold states are kept while grouping is off**, and stale keys (a project
  with no tasks left) stay in prefs, as `collapsed` does today.
- **Monogram: the first letter of the first two words** of the project name
  split on `-`, `_`, `.` and spaces, upper-cased; a one-word name gives its
  first two letters (`OH`, `WE`). The mockup used the first two letters; word
  initials read better for hyphenated repo names.
- **Monogram colors are neutral, not per project.** Projects have no color of
  their own today; task avatars keep the color.
- **Rows in a card drop the project name and stay two lines.**
- **Card order follows the Projects panel; tasks within a card follow
  `tasks_sort`; multi-project tasks keep `tasks_sort` among themselves.**
- **Drag reorder only within a group while grouped**: a drag across groups
  would have to change a task's project, which it cannot.
- **An archived or removed project's tasks get a card with no `+`.**

## Validation

- [ ] With the screenshot's three `omar-harness` tasks, the panel shows one
      card headed `OH omar-harness 3 +` holding the three rows, none of which
      prints `omar-harness` on its second line.
- [ ] With tasks in two projects, each project has its card, in the Projects
      panel's order (change the Projects sort and the cards follow).
- [ ] A multi-project task sits above every card, unframed, its repo rows
      still naming their repos.
- [ ] A task whose project is archived or removed still shows, in a card
      under its repo name with no `+`, after the known projects.
- [ ] A selected row's highlight stays inside its card's border.
- [ ] Clicking a card header (not its `+`) folds the card to its bordered
      header with a `▸` caret; clicking again unfolds it with `▾`. The state
      survives a restart and does not fold that project in the Projects panel
      (nor does folding in Projects fold the card).
- [ ] A folded card with a task needing you shows "1 needs you" in amber; with
      only working tasks "N working" in the accent color; with idle tasks no
      badge. An open card never shows the badge. The rail badge counts are
      unchanged.
- [ ] Selecting a task in a folded card by keyboard cycling, a notification or
      the card's `+` unfolds the card and saves it unfolded.
- [ ] Folding the card holding the selected task hides the row and keeps the
      task selected and shown in the center; it stays folded after restarting
      that task's agent and after an app restart.
- [ ] With grouping off, selecting a task leaves its saved fold alone: turning
      grouping back on shows the card still folded.
- [ ] Clicking a card's `+` does not fold or unfold it.
- [ ] The card `+` opens New task with that project chosen (not the New
      worktree form).
- [ ] OO-8 style rows (branch repeats name, no PR) keep two lines with the pill
      on the second.
- [ ] Turning Group by project off in the `⇅` panel brings back today's flat
      list with project names and no cards; the choice survives a restart;
      prefs files without the key load grouped.
- [ ] In the `⇅` panel with grouping on, multi-project rows come first with no
      label, then rows under project labels; dragging within a group
      reorders, dragging onto another group's row does nothing and shows no
      highlight. Name sorts sort within groups. The panel stays on screen with
      the extra label rows.
- [ ] Unit tests for `group_tasks`, `project_monogram`, `fold_badge_text`
      and the two new prefs keys pass: `cargo test` run from `crates/harness-app` (not the workspace
      root, which skips it).
- [ ] `cargo clippy` clean for harness-app; no `cargo fmt` over the crate.
- [ ] New UI text has no em-dashes and no Oxford commas.
- [ ] CHANGELOG.md has an Unreleased › Added line.
- [ ] Checked visually in an isolated scratch build (separate HOME and tmux
      socket), never the running Dev app.
