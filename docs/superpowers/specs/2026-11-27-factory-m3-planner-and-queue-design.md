# Factory milestone 3: the planner and the queue

Status: design, 2026-11-27. Follows milestones 2, 2b and the workflow editor on
`feat/software-factory`. Umbrella plan: `docs/plans/2026-11-26-software-factory.md`
→ "How a big idea's items run", "Big ideas", Milestones → 3.

Lines marked **(my call)** were decided by the author, not the owner. The
owner chose, on 2026-11-27: a big idea becomes **a stack of draft PRs, one
per item** (choice A); **each item starts at implement**, and the owner
approves only the plan (choice A); a chain lives in **one task, one
worktree, one branch per item** (approach 1).

## Intent

Today the factory turns one request into one PR. A request too big for one
PR either becomes one huge PR, which nobody reviews well, or the owner splits
it by hand. Milestone 3 lets the factory split it: a planner turns the
approved spec into a short ordered list of items, the owner approves the
list once, and the factory builds the items one after another overnight,
each as its own small draft PR stacked on the one before. A cap on active
runs keeps several ideas from swamping the machine.

## Goals

- A **plan** stage that turns an approved spec into ordered items and shows
  which item covers each requirement of the spec.
- A **split**: after the owner approves the plan, each item becomes a child
  run that starts at **implement**, in order.
- **Stacked PRs**: item *k*'s draft PR is based on item *k−1*'s branch.
- **A failed or parked item holds the items after it**; other ideas keep
  running.
