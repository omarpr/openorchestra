# Images in task briefs

Status: design, approved by the owner on 2026-11-27 ("go"). Small change.

## Intent

A task's brief is often clearer with a picture: a screenshot of the bug, a
mockup of the screen. Today the New Task Brief is text only. The owner asked
for images in briefs; every agent on the task, factory stages included,
should be able to see them.

## Goals

- Drop image files onto the New Task Brief, or paste an image from the
  clipboard; each shows as a thumbnail under the Brief with a ✕ to remove it.
- On Create, the images are copied into `tasks/<slug>/attachments/` (task
  data, never the repo), names kept, `-2`, `-3`, … added on a clash.
- `brief.md` ends with an **Attached images** list of their absolute paths,
  so every agent sees them through the task context file.
- Codex tabs also get them as `-i <file>` with the first prompt, Pi tabs as
  `@<file>`; Claude Code reads them by path with its own read tool.
- Factory runs: the `request` input lists them under the request text, so
  every stage's prompt names them.
- Accepted: PNG, JPEG, GIF, WebP; at most 10 images, 20 MB each; a refused
  file gives a note naming it and why.

## Non-goals

- Editing attachments after the task exists.
- Images in places other than the New Task Brief.
- Committing images to the repo.

## Approaches

One sensible way: files in the task folder, paths in the brief (every agent
can read a path), plus the native attach flag where an agent has one. The
alternatives — inlining images into the prompt text (no agent takes that) or
committing them to the repo (pollutes the branch) — don't fit.

## Left to the builder

- GPUI drop and paste wiring (the terminal pane's `ExternalPaths` drop is the
  reference); thumbnail rendering size.
- Where the per-agent attach flags are added (the factory's `FirstTurn::Stage`
  and the plain first-turn path share the launch code).
