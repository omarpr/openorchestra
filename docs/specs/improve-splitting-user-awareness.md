# Improve splitting user awareness (OO-8)

Linear: https://linear.app/minmaxing/issue/OO-8/improve-splitting-user-awareness

Visual mockups of every option: https://claude.ai/artifact/Q6cvZkqzJWFR7V9kqGWwtS
(text versions are below, so this spec stands on its own).

## Problem

When the factory plans an idea as several pull requests, the user finds out
only after the fact: the sidebar row reads `split into 4 items` and the items
below it read `held after item 1`. Nothing said the work would be split, why
it was split or how to keep it as one pull request.

The requester wants three things:

1. To know, before it happens, what will be split and into what.
2. To know why it is split.
3. To be able to choose not to split.

They asked for alternatives as mockups. Three options are drawn below; this
spec is written for the recommended one (Option A). If another option is
chosen, the spec is revised before anything is built.

### How it works today

- The spec stage picks `next: plan` when it thinks the work "needs several
  pull requests". It gives no reason, and the spec card only says
  `Approve starts plan`.
- The plan stage (`split: implement`) always waits for approval on an idea
  (`Run::needs_approval`, `crates/factory/src/run.rs`). Its card lists the
  items and the coverage table, then says `Approve starts implement`. It never
  says the work will be split.
- The sidebar row (`factory_list.rs`, `RowAction::Approve`) and the task's
  factory bar (`center.rs`, `FactoryBarAction::Approve`) both offer a one-click
  **Approve**. On a plan that splits the idea without the user seeing the
  plan. This is the most likely way the split in the screenshot happened.
- Approving always calls `Run::split` (`Step::Split`). There is no way to
  build the plan as one pull request.

## Behavior (Option A, recommended)

### The plan card

When an idea's plan waits for approval, its card shows a split summary above
the outputs:

```
plan is waiting for your approval

┌ Builds as 4 pull requests, one after another ─────────────────────┐
│ Why several: the shared stage launch must land before each new    │
│ agent can use it, and each agent's support is reviewable alone.   │
│ Each PR starts once the one before it is open. Prefer one PR?     │
│ Build as one PR builds the whole plan in a single pull request.   │
└────────────────────────────────────────────────────────────────────┘
Review the plan below. Split into 4 PRs builds the items one after
another; Build as one PR builds the whole plan in one pull request;
Send feedback runs plan again with your note.

items      1. Shared stage launch and Antigravity in the factory ...
coverage   (table, as today)
plan_path  docs/plans/...

Feedback [                                                  ]
              [Send feedback]  [Build as one PR]  [Split into 4 PRs]
```

- The summary's title is `Builds as N pull requests, one after another`.
- `Why several: <reason>` shows the plan's new `split_reason` output. When the
  output is missing or blank (a custom workflow, or a run that started before
  this change), the line is left out; everything else still shows.
- The actions line replaces today's `Approve starts implement` text for a
  split stage, as above.
- Buttons, left to right: **Send feedback** (unchanged), **Build as one PR**
  (secondary), **Split into N PRs** (primary, where **Approve** is today).
- **Split into N PRs** does what Approve does today: it splits the idea into
  N item runs.
- **Build as one PR** approves the plan without splitting. The idea itself
  goes on to the plan's next stage (`implement`) as an ordinary run, with the
  plan as context, and ends in one pull request.
- A plan with exactly one item shows no summary box, says
  `Approve builds the plan in one pull request` and has one primary
  **Build as one PR** button. Approving it builds one PR on the idea; it is
  never split into a single item.

### The sidebar row and the task bar

While an idea's plan waits for approval:

```
OO-7
omar-harness · plan ready: 4 PRs or one                   [Review]

Factory: plan is ready for approval: 4 PRs or one         [Review]
```

- The row line reads `plan ready: N PRs or one` (with one item:
  `plan ready: one PR`).
- The row button and the task bar button are **Review**, never **Approve**.
  Review opens the run's record at the plan card, as it does today for a stage
  with open questions. Nothing splits from a row or the bar.

### After a split

```
OO-7                                                   37m total
omar-harness · split into 4 PRs, one at a time
  1 · Shared stage launch and Antigravity · running implement
  2 · Antigravity in the Review overview · waits for 1
  3 · Muse and OpenCode in the factory · waits for 2
  4 · Kimi in the factory · waits for 3
```

- The idea line reads `split into N PRs, one at a time` while it builds and
  `built in N PRs` once done (today: `split into N items`, `built in N items`).
  The run header pill uses the same words.
