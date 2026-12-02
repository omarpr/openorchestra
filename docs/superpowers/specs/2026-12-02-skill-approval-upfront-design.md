# Approve the verification skill up front, and see it in place

Date: 2026-12-02. Status: approved by the owner, 2026-12-02 ("go for it").

## Intent

Owner: "verify stage requires a approval of a skill, can you make it more
prominent or ask for it from the beginning?" Today the verify stage stops
(NeedsYou, `Run::hold_for_skill`) when its verification skill isn't approved
as it is now, often hours into a run, and shows only a file path plus an
**Approve skill** button. A kept skill gains gotchas after every verify run,
so the next run usually stops again.

## Goals

1. **Ask at the start.** When a factory run starts (including an idea's item
   run when it starts), and its blueprint has a stage with `verifies: true`,
   the app checks `skill_to_review(worktree, store, key)`. If a review is
   due, the run shows a **"Verification skill needs your approval"** card at
   once, while the run keeps going. Approving it early records the approval
   (`approve_skill`, same fingerprint rule); if the skill is still the same
   when verify starts, verify starts without stopping.
2. **Show the skill in place.** The card (early) and the verify hold (late)
   show the skill's `SKILL.md` as its exact source (monospace, wrapped, in a
   scrollable box), never rendered as Markdown, so nothing the verifier reads
   (an HTML comment, say) is hidden; the path is plain text, never opened.
   Diff lines are shown as written too. When the
   owner approved an earlier version of the same source, show only what
   changed since that approval (added/removed lines), with "Show whole skill"
   to expand. For a repo's own skill with sibling files, list the folder's
   other files that changed since the approval (names only).
3. **Prominent.** The run list marks a run with a pending early approval
   (a small "Skill to approve" badge on its row; it is not "Needs you" until
   verify actually waits). **Approve skill** is the card's primary button.

## Non-goals / anti-goals

- Never auto-approve, never approve "gotcha additions" wholesale: the verify
  agent writes them and the approval is the guard. Approval still covers the
  exact content (fingerprint); if the content changes after an early
  approval (a stage agent edits the repo's skill in the worktree, or another
  run updates the kept skill), verify still stops and asks, as today.
- No change to how skills are prepared, fingerprinted or kept.

## Design

- **Snapshot of the approved content:** to show a diff, `approve_skill` also
  saves a copy of the approved `SKILL.md` (and, for a repo skill, a manifest
  of its folder's files with their hashes) beside `approved.json`, in new
  files (e.g. `<store>/<key>/approved-<source>.md` and
  `approved-<source>.files.json`). `approved.json`'s format is unchanged, so
  older builds (dev and release share the store) still read and write it.
  An older build approving without writing the snapshot only means the next
  card shows the whole skill instead of a diff (the snapshot's own hash must
  match the approved fingerprint to be used).
- **Early review state:** the pending early review is the app's live state
  for the run (rechecked on board refresh and when the card is shown), not a
  new run.json field; nothing older builds read changes. Approving from the
  early card uses `approve_skill` with the shown fingerprint; a changed
  skill since shown → the existing "changed since it was shown" handling.
- **Late hold** (`hold_for_skill`) is unchanged in behaviour; its card gets
  the same inline view.
- The card lives in the run pane, so it shows on the Factory page and in the
  task's Factory tab alike.

## Changelog

**Changed**: "A factory run asks you to approve its verification skill as
soon as it starts, so verify doesn't have to stop for it, and shows the
skill (or what changed in it since you last approved) right in the run."

## Left to the builder

- The diff presentation (a simple line diff is enough) and the size cap of a
  shown skill (the kept skill stops growing at 64 KB).
- Where the early check runs (run start, item start, and a board refresh for
  runs this build didn't start).
