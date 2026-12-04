# Restore archived tasks — design

Approved 2026-12-03 (user: "yes, that covers"). Short design (small change).

## Intent

Archiving a task removes its worktree folders but keeps each branch, the task
record (marked archived) and its `tasks/<slug>` folder. Nothing in the app
lists archived tasks or brings one back, so an archived task is lost to the
user even though everything needed to restore it survives. Projects already
restore; tasks should too.

## Goals

- The sidebar's bottom area gets **Archived tasks (N)** (hidden at N = 0). It
  opens a list with a search box: each row shows the task name, its repos and
  when it was archived (or created, for tasks archived before this change),
  with **Restore** and **Delete…**.
- **Restore** re-creates each member's worktree from its kept branch at the
  same path, marks the members and the task active again, selects the task,
  runs its setup hooks as a new task does, and notes "restored ‘name’". The
  same path lets agents that key their history by folder (Claude Code, Codex)
  pick up their previous conversation.
- **Branch gone:** when a member's local branch no longer exists, Restore uses
  `origin/<branch>` if the remote still has it (after a fetch); otherwise
  Restore is disabled for that task with the reason shown.
- **Delete…** removes an archived task for good, through the same confirmation
  as deleting an active task.

## Non-goals

- Bringing back the old terminal tabs (their tmux sessions ended at archive).
- Restoring tasks whose task record was deleted.

## Anti-goals

- A partial restore: if any member fails, the members already re-created are
  removed again and the task stays archived, with the error shown.
- Overwriting anything: if a member's old path exists, Restore refuses with
  the reason.

## Approach (one sensible way)

Mirror archive in reverse in the `worktrees` crate (`git worktree add` for an
existing branch, registry/task flags back to active), and drive it from the
app like task creation. Rejected: re-creating as a new task (new slug, new
path — agents lose their history, and the old record lingers archived).

## My calls

- `archived_at` is recorded on the task from now on; older archived tasks show
  their creation date instead.
- Restore runs off the UI thread, as git work elsewhere does.
- The list is a panel/dialog opened from the sidebar entry, styled like the
  existing dialogs.

## Left to the builder

Type and module names, exact layout, sort order (most recently archived
first), test layout.
