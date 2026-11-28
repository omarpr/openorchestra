# Factory: the workflow editor

Status: design, 2026-11-27. Follows milestones 2 and 2b on
`feat/software-factory`. Umbrella plan: `docs/plans/2026-11-26-software-factory.md`
→ "What you see" → "Workflow editor", and Milestones (the editor comes after
2b, before milestone 3).

Lines marked **(my call)** were decided by the author, not the owner. The
owner chose, on 2026-11-27: built-ins are read-only and edited through a
**Duplicate** (choice B); the editor is **its own Workflows page** under
Factories with a side panel (mockup B,
`.superpowers/brainstorm/69137-1795812748/content/editor-layout.html`, local
only); and **the panel does the editing while the graph is a live preview**
(approach 1).

## Intent

Workflows are YAML files today. Changing a stage's agent, adding a review
step or loosening an approval means hand-editing a file in
`~/.openorchestra/factory/workflows/` and hoping it loads. The editor makes a
workflow something you change on screen, with the same graph you watch runs
on, and that can never save a file the runner would reject.

## Goals

- A **Workflows** entry under Factories in the sidebar opens a page: the
  workflow list on the left, the chosen workflow's graph in the middle, the
  selected stage's settings in a panel on the right.
- **Built-ins** (Request to PR, Request to Ready PR) open read-only, with a
  **Duplicate** button. **Your workflows** (copies and files you wrote) open
  editable, and can be renamed and deleted.
- Everything the workflow file holds can be edited: stages (add, delete,
  rename), the start stage, each stage's worker (agent or app), approval,
  agent / model / effort, round cap, app job, inputs, outputs, about text,
  prompt, and routes with their conditions.
- The graph redraws on every change; problems show inline; **Save** writes
  the file only when it loads exactly as the runner would load it.
- New Task's Workflow picker sees a saved workflow at once; runs already
  started keep their own saved copy (milestone 2) and are unaffected.

## Non-goals

- Drawing routes by dragging on the graph, drag-to-reorder, undo/redo
  (later polish; approach 2 was not picked).
