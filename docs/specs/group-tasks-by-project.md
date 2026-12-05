# Group the Tasks panel by project

Mockups: https://claude.ai/artifact/9uUHzXovrEz5eJ1kiWFDr4 (Design canvas:
option A recommended, B and C as alternatives, today's flat list and the
reorder panel). The ASCII versions below are the reference for the build.

## Problem

The Tasks panel is one flat list. A task that has only one project folds that
project onto the row's second line, so in the requester's screenshot (OO-1,
OO-7 and OO-8, all in `omar-harness`) the same word is printed three times and
the branch and badges fight it for room. The requester asks: "This view
deserve a group by project if theres only one, right? Any mockuip ideas?"

Reading of "if there's only one": **tasks that have only one project are
grouped under that project**. The screenshot (a list in a single project) is
the case the requester points at, so grouping applies there too: one header
replaces three repeated names. Multi-project tasks have no single project and
get a group of their own.

Answer to "right?": yes. Grouping removes the repetition and, once there are
several projects, lets you find a project's tasks without reading every row.
Tasks stay the main model (Projects is the legacy view): the group header is a
light label over task rows, not the Projects panel's repo tree.

## Behavior

### Option A, recommended: collapsible project headers

The screenshot's list:

```
Tasks                                ⇅  +  «
▾ omar-harness 3                          +
 [01] OO-1                             5/13
                     PR #41  ↑15 ~7  ▸ RUNNING
      ━━━━━━━━━━──────────────────────────
 [07] OO-7                       1/4 · 4/13
      feat/oo-7-remote-sync  ↑5 ~11  ▸ RUNNING
      ━━━━━━━─────────────────────────────
 [08] OO-8                             2/13
                                 ▸ RUNNING
      ━━━━────────────────────────────────
```

Two projects (one folded) and a multi-project task:

```
Tasks                                ⇅  +  «
▾ omar-harness 3                          +
 [01] OO-1 …
 [07] OO-7 …
 [08] OO-8 …
▸ website 1               [1 needs you]   +
▾ Multi-project 1
 [12] OO-12 Remote API
      feat/remote-api            ▸ RUNNING
      │ omar-harness             ▸ RUNNING
      │ website                  ○ IDLE
```

- **Group header** (one per project that has at least one active
  single-project task): fold caret (`▾` open, `▸` folded), the project name,
  its task count, and on the right a `+` that opens the New task dialog with
  that project already chosen. The whole strip except the `+` folds and
  unfolds the group. Tooltips: "Collapse group" / "Expand group" on the strip,
  "New task in <project>" on the `+`.
- **Folded group**: its rows are hidden; the header keeps the count and, when
  any task in the group needs you or is working, adds a small badge after the
  name: "1 needs you" / "N need you" in amber, else "N working" in the accent
  color (same words and precedence as the rail's Tasks tooltip). Nothing when
  all are idle.
- **Rows under a header**: a single-project task's second line drops the
  project name. It shows the branch (when it does not repeat the task name, as
  today) and the badges (PR, counts, agent pill). The row stays two lines even
  when only the pill is left (OO-8), so rows keep one height and the pill keeps
  its place.
- **Multi-project tasks** go in a last group headed **Multi-project**, with
  fold caret and count but no `+`. Their tile is unchanged: coordinator row,
  then one row per repo, each with its repo name.
- **Projects with no task** get no header.
- **Empty list**: unchanged (the existing empty-state line and button).
- **Grouping off** (see the switch below): today's flat list, project name back
  on the second line, exactly as now.

### The switch: "Group by project"

The `⇅` reorder panel gains a row under the sort choices: **Group by project**
with an on/off switch. On by default, saved in prefs. With grouping on, the
panel lists its rows under the same group labels (plain, not foldable) and a
row can be dragged only onto another row of its own group; a drop on another
group's row does nothing and that row shows no drop highlight. With Name A→Z or
Z→A the rows sort within each group, as they sort the flat list today.

```
REORDER TASKS
[ Manual | Name A→Z | Name Z→A ]
Group by project              (●)
OMAR-HARNESS
  OO-1                         ⠿
  OO-7                         ⠿
  OO-8                         ⠿
WEBSITE
  Pricing page                 ⠿
MULTI-PROJECT
  OO-12 Remote API             ⠿
              Done
```

The `⇅` button still appears only with two or more tasks, so with a single
task the switch is out of reach; that is fine (one task, one group, nothing to
change).

### Order

- **Groups** follow the Projects panel's order (`repos_shown()`: its manual
  order or its name sort). A task whose project is not in `data.repos` (an
  archived or removed project) is grouped under its repo name after the known
  projects, those groups sorted by name. **Multi-project** is always last.
