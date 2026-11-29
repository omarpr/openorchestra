# Factory milestone 5: verification and risk

Status: design, 2026-11-29. Follows milestone 4 (running unattended) on
`feat/software-factory`. Umbrella plan: `docs/plans/2026-11-26-software-factory.md`
→ "Verification and merge risk", Milestones → 5.

Lines marked **(my call)** were decided by the author, not the owner. The
owner chose, on 2026-11-29:

- a PR rated **high risk, or a UI change with no proof, stays a draft and its
  run goes to Needs you** with the reason; low and medium risk go ready as
  today (choice B);
- each repo's **verification skill is kept by openOrchestra**, outside the
  repo, and handed to the agents at launch; a repo that has its own skill
  uses that one instead (choice B);
- proof and risk come from **a new `verify` stage** after self-review passes
  and before the catch-up step (approach 2);
- a held item of a split idea **does not stop the chain**: it is flagged in
  Needs you and the items after it keep building (choice A);
- when commits land after verify on a UI change, **verify runs again
  automatically** before the PR is marked ready (choice C).

## Intent

The factory exists to hand the owner pull requests worth reading. Its
anti-goal is the slop cannon: PRs nobody trusts enough to open. Today a
Request to Ready PR run is reviewed by a second agent and passes CI. Nobody
has seen the change work, though, and nothing says how risky the merge is.
Milestone 5 makes every factory PR carry two things:

- **proof** that the change works on the running app: screenshots or a short
  video, or a stated "no UI change";
- **a merge-risk verdict**: low, medium or high, with the reasons.

Unproven or high-risk work never goes ready by itself.

## Goals

- A **`verify` stage** in both built-in workflows. A fresh agent starts the
  app, walks the change, saves proof, and rates merge risk.
- A **per-repo verification skill**: how to start this app, walk a change and
  record proof, plus gotchas the agents add over time. openOrchestra keeps it
  and writes the first draft from a template on the repo's first verify run.
- **Warp's merge-risk skill** bundled (MIT) and used for the verdict.
- **Proof in the PR**: the app attaches the proof files with `gh --attach` and
  puts the risk report in the PR body.