- Editing a running run's workflow.
- Sharing or syncing workflows between machines.
- Editing the built-ins in place (owner's choice B).

## Anti-goals

- **Saving a workflow the runner can't load.** Save validates with the same
  parser the loader uses and is unavailable until it passes.
- **Losing edits silently.** Leaving the page, picking another workflow or
  closing the app with unsaved changes asks first ("Save", "Discard",
  "Cancel").
- **Breaking a run.** Saving never touches run snapshots; deleting a workflow
  that runs used leaves those runs reading their snapshot.

## Approaches (owner picked 1)

1. **The panel edits, the graph is a live preview.** Click a box to select
   it; change it in the side panel; **+ Stage** and **Delete stage** are
   buttons; routes are a list in the panel. Reuses the run graph almost as
   is; keyboard-friendly. *Picked.*
2. Edit on the graph itself (drag to draw routes, Delete key, double-click
   to rename): most direct, most work in GPUI, still needs the panel.
3. A YAML text editor with a live graph: cheapest, but you edit a file, not
   a workflow.

## The page

```
┌ Sidebar ─┐┌ Workflows ───────┐┌ Graph ─────────────────────────┐┌ Stage ───────────┐
│Factories ││Request to PR  ⓑ  ││ Ready PR (mine) · unsaved      ││ self_review      │
│Workflows ●││Request to Ready ⓑ││ [Discard] [Save] [⋯]           ││ Worker  Agent ▾  │
│Tasks …   ││Ready PR (mine) ● ││  triage → implement → review…  ││ Agent   Other ▾  │
│          ││                  ││  + Stage                       ││ Model   ______   │
│          ││                  ││  problems: none                ││ Effort  high ▾   │
└──────────┘└──────────────────┘└────────────────────────────────┘│ Ask first ☐ …    │
                                                                  └──────────────────┘
```
ⓑ = built-in (read-only). The sidebar entry shows only the word "Workflows"
(no counts) **(my call)**.

- **List:** built-ins first, then your workflows by name. A workflow file
  that does not load shows in the list with a warning icon and its load
  error, so you can see why it is missing from New Task, and offers
  **Delete** only (fixing a broken file by hand stays possible) **(my
  call)**.
- **Header:** the workflow's name (editable for your workflows), "unsaved
  changes" when dirty, **Discard**, **Save**, and **⋯** with Rename,
  Duplicate and Delete (built-ins: Duplicate only).
- **Graph:** the milestone-2 graph (same layout, boxes, edges, loop labels,
  agent icons), drawn from the workflow being edited, not a run. No run
  state colours; the selected stage is outlined. Clicking a box selects
  it; clicking empty space selects the workflow itself (start stage,
  name). **+ Stage** adds an agent stage named `stage_N` and selects it.
- **Problems** under the graph: every reason the workflow would not load,
  one line each, the stage named; clicking a line selects that stage. Save
  is disabled while there are any.

## The stage panel

For the selected stage (all read-only on a built-in):

| Field | Control | Notes |
|---|---|---|
| Name | text | Renaming updates every route that points to it. Must match the existing stage-name rule (`[A-Za-z0-9_-]+`, not `end`). |
| Worker | Agent / App | Switching to App clears agent, model, effort, max rounds; to Agent clears the job. |
| About | multi-line text | |
| **Agent stage:** Agent | dropdown: Task's agent, Claude Code, Codex, Pi, Other agent | "Other agent" = `agent: other`. |
| Model | text, empty = agent default | |
| Effort | dropdown per agent kind with an empty "Default": Claude Code low, medium, high, xhigh, max (its `--help`); Codex minimal, low, medium, high, xhigh; Pi off, minimal, low, medium, high, xhigh, max (its `--help`); "Task's agent"/"Other" show the union **(my call)** | A value not in the list (hand-written file) is kept and shown as-is. |
| Ask me before moving on | checkbox | `approval`. |
| Max rounds | number, empty = no cap | ≥ 1. |
| **App stage:** Job | dropdown: Deliver, Open PR, Watch CI | Watch CI adds its `green` and `red` routes when missing. |
| Inputs, Outputs | list of name + description rows, add/remove | |
| Prompt | multi-line text, monospace | Agent stages. Saved as `stages/<stage>.md`. |
| Routes | list rows: target dropdown (stages + `end`) and condition text | App stages with Watch CI fix the conditions to `green`/`red`. **+ Route**, remove. |

For the workflow itself (empty-space selection): Name, Start stage.

## Saving

- A copy lives at `~/.openorchestra/factory/workflows/<folder>/blueprint.yaml`
  with each agent stage's prompt in `stages/<stage>.md` next to it, so the
  folder is the same shape as the built-in one and hand-editing stays easy.
  The folder name is the workflow name made filesystem-safe; a rename keeps
  the folder **(my call)**.
- **Duplicate** creates a new folder with every prompt written out as files,
  named "<name> (copy)" (then "(copy 2)", …), and opens it.
- Save writes the whole workflow (YAML and every prompt file) into a hidden
  sibling folder `.<folder>.saving/`, then renames the current folder to
  `.<folder>.old/`, renames the new one into place, and removes the old one.
  A crash at any point leaves either the old or the new version complete;
  loading recovers a missing folder from `.<folder>.old/` and ignores folders
  whose names start with `.` **(my call, revised after the Task 3 review:
  writing prompts in place first could leave the old YAML with new prompt
  text)**.
- Two stages whose names differ only by letter case are an error (macOS and
  Windows file names ignore case, so their prompt files would collide)
  **(my call, from the Task 3 review)**.
- Validation = serialize the edited workflow to the file form and run the
  loader's parser on it (with the prompt files resolved from memory), plus
  two editor-only checks: the name is not empty and not the name of another
  workflow or a built-in (choice B keeps copies distinct).
- After Save the app reloads the workflow list (milestone 2b's
  `load_workflows`), so New Task sees it.
- **Delete** asks ("Delete ‘<name>’? Runs that used it keep their own
  copy.") and moves the folder to `~/.openorchestra/factory/deleted/<folder>-<timestamp>/`,
  so it can be restored by hand; no new dependency **(my call)**.
- **Folder names:** the name lowercased, spaces and other characters
  outside `[a-z0-9_-]` turned into `-`, repeated `-` collapsed; when the
  folder exists, `-2`, `-3`, … is appended **(my call)**.

## Writing the file (from the builder check)

- `crates/factory` gains a writer next to `to_yaml`: the workflow as a
  folder, i.e. the YAML with `prompt: { file: stages/<stage>.md }` for every
  agent stage that has a prompt, plus the list of prompt files and their
  text **(my call)**. Validation parses that YAML with a resolver that reads
  the prompt texts from memory, so what is checked is exactly what is saved.
- The writer produces the canonical form (`inputs: |-` field lines, routes
  as a list, explicit worker and approval). A hand-written file's comments
  and key order are not kept once it is saved from the editor **(my call)**.

## The list's sources (from the builder check)

- `load_workflows` returns one entry per source instead of names plus
  warning strings: the source (built-in, a `workflows/<folder>`, or the
  legacy `factory/blueprint.yaml`), and either the loaded workflow or its
  error. New Task keeps using only the loaded ones; the editor lists all
  **(my call)**. A broken entry's row shows its folder name (or
  "blueprint.yaml") with the error.
- The legacy `factory/blueprint.yaml` is listed and editable like a folder
  workflow (its folder is `factory/`); Delete moves only that file and its
  `stages/` **(my call)**.
- A user workflow whose name equals a built-in's (hand-written; the editor
  never creates one) is shown as yours, with the note "replaces the
  built-in ‘<name>’", and the built-in row is hidden, matching what New
  Task offers **(my call)**.

