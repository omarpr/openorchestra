# Sidebar redesign: icon rails and list panels

Design canvas: https://claude.ai/artifact/YNkDd27ux3jgdcjZfu4ygM (boards A, B and 1–8).

Tasks are the app's main model and Factories run on tasks; Projects is the
legacy view. The layout puts them in that order.

## Layout

```
┌ top bar: window title ............................ [CPU ▮▮ 0.5 cores  MEM ▮▮ 2.8 GB] ┐
│ rail │ list panel │            main area (terminal / run / workflow)        │ tools │ tool │
│ 56px │ (foldable) │                                                          │ panel │ rail │
│      │            │                                                          │(fold) │ 48px │
```

- **Left rail** (56 px): Needs you*, Tasks, Factories on top; Projects (legacy)
  and Archived at the foot. Each icon picks what the list panel shows. Clicking
  the selected icon again, or « in the panel header, folds the panel; ⌘B still
  toggles it. Hovering an icon shows its name and count.
- **List panel**: header (section name, its actions, «) and the section's list.
  - Tasks: the task rows of today, + for a new task.
  - Factories: Runs and Workflows (the Factory view's and the Workflows page's
    own lists, moved here). Picking one opens it in the main area at full width.
  - Projects: the repo groups of today, with sort and +.
  - Archived: "Tasks & worktrees (N)" and "Projects (N)", opening their dialogs.
- **Tools rail** (48 px, right edge): Files, Git, Review, Ports, Devices (macOS).
  Clicking a tool opens the tools panel on it; clicking it again, or », folds
  it; ⌘⇧B still toggles it. The panel's tab strip goes away.
- **Top bar**: the window title and a CPU/memory readout, on every screen;
  clicking the readout shows the per-worktree breakdown (today's STATS band).
  The "▤ sidebar" and "tools ▤" toggles go. Settings stays in the app menu (⌘,).
- **Badges**: amber = needs you (Factories runs, tasks waiting on you); accent =
  agents working; Git = changed files, Review = comments, Ports = listening ports.

\* Needs you is phase 2.

## Phase 2 and later (designed on the canvas, separate plans)

1. Needs you inbox: agents waiting or asking for an OK, runs needing an answer,
   PR comments, failing CI and conflicts, in one list.
2. ⌘K go-to: tasks, worktrees, runs and actions. Section shortcuts need keys
   other than ⌘1–⌘9, which switch tabs today.
3. Tasks list: filter (⌘F), pinned, active, idle folded.
4. Each section keeps its selection, filter, scroll and panel width.
5. Narrow windows: the tools panel folds first, then the list opens over the
   terminal.
6. Quieter status: a small mark per state (working, thinking, waiting, stopped,
   nothing at rest) with "Writing · 3m", shared with the phone remote.
8. Keyboard: focus ring and names on focus in the rails, arrow keys, light theme
   checked.