- Hovering the idea line shows `Why several: <reason>` when the plan gave one.
- A held item reads `waits for K` (today: `held after item K`), in the item
  line and the row line.
- The note after a split reads
  `‘<task>’: the plan is split into N PRs, built one after another.`

### After Build as one PR

The idea is an ordinary run: the row shows `implement · 4m` and later the PR,
exactly like a run that never had a plan. The note reads
`‘<task>’: the plan is built as one pull request.`

### Edge cases

- Custom workflows: any stage with `split:` gets the same card and guard. A
  workflow whose split stage does not declare `split_reason` just has no
  "Why several" line.
- Runs that started before this change keep their blueprint snapshot, so
  their plan has no `split_reason`; the card still shows the summary and both
  buttons.
- The choice exists only while the plan waits for approval. Once items are
  split there is no "merge back"; Stop and a new run remain the way out.
- Build as one PR on a plan whose items no longer read (should not happen:
  the plan is checked when it finishes) routes on anyway; it does not need the
  items.
- Items run with every approval off and never reach a split stage's
  approval (unchanged), so the card and guard apply only to ideas.

## Approach

### Factory crate (`crates/factory`)

- `blueprints/default/blueprint.yaml` and `blueprints/ready-pr/blueprint.yaml`:
  add a plan output
  `split_reason: why this work is several pull requests and not one, in one or two sentences for the requester.`
  Update the plan stage's `about` to say it waits for you to split it or build
  it as one pull request.
- `blueprints/default/stages/plan.md`: in step 8, ask for `split_reason`. When
  the work fits one pull request, return one item and say so in
  `split_reason`.
- `blueprints/default/stages/implement.md`: add to step 1: "When a `plan`
  input is given and no `item` input, build every item of the plan in this
  one pull request, in order."
- `src/run.rs`:
  - New `Run::approve_as_one(&mut self, bp, now) -> Step`. Only for an idea
    (`parent` is `None`) awaiting approval of a split stage
    (`awaiting_split`); otherwise `Step::Park`, changing nothing. It routes to
    the Done result's `next` with the existing `route`, as `approve` does for
    a stage that does not split. No new `RunState` variant, no new field and
    no new result shape: dev and release builds share the run files.
  - `Run::approve` on a split stage whose plan has exactly one item routes on
    like `approve_as_one` instead of returning `Step::Split`.
  - A public helper the app can share, for example
    `pub fn plan_items(run) -> Option<Vec<PlanItem>>`, reading the awaiting
    plan's items (reuse `split_items`/`parse_items`).
- Tests in `run.rs`: Build as one routes to implement and leaves the idea
  unsplit; it parks for a run not awaiting a split stage and for an item; a
  one-item plan's Approve routes on; a several-item plan's Approve still
  returns `Step::Split`; the implement attempt after Build as one gets the
  plan outputs as its `plan` input.

### App (`crates/harness-app`)

- `workspace/factory_board.rs`:
  - `review_brief`: for a split stage of an idea, add a split summary to
    `ReviewBrief` (for example `split: Option<SplitSummary { items, reason }>`)
    and set `actions` to the new wording above. Leave `moves_on_when` alone.
  - A helper such as `awaits_plan_review(bp, run) -> bool` (an idea awaiting
    approval of a split stage). `row_action` returns `RowAction::Review` for
    it, as it does for open questions.
  - `row_line` for `AwaitingApproval` at a split stage of an idea:
    `plan ready: N PRs or one` / `plan ready: one PR`.
  - `idea_state_text`: `split into N PRs, one at a time` and
    `built in N PRs`. `item_line` and `row_line` for `Held { on }`:
    `waits for K`.
  - A function that reads the idea's `split_reason` from its latest Done
    split-stage attempt, for the tooltip.
- `workspace/factory.rs`:
  - `factory_bar_text`: `FactoryBarAction::Review` and the
    `: N PRs or one` suffix for an idea awaiting a split stage.
  - New `factory_approve_as_one(run_id, window, cx)`, like `factory_approve`
    but calling `Run::approve_as_one`; it saves the run, applies the step and
    sets the "built as one pull request" note.
  - The split note's wording (`factory_split`).
- `workspace/ui/factory_record.rs`:
  - `render_factory_review`: draw the split summary box (title, optional
    `Why several:` line, the explanation line) above the items.
  - `render_factory_controls`: for a split stage of an idea, add
    **Build as one PR** (`factory-record-build-as-one`) and label the primary
    `Split into N PRs` (one item: only **Build as one PR**, primary, wired to
    the ordinary approve).