## Problems and placement (from the builder check)

- The problems list collects every error it can find, not only the
  parser's first: editor-side checks run first, one line each (empty or
  duplicate names, a bad stage name, a route to an unknown stage, a stage
  with no route, an app job's route rules, max rounds below 1, a blank
  model or effort), then the parser's own result for anything left
  **(my call)**.
- **Warnings** (shown, never blocking Save): a stage not reachable from the
  start; no path from the start to `end`; an effort not in the chosen
  agent's list **(my call)**.
- The graph also draws stages not reachable from the start, after the
  reachable ones, with a dashed border **(my call; the layout today only
  walks from the start)**.
- **+ Stage** adds the stage with one route, `to: end`, and if a stage is
  selected, adds a route from the selected stage to the new one **(my
  call)**.
- Prompt and About use the multi-line input New Task's Brief already uses.

## Editing model

- The page edits an in-memory copy of the workflow (a `Blueprint` plus the
  prompt texts); the file on disk changes only on Save.
- Unsaved changes are kept per workflow as a draft file,
  `~/.openorchestra/factory/drafts/<folder>.json`, written on every change
  and removed on Save or Discard, so they survive switching views and an
  app quit; reopening the workflow restores the draft with "unsaved
  changes" showing **(my call, from the builder check: no quit prompt is
  needed; quitting writes a draft still waiting to be written)**. The
  anti-goal "losing edits silently" is met by the draft, not by a prompt.
- If the file changed on disk since it was opened (edited by hand), Save
  asks before overwriting; "changed" = the file's content hash differs from
  the one taken when it was opened **(my call)**.

## Errors and edge cases

- Deleting a stage that routes point to: the routes are removed too, and
  the problems list shows any stage left with no route.
- Deleting the start stage: the start moves to the first remaining stage in
  the old order, with a notice saying so (not blocking) **(my call)**.
- A workflow file written by hand with keys the editor does not know: the
  loader already rejects unknown keys, so it shows as broken in the list.
- Two app windows editing the same workflow: last Save wins, after the
  changed-on-disk question.

## Testing

- Pure: the edit operations (add, delete, rename a stage with route
  rewriting, worker switch clearing fields, job change adding routes),
  validation messages, folder naming and "(copy N)" naming, the save order,
  dirty tracking, the per-agent effort lists.
- Round trip: a duplicated built-in saved and reloaded through
  `Blueprint::load` equals the original except for its name.
- Live (scratch app): duplicate Request to Ready PR, change self_review's
  effort and add an approval, save, start a run with it from New Task, and
  check the run's snapshot carries the change.

## Left to the builder

- GPUI structure of the page (a flag over the center like the Factory view,
  or a view entity), and how the graph component is shared with the
  Factory view.
- Exact control widgets within the app's existing styles (the New Task
  dialog's rows and pickers are the reference).