- **Tasks within a group** follow `tasks_sort`: the saved manual order
  (tasks.json order filtered to the group) or by name.

### Selection and folding

- Clicking a task is impossible while its group is folded. When a task becomes
  selected any other way (keyboard cycling, a notification, opening it from the
  Factory view, creating it), its group unfolds so the selected row is on
  screen. Cycling order (`navigation_targets`) does not change.
- Fold state is saved per group, separately from the Projects panel's own
  collapse set: folding `website` in Tasks does not fold it in Projects.

## Approach

All in `crates/harness-app`.

1. **Prefs** (`src/workspace/prefs.rs`):
   - `tasks_grouped: bool`, `#[serde(default = "default_true")]`: absent in
     older prefs means grouped. Older builds ignore it.
   - `collapsed_task_groups: BTreeSet<String>`, `#[serde(default)]`, keyed by
     project name, with the reserved key `"\u{0}multi"` for the Multi-project
     group so it cannot collide with a repo name. Set-not-map like
     `collapsed`: unfolding removes the key.
   - Round-trip tests next to the existing `tasks_sort` ones.
2. **Grouping, pure** (new `src/workspace/task_groups.rs`, or beside
   `sidebar_sort.rs`): a function
   `group_tasks(tasks: &[TaskView], repo_order: &[&str], sort: SidebarSort) -> Vec<TaskGroup<'_>>`
   where `TaskGroup { key: GroupKey, tasks: Vec<&TaskView> }` and
   `GroupKey::Project(String) | GroupKey::Multi`. A task with
   `members.len() >= 2` goes to `Multi`; one with one member to that member's
   `repo`; a task with no members (should not happen) goes in a trailing
   ungrouped list drawn after the groups, so it never disappears. Within a group,
   `sorted_by_name` keeps today's sort rules. Unit tests cover: the
   screenshot's one-project case gives one group; group order follows
   `repo_order`; unknown repos follow, by name; Multi last; manual order kept
   within a group; name sort within a group.
3. **Panel** (`src/workspace/ui/sidebar.rs`):
   - `render_tasks_list`: when `prefs.tasks_grouped`, iterate `group_tasks`
     and emit a header element then, unless folded, the rows. Otherwise the
     current loop.
   - New `render_task_group_header(hx, group, cx)`: caret, name, count, folded
     badge, `+` (not for Multi). Height `28px`, `text_xs` semibold `tx1` name,
     `tx2` count, matching the section header's palette. Element ids built with
     `repo_element_id` so two projects never share an id.
   - `render_task_row` takes a `grouped: bool` (or reads the pref) and skips the
     repo name `div` in `single_line` when grouped. Keep the row's two lines.
4. **Folded badge**: factor the per-task part of `task_activity`
   (`src/workspace/ui/rail.rs`) into `fn task_activity_of(&self, task) ->
   Option<BadgeTone>` and reuse it for the rail count and the group header.
   Badge words from a small pure function tested like `rail_tip`.