- **A cap on active runs** (default 3) with a first-in, first-out queue.
- **Catch up with the base branch** before a PR opens, in Request to Ready PR
  (from the owner's reading-list review).
- Three prompt-only improvements from the same review: implement reproduces a
  bug with a failing test first; self-review checks the result against the
  original request; implement updates docs and the changelog when the repo
  keeps them.

## Non-goals

- Running items in parallel (the umbrella plan keeps it for later, for items
  the planner marks independent).
- Restacking automatically. A **Restack** button does it on demand.
- Merging any PR.
- Resolving rebase conflicts with an agent (a conflict stops the run for the
  owner; milestone 4 may hand it to an agent).

## Anti-goals

- **A stack built on a broken base.** An item never starts until the item
  below it finished; a failed item holds everything above it.
- **Items that drift from the plan.** Each item's request is the approved
  plan's text for it, not a re-interpretation.
- **The queue starving a waiting owner.** Runs waiting for the owner don't
  hold a slot.

## Approaches (owner picked 1)

1. **One task, one worktree, one branch per item.** Items run one at a time
   in the task's worktree, each on a new branch cut from the previous item's
   branch. *Picked*: the chain is sequential anyway, and the sidebar stays
   one row per idea.
2. A child task per item, each with its own worktree: heavier, but the shape
   parallel items would need later.
3. One task with a worktree per item: parallel-ready without sidebar rows,
   but tasks can't hold several worktrees of one repo today.

## The plan stage

- A new agent stage **plan**, added to both built-in workflows after spec.
  Spec gets two routes: `implement` (the spec fits one PR) and `plan` (it
  needs several) **(my call)**; triage's existing complexity output informs
  the choice.
- `approval: true` on plan. Feedback reruns it, like spec.
- **Outputs:**
  - `items`: a JSON list, in build order, each `{ "title", "goal",
    "done_when", "files" (optional) }`. Each item must be one reviewable PR:
    small, testable on its own, and leaving the code working.
  - `coverage`: a JSON list mapping each requirement of the spec to the item
    numbers that deliver it; a requirement with no item is listed with `[]`.
    This is the "nothing dropped" check from the reading list.
  - `plan_path`: the committed plan document, relative to the repo root.
- The approval card shows the items as a numbered list and the coverage as a
  table; an uncovered requirement is shown in the warning colour **(my
  call)**.

## Split

- A new blueprint key on an agent stage: `split: <stage>` (here `split:
  implement`). It requires `approval: true` and an `items` output; the
  target must be an agent stage of the same workflow. Validation rejects
  anything else.
- When a split stage's attempt is approved, the run (the **idea**) does not
  route on; it creates one **item run** per entry in `items`, in order, and
  waits. The idea run's state is a new `Split { items: N }`.
- Item runs:
  - Share the idea's task, worktree and workflow snapshot (a copy of the
    idea's snapshot, written for each item).
  - Carry `parent: <idea run id>` and `item: k` (1-based) in `run.json`
    (`#[serde(default)]`).
  - Start at the split target (implement). Their `request` input is the
    item's title, goal and done-when; inputs naming earlier stages
    (`triage`, `spec`, `plan`) read the idea's outputs **(my call: a run
    reads a missing stage's outputs from its parent)**.
  - Run the rest of the workflow normally (review loops, PR, CI, handoff).
- Only one item of a chain runs at a time. Item *k+1* is queued when item *k*
  completes.
- **Hold:** when an item fails or waits for the owner, the items after it
  wait as `Held { on: k }`. Retry or an answer on item *k* moves the chain on
  when it completes. Stop on the idea stops the current item and drops the
  queued ones **(my call)**.
- The idea run is `Completed` when its last item completes, `Failed` if the
  owner stops it.

## Branches and stacked PRs

- The idea's task branch (for example `feat/big-idea`) holds the triage,
  spec and plan commits. Item *k* works on `<task branch>-<k>`, created by the
  app just before item *k* starts: item 1 from the task branch's head, item
  *k* from item *k−1*'s branch head. The app switches the worktree to it
  (`git switch -c`); the tree is clean because the item before committed
  everything **(my call)**.
- Each item's PR (`open_pr` or `deliver`) is based on the branch below it:
  item 1 on the repo's default branch; item *k* on `<task branch>-<k−1>`.
  The PR body starts with "Part *k* of *N* of ‘<idea>’", links the PR below
  and the plan document.
- **Restack** (a button on the idea in the Factory view): for each item
  above a branch that changed or was merged, rebase it onto the new head of
  the one below (or the default branch once the one below merged), in order,
  and push with `--force-with-lease`. A conflict stops at that item with a
  note naming the files; nothing above it is touched **(my call)**.

## Catching up with the base branch

- A new app job `does: sync_base`: fetch, then rebase the branch onto its
  base (the item's base branch for an item, else the remote's default
  branch). Already up to date is a no-op. One route; a conflict fails the
  run with `the branch conflicts with <base>: <files>; resolve it and
  Retry` and leaves the worktree with the rebase aborted (clean).
- Request to Ready PR gets a `sync_base` stage before `create_pr` **(my
  call)**. Request to PR is unchanged.

## The queue and the cap

- **Active** = a run in `Running` (an agent or the app working). Runs
  waiting for the owner (`AwaitingApproval`, `NeedsYou`), `Held`, `Queued`,
  `Split`, `Failed` and `Completed` don't count. Nor does a run whose
  current stage is a `watch_ci` job: a CI wait can last up to two hours and
  uses no agent (owner's decision, 2026-11-28). Answers, corrections and a
  stalled agent resuming go straight to the open agent without a slot.
- `prefs.factory_max_active`, default 3, set in Settings → Factory
  **(my call)**.
- A run that would start while the cap is full is `Queued` (a new state,
  with the time it was queued). When a slot frees, the oldest queued run
  starts. This covers new runs from New Task, items of a chain, and runs
  resumed after an answer or approval **(my call: resuming after the owner
  acted also waits for a slot, so the cap holds)**.
- The Factory view lists queued runs in a **Queued** group with their place
  in line.

## Prompt improvements (reading list)

- implement: "If the request reports a bug, first write a test that fails
  because of it, then fix it."; "Update the docs and the changelog if the
  repository keeps them."
- self_review: "Check that the change does what the original request asked,
  not only what the spec says."

## The Factory view

- An idea row shows its items under it, indented: `1 · title · PR #12
  ready`, `2 · title · running implement`, `3 · title · held`.
- Choosing an item shows its own graph and record (as any run); choosing the
  idea shows its triage, spec and plan and the item list with **Restack**.
- The plan's approval card: numbered items, coverage table, Approve / Send
  feedback.

## Errors and edge cases

- The plan returns zero items or one item: zero fails the stage ("the plan
  has no items"); one item is allowed (a small spec routed to plan by
  mistake still works) **(my call)**.
- More than 12 items: rejected with a correction asking for a shorter plan
  **(my call)**.
- The task branch or an item branch was deleted by hand: the item that needs
  it fails with a note; Retry recreates it from the branch below.
- App restart with items queued or held: the queue is rebuilt from the run
  files (queued time, hold, parent and item index are all in `run.json`).

## Testing

- Factory crate: `split` parsing and validation; the idea's `Split` state
  and item creation; inherited inputs; hold and release; queue order and
  the cap; branch names; the `sync_base` job's routing.
- App: branch creation and switching (temp git repos); PR base per item;
  Restack's order and its stop on conflict (temp repos); the queue across a
  restart.
- Live: on the sandbox repo, a request big enough for a 3-item plan; approve
  the plan; three stacked draft PRs appear in order; make item 2 fail and see
  item 3 held; Retry item 2 and the chain finishes. This is the milestone's
  "done when".

## Calls from the builder check (my calls)

- **Restack and the shared worktree:** Restack is offered only when no item of
  the idea is Running (the button says why otherwise) and runs in the task's
  worktree, returning it to the current item's branch after. Once the PR below
  an item merged, Restack also retargets that item's PR to the default branch
  (`gh pr edit --base`; the forge gains that call).
- **CI on stacked PRs:** many repos run `pull_request` CI only for PRs into the
  default branch. For items 2..N, "no checks" with workflow files present is
  not a failure: the item finishes with its PR left as a draft and the note
  "CI did not run on this stacked PR; it runs once the PR below merges", and
  the chain moves on. Item 1 keeps the normal rule.
- **An item's scope:** item runs get an extra input `item` (its title, goal
  and done-when, which is also their `request`) and `idea` (the idea's
  original request). implement's and self_review's prompts say: when `item`
  is present, build and review only that item; the spec is context. The
  self-review "original request" line means the item's text when there is an
  item.
- **Ready per item (owner's choice, 2026-11-27):** in Request to Ready PR,
  each item's PR leaves draft when its own review passed and its own CI was
  green, as for a single run; a stacked item whose CI could not run stays a
  draft with the note above. In Request to PR every PR is a draft, as today.
- **Next item after a draft:** an item whose deliver left its PR a draft
  (review not passed, new commits, stacked CI not run) still completes and
  releases the next item; the idea's row marks it.
- **Stop and Retry on an idea:** Stop marks the current item and every queued
  item "stopped by you" (their files are kept, so the queue rebuilds the same
  after a restart). Retry on a stopped idea resumes the chain at the stopped
  item; it never re-plans (that needs a new run).
- **Approvals:** plan's approval is locked on (New Task shows its tick checked
  and disabled); item runs start with every approval mark off, whatever the
  idea's marks were, so the stack builds unattended.
- **The workflow editor** gains `split` (agent stages: "After approval, split
  into items starting at: <stage>") and the `Sync with base` job, with the
  same validation as the loader.

## Left to the builder

- Rust shapes of the new states and fields; where the queue lives in the app.
- Exact prompt wording for plan within the rules above.
- How Restack detects "changed or merged" (head comparison, PR state).