- `workspace/ui/factory_list.rs`: tooltip with `Why several: <reason>` on an
  idea row's line when there is a reason.
- `workspace/ui/factory_view.rs`: the header pill follows `idea_state_text`
  (no code change beyond its test string).
- Update the tests that assert the old strings (`split into 3 items`,
  `built in 3 items`, `held after item 2`, the plan brief's actions line).
- `CHANGELOG.md`: a line under Unreleased, Changed.

## Decisions

- **Where the user decides: on the plan card (Option A).** Assumption,
  recommended; the requester picks in the open questions. The plan card always
  waits for approval on an idea, whatever the run's approval marks say, so it
  is the one place a split can never slip past. The spec card can be switched
  off per run.
- **What "don't split" does: Build as one PR**, one implement run on the idea
  that builds the whole plan. Assumption. Send feedback still exists for
  "split it differently".
- **Where the reason comes from: a new plan output `split_reason`.**
  Assumption. It is read from the idea's plan attempt, so it needs no new
  persisted field.
- **No one-click split.** The row and bar show Review for an idea's plan.
  Assumption, following the open questions precedent.
- **One-item plans are never split.** Assumption.
- **Wording: "PRs" instead of "items"** on the idea line, the held line and the
  split note. Item numbers stay. Assumption. All new text follows the app's
  house style: no em-dashes and no Oxford commas.
- **No editing items on the card** (merge or drop one before approving).
  Assumption: out of scope; Send feedback covers it.
- **The choice exists only before the split.** Assumption: no un-split once
  items exist.
- **Splitting stays automatic in the spec stage** (it still picks `plan`); the
  user now confirms it on the plan card. Assumption, unless Option C is chosen.

### Alternatives (mockups on the canvas linked above)

**Option B: choose on the spec card, before a plan is written.** When the
spec stage routes to `plan`, its card says why and offers to skip planning:

```
spec is waiting for your approval
┌ The spec asks for several pull requests ──────────────────────────┐
│ Why: four agents each need their own launch and Review overview   │
│ support; one PR would be hard to review.                          │
│ Plan the PRs runs the plan stage, which proposes the split for    │
│ you to approve. Build as one PR skips it.                         │
└────────────────────────────────────────────────────────────────────┘
              [Send feedback]  [Build as one PR]  [Plan the PRs]
```

Saves a plan run when you already know you want one PR, but it needs a new
spec output for the reason, cannot show which PRs yet and does nothing when
spec approval is off. It would sit on top of Option A's plan card guard, not
replace it.

**Option C: one PR unless you choose to split.** Option A's card with the
default flipped: **Build as one PR** is primary and **Split into N PRs**
secondary; the spec prompt could also be told to route to `plan` only for work
too big for one review. Safer, but every multi-PR idea needs one more
deliberate click.

## Validation

- [ ] An idea's plan card shows `Builds as N pull requests, one after another`,
      the `Why several:` line when `split_reason` is given and the new actions
      line; without `split_reason` the rest still shows.
- [ ] The card offers Send feedback, Build as one PR and Split into N PRs; a
      one-item plan offers only Build as one PR.
- [ ] Split into N PRs splits as Approve did (N item runs, item 1 queued, the
      rest waiting).
- [ ] Build as one PR moves the idea to implement as one run with the plan as
      its `plan` input; no item runs are made; the run ends in one PR.
- [ ] Approving a one-item plan routes on with no split.
- [ ] The sidebar row and the task bar show Review (not Approve) for an idea
      waiting on its plan, and the row reads `plan ready: N PRs or one`.
- [ ] A split idea reads `split into N PRs, one at a time` (then
      `built in N PRs`); its hover shows the reason; held items read
      `waits for K`.
- [ ] Both built-in blueprints declare `split_reason`; `plan.md` asks for it;
      `implement.md` says to build the whole plan when there is no `item`.
- [ ] `Run::approve_as_one` parks for anything but an idea awaiting a split
      stage, and adds no `RunState` variant or run field.
- [ ] Runs from before the change (no `split_reason` in their snapshot) show
      the card and both buttons.
- [ ] All new strings have no em-dashes and no Oxford commas.
- [ ] `cargo test -p factory` passes; `harness-app` builds and its tests pass
      when run from `crates/harness-app` (the root workspace skips it). No
      `cargo fmt` over `harness-app`.
- [ ] `CHANGELOG.md` has an Unreleased line for the change.