5. **New task in a project**: add `open_new_task_in_project(repo, window, cx)`
   in `src/workspace/actions/tasks.rs`: open the New task dialog (not the New
   worktree form of `open_new_task_for_repo`) with `new_task_repos = [repo]`,
   `new_task_home = repo`, `new_target_repo = repo`.
6. **Unfold on select**: in `select` (`src/workspace/actions.rs`), for a
   `Selection::Task`, remove the task's group key from
   `collapsed_task_groups` (and save prefs) if present.
7. **Reorder panel** (`src/workspace/ui/sidebar/projects.rs`,
   `render_reorder_panel`): for `ReorderList::Tasks`, the Group by project
   switch row under the sort choices; when grouped, rows come from
   `group_tasks` with a plain label row per group, and `DraggedReorderRow`
   carries the dragged task's group key so `drag_over` / `on_drop` ignore other
   groups. `move_task` itself is unchanged: moving within a group keeps every
   other task's relative order. `render.rs` counts the label rows when it sizes
   the panel (`reorder_panel_origin`).
8. **CHANGELOG.md**: one line under Unreleased, Added.

## Decisions

- **"If there's only one" means single-project tasks are grouped by their
  project, including when the whole list is one project.** Assumption,
  confirmed by the screenshot. Open question 2 keeps the other reading cheap to
  pick.
- **Layout: option A (collapsible headers).** Assumption; the requester asked
  for ideas. Open question 1.
- **Multi-project tasks: their own last group, "Multi-project".** Assumption.
- **Grouping is on by default with a switch in the reorder panel, saved in
  prefs.** Assumption.
- **The row drops the project name and stays two lines.** Assumption.
- **Group header has a fold caret, count, `+` new task in that project, and a
  needs-you or working badge when folded.** Assumption.
- **Group order follows the Projects panel; tasks within a group follow
  `tasks_sort`.** Assumption.
- **Drag reorder only within a group while grouped.** Assumption; a drag across
  groups would have to change a task's project, which it cannot.
- **Fold state is its own prefs set, not the Projects panel's `collapsed`.**
  Assumption.
- **Selecting a task unfolds its group.** Assumption.

## Validation

- [ ] With the screenshot's three `omar-harness` tasks, the panel shows one
      `omar-harness 3` header and the three rows, none of which prints
      `omar-harness` on its second line.
- [ ] With tasks in two projects, each project has its header, in the Projects
      panel's order (change the Projects sort and the groups follow).
- [ ] A multi-project task sits under **Multi-project**, last, its repo rows
      still naming their repos; that header has no `+`.
- [ ] A task whose project is archived or removed still shows, under its repo
      name, after the known projects.
- [ ] Folding a group hides its rows and survives a restart; it does not fold
      the same project in the Projects panel.
- [ ] A folded group with a task needing you shows "1 needs you" (amber); with
      only working tasks "N working"; with idle tasks nothing.
- [ ] Selecting a task in a folded group by keyboard cycling unfolds the group.
- [ ] The header `+` opens New task with that project chosen (not the New
      worktree form).
- [ ] OO-8 style rows (branch repeats name, no PR) keep two lines with the pill
      on the second.
- [ ] Turning Group by project off in the `⇅` panel brings back today's flat
      list with project names; the choice survives a restart; prefs files
      without the key load grouped.
- [ ] In the `⇅` panel with grouping on, rows are listed under group labels,
      dragging within a group reorders, dragging onto another group's row does
      nothing and shows no highlight. Name sorts sort within groups.
- [ ] Unit tests for `group_tasks`, the badge words and the new prefs keys
      pass: `cargo test` run from `crates/harness-app` (not the workspace
      root, which skips it).
- [ ] `cargo clippy` clean for harness-app; no `cargo fmt` over the crate.
- [ ] New UI text has no em-dashes and no Oxford commas.
- [ ] CHANGELOG.md has an Unreleased › Added line.
- [ ] Checked visually in an isolated scratch build (separate HOME and tmux
      socket), never the running Dev app.