- **The hold rule** (owner's choice B) at handoff.
- **Risk and proof shown** in the Factory view's run rows and the run header.

## Non-goals

- Profiling or performance proof. The merge-risk skill asks for it on
  performance-sensitive changes. Here it is only a reason in the report.
- Before-and-after proof as a requirement. The template asks for it when the
  base branch can run cheaply **(my call)**.
- iOS simulator or Android emulator proof. Two runs would fight over one
  device until the `docs/TODO.md` item "Give each task its own simulator or
  emulator" lands. The skill may still describe one by hand.
- A UI for editing the verification skill. It is a Markdown file the stage
  record links to.
- Committing the skill to the repo (owner's choice B).
- Changing the independent review. It came in 2b as `self_review` on the
  other agent, and its verdict can already differ from the implementer's.

## Anti-goals

- **Proof that proves nothing.** A screenshot of the app's home page for a
  change three screens deep fails the point. The stage must walk to the
  changed behaviour and caption each file with what it shows.
- **Proof in the repo's history.** Proof files never get committed. They live
  in the worktree's `.harness/proof/` and reach GitHub only as attachments.
- **A gate the owner can't get past.** A held PR always offers Mark ready.

## Constraints found in the code

- `deliver_plan` in `crates/harness-app/src/workspace/factory.rs` decides at
  handoff whether to open a draft, mark the PR ready, or leave it a draft. It
  already holds on a failed review, on `no_ci_stacked`, and on commits after
  the green CI run. The hold rule joins those checks. It differs in one way:
  a held run goes to NeedsYou instead of finishing.
- `create_pr` (forge `CreatePrRequest`, `gh pr create`) takes no attachments
  today. gh 2.106.0 has `--attach '<file>#<alt>'` on `gh pr create` and
  `gh pr edit`: up to 50 files, images or video. If some uploads fail, gh
  still creates the PR.
- Task images already reach agents as copies in the worktree's
  `.harness/attachments/` (7b3600f). Skills and proof use the same `.harness/`
  folder, so Codex's worktree-only sandbox can read and write them.
- Saved workflow copies keep the stages they were saved with. M4 did the same
  for `resolve_conflicts`. Only the built-ins gain `verify`.
- Codex under `guarded` runs in its workspace-write sandbox. That sandbox may
  refuse a dev server's port or a browser. The verify stage runs on the
  task's own agent, which is usually Claude Code. A Codex verify that can't
  start the app reports `could_not_run`, and that counts as no proof.

## Approaches

1. **Fold it into existing stages.** Implement captures proof and
   self-review rates risk. No new stages. But the implementer proves its own
   work, and self-review usually runs on Codex, whose sandbox can block the
   app. Rejected.
2. **A new verify stage after self-review, before sync_base.** A fresh agent
   proves the change and then rates risk with the proof in hand. A broken
   app goes back to code-review fixes before any PR exists. **Chosen by the
   owner.**
3. **Verify after the PR opens, beside CI.** Faster, but the PR sits without
   proof for a while, and a broken app is found after the PR is public.
   Rejected.

## Design

### The verify stage

An agent stage, `verify`, on the task's agent (`agent` left unset)
**(my call)**, effort high **(my call)**. Its inputs are the request, triage,
spec, plan, implement, the latest review, and the repo's skill paths. When a
broken app came back from fixes, they also include the latest
code_review_fixes outputs.

It:

1. reads the verification skill and the merge-risk skill named in its
   prompt;
2. decides whether the change touches anything a person sees (`ui_change`);
3. if it does:
   - starts the app as the skill says, on the port the app hands it;
   - walks to the changed behaviour;
   - saves screenshots or a short video under `.harness/proof/`, each with a
     caption saying what it shows;
4. stops anything it started;
5. rates merge risk with the merge-risk skill, using the proof;
6. writes the skill's first draft when the repo had none (see below), and
   lists any new gotchas.

Outputs:

- `ui_change`: `yes` or `no`, with a one-line reason.
- `works`: `works`, `broken` (the change does not do what it should on the
  running app), or `could_not_run` (the app would not start: missing
  secrets, services, or sandbox refusal).
- `proof`: a JSON list of `{"path", "caption"}`, with paths relative to the
  worktree and under `.harness/proof/`. `[]` when there is none.
- `problems`: a JSON list `{"problem", "fix"}` for a broken result; `[]`
  otherwise. It isn't called `findings`, because the PR body's review notes
  take the latest `findings` of any stage **(my call)**.
- `risk`: `low`, `medium` or `high`.
- `risk_report`: the merge-risk report in the skill's Markdown format.
- `gotchas`: a JSON list of short lines worth adding to the skill; `[]` when
  there are none.

Routes:

- **Request to Ready PR:**
  - `broken` goes to `code_review_fixes`, which routes back to
    `self_review` and then `verify` again. Its existing two-round cap still
    stops the run.
  - Anything else goes to `sync_base`.
- **Request to PR:** `verify` sits between implement and handoff, with one
  route to handoff. Its PRs stay drafts anyway, so there the verdict and the
  badges are the whole signal. A `broken` result shows in the PR body
  **(my call)**.
- Split items run `verify` like any other run, against their own branch.
- **Verify again (owner's choice C).** The app records the worktree's commit
  when a verify attempt finishes. That record comes from the app, not from
  the agent's outputs. At handoff in Request to Ready PR, if `ui_change` was
  `yes` and the head is no longer that commit (ci_fixes or resolve_conflicts
  committed since), the run goes back to `verify`. From there it follows the
  same path as before: sync_base (no rebase, the branch is pushed), create_pr
  updating the open PR's proof, monitor_ci, then handoff. `verify` has
  `max_rounds: 3` **(my call)**. When the cap is reached, the hold rule holds
  the PR as "Changed after verification". In Request to PR, verify is the
  last stage before handoff, so this case can't arise.

`code_review_fixes` gains a `verify` input: the latest verify problems. Its
prompt fixes those findings the same way it fixes the review's.

### The verification skill

- **Where it lives:** `~/.openorchestra/factory/repos/<repo key>/verify/SKILL.md`.
  The repo key is derived from the repo's main worktree path, the same key the
  app uses elsewhere for a repo, if one exists **(my call)**.
- **A repo's own skill wins.** The app looks for
  `.agents/skills/<name>/SKILL.md`, `.claude/skills/<name>/SKILL.md` or
  `skills/<name>/SKILL.md`, where the name is `verify-ui`, `ui-verification`
  or `verification`. If one exists, the app hands that file instead and adds
  no gotchas to it, because the repo owns it **(my call)**.
- **Handing it over:** at the verify stage's launch, the app copies the skill
  and the bundled merge-risk skill into the worktree's `.harness/skills/`.
  The prompt names both paths. These are copies, so nothing an agent edits
  there changes the kept skill.
- **First run:** when no skill exists, the app writes the template into
  `.harness/skills/verify/SKILL.md`. The stage is told to complete it as it
  learns the app: start command, port variable, login or seed steps, how to
  reach a screen, how to capture.
- **Saving a draft:** when the stage finishes with `works` = `works`, the app
  saves the completed file as the repo's skill. It saves only when the file
  still has the template's sections and is under 64 KB. A draft from a
  `broken` or `could_not_run` result is not kept, so a wrong start command
  can't stick **(my call)**.
- **A kept skill that never worked:** the app records whether a verify run
  has ever reached `works` with the kept skill. Until one has, a later run
  that reaches `works` replaces the skill with its completed copy
  **(my call)**.
- **Discarding a skill:** the verify stage record offers Discard skill, which
  moves the kept file to `factory/deleted/`. The next run drafts it again.
  Editing it in the app stays a non-goal **(my call)**.
- **Gotchas:**
  - When the stage finishes, the app appends each new line from `gotchas`
    under the skill's `## Gotchas` heading.
  - It skips exact duplicates and lines over 300 characters, and adds at most
    10 lines per run **(my call)**.
  - These lines are later handed to agents that may run unattended. That is
    the same trust as the repo's own code, which the same agents already
    read, so the cap is about size, not trust.
- **The template** ships in the factory crate. It covers:
  - start the app on `$PORT` (the app passes a free port in the prompt, so
    two runs don't collide);
  - wait until it is up;
  - walk to the change;
  - capture: a headless browser such as `npx playwright screenshot`, or a
    recorded video for flows;
  - caption each file;
  - stop the app;
  - prefer before-and-after when the base branch runs cheaply;
  - never paste secrets into proof.
- **Seeing it:** the verify stage record shows the skill's path, with a link
  that opens it. Editing is by hand.

### The merge-risk skill

- Warp's `merge-risk` SKILL.md (MIT, crediting Matt Pocock's MIT `pr` skill)
  is bundled in the factory crate with both licence notices in the file.
- It scores five criteria: alignment, impact, verification, rollback cost and
  error detection. The result is low, medium or high.
- The verify prompt tells the agent to use its output format for
  `risk_report`. A UI change with no proof scores "Verification: poor" by the
  skill's own rule.

### Proof in the PR

- **create_pr** passes each proof file as `--attach '<path>#<caption>'`.
  - Up to 50 files; any beyond that are named in the body as not attached.
  - The body gains a `## Proof` section, listing each caption or "No UI
    change: <reason>", and a `## Merge risk` section with `risk_report`.
- **Missing or bad files:** a proof path that is missing, outside
  `.harness/proof/`, or not an image or video is left out and named in the
  body. It doesn't count as proof **(my call)**.
- **A run whose PR is already open** (a Retry of verify after create_pr) uses
  `gh pr edit --attach` and replaces the two sections in the body. The path
  back runs through sync_base, which already skips the rebase for a branch
  that has been pushed (M3 ruling R12), so a Retry never rewrites a public
  branch. A `broken` result on Retry reopens the fix loop on the draft as
  usual **(my call)**.
- **A partial upload:** gh exits non-zero when some attachments fail but
  still prints the PR's URL. The app takes the URL, and the files that
  didn't upload count as not attached.
- **An old gh:** the app's existing preflight (`crate::preflight`) gains a
  check of `gh pr create --help` for `--attach`. If gh
  is too old, the proof is listed in the body as not attached, the run is
  held under the rule below, and the note names the gh version needed.

### The hold rule

At handoff in Request to Ready PR, after the existing checks pass (review
passed, CI green on the current commit) and after any re-verify above, the
PR goes ready only if all of these are true:

- `risk` is low or medium;
- `ui_change` is `no`, or `works` is `works` and at least one proof file
  reached the PR;
- the head is still the verified commit, whenever `ui_change` is `yes`.

Otherwise the PR stays a draft and the run is **held**. A held run has one
reason:

- "Merge risk high";
- "No proof of the UI change";
- "The app could not run for verification";
- "Proof could not be attached";
- "Changed after verification".

**How a held run is kept** **(my call; it serves the owner's choices B and
A at once)**:

- The run finishes as `Completed` and carries a saved `held` reason.
- The Factory view lists a held run under **Needs you**, with the reason,
  and it is counted there in the morning summary.
- The owner is notified as for any NeedsYou.
- Because it is `Completed`, the chain of a split idea carries on past it
  (owner's choice A). It also takes no slot.

**Split items.** Stacked items 2 and up stay drafts today because CI can't
run on a stacked PR (`no_ci_stacked`). The hold rule is checked for them
too, before that check, so a high-risk or unproven item 3 is flagged in
Needs you like any other. Its PR was going to stay a draft anyway.

The record of a held run offers:

- **Mark ready**: the app runs `gh pr ready`, clears `held`, and notes that
  the owner marked it ready.
- **Dismiss**: clears `held` and leaves the draft as it is.
- **Retry**: the run goes back to verify. For a split item, Retry is offered
  only while nothing else in its chain is building, the same guard as the
  manual Push refusal (M3 ruling R14). A fix on a lower item afterwards needs
  Restack, as today.

A `broken` app is not a hold. It goes through the fix loop, and if that
loop's cap stops the run, the run fails and the chain parks, as any failure
does today.

A run with no verify stage (an older saved workflow) is not held by this rule
**(my call)**.

### What you see

- **Factory view run rows:** the existing PR text gains risk and proof, as in
  the umbrella plan: `PR #212 draft · risk low · proof ✓`. Proof shows as
  `proof ✓`, `no UI change`, or `no proof`. Risk high is in the warning
  colour. Nothing else is added, because the view is already crowded (owner
  feedback, M3).
- **Run header:** the same two words.
- **Task tile:** shows "risk high" only when the risk is high, next to the PR
  badge **(my call)**.
- **Verify stage record:**
  - the captions, with thumbnails that open the files;
  - the risk report;
  - the skill link;
  - which gotchas were added.

### Restart and stop

- Verify is an ordinary agent stage, so M4's restart, limit, stall and
  unattended handling apply as they are.
- Stop or a failed verify leaves `.harness/proof/` in place. The next attempt
  clears it at launch **(my call)**.
- A dev server the agent left running is the agent's to stop. The app
  doesn't track it.

## Left to the builder

- The exact prompt text of `verify.md` and the template, within the rules
  above.
- Thumbnail size and layout in the stage record.
- How the repo key is formed, if no existing key fits.
- Which proof extensions count as image or video. At least png, jpg, gif,
  webp, mp4, mov, webm.

## Done when

- A UI request on bible-adventures (a web app) runs through Request to Ready
  PR. The first run writes the repo's skill, the PR carries captioned
  screenshots and a merge-risk report, and with risk low or medium it is
  marked ready.
- A run whose verify finds the app broken goes through a code-review-fixes
  round and verifies again.
- A run rated high stays a draft in Needs you. Mark ready marks it.
- In a split idea, a held item 1 doesn't stop items 2 and 3 from building.
- A CI fix after verify on a UI change makes verify run again before the PR
  goes ready.
- A docs-only request records "no UI change" and goes ready without proof.
