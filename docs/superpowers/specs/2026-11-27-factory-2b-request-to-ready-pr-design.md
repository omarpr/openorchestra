# Factory milestone 2b: the "Request to Ready PR" workflow

Status: design, 2026-11-27. Builds on milestones 1 and 2 (the stage runner
and the Factory view), both on `feat/software-factory`. Umbrella plan:
`docs/plans/2026-11-26-software-factory.md` → Milestones → 2b.

Lines marked **(my call)** were decided by the author of this design, not by
the project owner. The owner chose the workflow's stages and their order,
the name, the self-review on Codex, per-stage agent, model and effort, what
"Ready" means at the end (choice A below) and how the app's own stages are
described in a workflow (approach 1 below), in conversation on 2026-11-27.

## Intent

"Request to PR" hands the owner a draft PR that nobody has reviewed and whose
CI nobody has looked at. The owner then does that work by hand: reads the
diff, asks for fixes, waits for CI, fixes what broke. "Request to Ready PR"
moves that loop into the factory, so what the owner gets is a PR that a
second agent has reviewed and CI has passed, already marked ready for review.

The second agent is deliberately a **different** one, with a fresh context,
so the review is not the implementer grading its own work: Codex when the
task runs on Claude Code or Pi, Claude Code when it runs on Codex (the
owner's choice, `agent: other`).

## Goals

- A second built-in workflow, **Request to Ready PR**:
  triage → spec → implement → self-review → code-review fixes (loops back to
  self-review) → create PR → monitor CI → CI fixes (loops back to monitor CI)
  → handoff.
- **Choosing a workflow** when starting a run (New Task).
- **Agent, model and effort per stage**: a stage may name the agent that runs
  it, its model and its reasoning effort; left out, the task's agent and that
  agent's defaults apply. In Request to Ready PR, self-review runs on the
  other agent (Codex, or Claude Code on a Codex task).
- **App stages mid-run**: the app opens the draft PR after the review passes,
  pushes and watches CI, and at the end takes the PR out of draft.
- **Loops with a cap**: the review and CI loops stop after a set number of
  rounds and leave the run for the owner.
- "Request to PR" behaves exactly as today.

## Non-goals

- The workflow editor (its own milestone next; this design only keeps its
  choices expressible in the workflow file).
- Re-reviewing after CI fixes. CI fixes go straight back to monitor CI
  **(my call)**: a CI fix is usually narrow, and a second review loop after
  every red build would double the run's cost.
- Merging. The factory never merges.
- Reading CI logs from forges other than GitHub (the forge is `gh` today).

## Anti-goals

- **A PR marked ready that is not.** The PR leaves draft only when the last
  review passed and the last CI watch ended green for the pushed commit.
- **A loop that never ends**, burning agent time overnight. Every loop has a
  cap; the run-wide `MAX_ATTEMPTS` (20) still applies on top.
- **Agents pushing.** The rule from milestone 1 stands: agents commit, the
  app pushes and talks to the forge (Codex's sandbox has no network or
  credentials).

## What "Ready" means (owner's choice A)

When the review passed and CI is green, the handoff marks the PR **ready for
review** (`gh pr ready`). The app checks both itself: the latest review
attempt's `verdict` must be `pass` (an agent routing on past a failed
review leaves the PR a draft, "left the PR as a draft: the review did not
pass"), and the last CI watch must be green for the commit the worktree is
on **(my call, from the final review)**. When a loop hits its cap, the run **stops for the
owner** (Failed, with a reason naming the loop) and the PR, if one is open,
stays a draft. Retry on such a run starts one more round of the loop that
stopped.

## Approaches (owner picked 1)

1. **App stages name what they do.** A foreman stage carries `does:` naming
   one of the app's jobs, each with fixed outcomes the routes match on.
   Both workflows stay plain files; the editor can show the same choices.
   *Picked.*
2. Hard-code the new workflow's app stages by stage name. Less to build now,
   but custom workflows could not use the jobs, and the editor would have to
   undo it.
3. Let agents push, open the PR and read CI with `gh` themselves. No app
   work, but it breaks "agents don't push" and fails under Codex's sandbox.

## The workflow file

### New stage keys

On an **agent** stage (`worker: builder`):

| key | meaning |
|---|---|
| `agent:` | the agent kind that runs this stage: `claude-code`, `codex` or `pi` (the kinds the factory supports), or `other`: Codex when the task's agent is not Codex, Claude Code when it is (owner's choice, 2026-11-27). Left out: the task's agent. |
| `model:` | passed to that agent's model flag. Left out: the agent's own default. |
| `effort:` | passed to that agent's effort flag. Left out: the agent's default. |
| `max_rounds:` | how many attempts this stage may have in one run; the next one fails the run instead (see Loops). Left out: no per-stage cap. |

Each agent kind maps them to its own flags:

| kind | model | effort |
|---|---|---|
| Claude Code | `--model <m>` | `--effort <e>` |
| Codex | `-c model="<m>"` | `-c model_reasoning_effort="<e>"` |
| Pi | `--model <m>` | `--thinking <e>` |

The values are passed through as written; the agent rejects what it does not
know, and that shows in the stage's tab like any launch error **(my call)**.
The factory's existing refusal of an agent kind with a custom launch command
(Settings → agents; `factory_offered`'s `overridden`) stays, and extends to
every agent a workflow names: a workflow whose stage agent has a custom
command is refused before the run starts, naming the stage **(my call)**.

On a **foreman** stage (`worker: foreman`):

| `does:` | what the app does | outcomes (`when:` values its routes use) |
|---|---|---|
| `deliver` (also when `does` is left out, so existing files keep working) | no PR to open (answer-only or unclear request): report the answer; a PR already open from `open_pr`: mark it ready, but only if the run's last `watch_ci` ended `green`; otherwise: push and open a draft PR (today's handoff). | none (routes to `end`) |
| `open_pr` | push the branch and open a draft PR, or take the one already open for the branch (today's `open_or_find_pr`). | none (one route) |
| `watch_ci` | push the branch if the remote is behind, then wait for the PR's checks **on the pushed commit** to finish. | `green`, `red` |

A foreman stage with several routes picks the one whose `when:` equals its
outcome. The blueprint parser rejects: an unknown `does:`; a `watch_ci`
stage without exactly a `green` and a `red` route; an `open_pr`/`deliver`
with more than one route; and `agent`/`model`/`effort`/`max_rounds` on a
foreman stage. Agent routes keep free-text `when:` as today.

### Request to Ready PR

```yaml
blueprint:
  name: Request to Ready PR
  worker: foreman
  start: { to: triage }
  stages:
    triage:          # as in Request to PR, but its "otherwise" route goes to handoff
    spec:            # as in Request to PR (approval: true)
    implement:       # as in Request to PR; to: self_review
    self_review:
      worker: builder
      agent: other                       # Codex, or Claude Code on a Codex task
      effort: high                       # (my call)
      inputs: request, triage, spec, implement
      outputs: verdict (pass | fixes), findings (JSON list), notes
      to:
        - { stage: code_review_fixes, when: The review found blocking issues. }
        - { stage: create_pr,         when: The review passed. }
    code_review_fixes:
      worker: builder
      max_rounds: 2                      # (my call)
      inputs: request, spec, implement, self_review
      outputs: summary, checks
      to: self_review
    create_pr:   { worker: foreman, does: open_pr,  to: monitor_ci }
    monitor_ci:
      worker: foreman
      does: watch_ci
      to:
        - { stage: handoff,  when: green }
        - { stage: ci_fixes, when: red }
    ci_fixes:
      worker: builder
      max_rounds: 3                      # (my call)
      inputs: request, spec, implement, monitor_ci
      outputs: summary, checks
      to: monitor_ci
    handoff:     { worker: foreman, does: deliver, to: end }
```

(Shorthand for readability; the real file uses the existing `inputs: |-`
field-description form, prompt files under `stages/`, and an `about:` for
every stage.)

**self_review's prompt** (new, `stages/self_review.md`): review the change on
the branch against its merge base with the base branch, as a reviewer who
did not write it. Check the spec's behaviour and validation, correctness,
tests, and the repo's own instructions. Do not edit files. Each finding is
`{"severity": "blocking" | "nit", "file", "line", "problem", "fix"}`.
`verdict` is `fixes` when any finding is blocking, else `pass`.

**code_review_fixes' prompt**: fix every blocking finding in `self_review`,
commit, run the checks; nits are optional. It does not re-review.

**ci_fixes' prompt**: the failing checks are in `monitor_ci` (see below); fix
them, commit, run the checks locally where possible. Do not push.

**implement** in this workflow still returns `pr_title`/`pr_body`;
`create_pr` uses them. The last review's nits are appended to the PR body
under "Review notes" **(my call)**, so they are not lost.

## Loops

A stage's `max_rounds: N` means: when the run would start attempt N+1 of that
stage, it fails instead, with the reason "<stage> reached its limit of N
rounds". **(my call:)** the cap sits on each loop's **fix** stage, so every
fix is followed by a review or a CI watch: code_review_fixes `max_rounds: 2`
gives at most 3 reviews and 2 fix rounds (the run stops when the third
review still asks for fixes); ci_fixes `max_rounds: 3` gives at most 3 CI fix
rounds. All attempts of the stage count, feedback reruns and fresh answers
included.

**Retry after a cap (my call):** a Retry on a run failed by a stage's cap
grants exactly **one** more attempt of that stage: the run records, per
stage, the extra rounds granted (`extra_rounds` in `run.json`, absent = 0),
and the cap is `max_rounds + extra_rounds`. Retries for any other failure
(stall, launch error, question) leave caps alone while the stage is below
its cap; a Retry when the stage is already at its cap (its last allowed
round stalled or failed) also grants the one round, or the Retry could do
nothing.

**The run-wide cap (my call):** `MAX_ATTEMPTS` (20) stays, but counts only the
attempts since the run's last Retry, so a Retry after any stop always has
room. The longest path the caps allow is 17 attempts, within 20 even with
spec feedback.

"Optional" stages need nothing new: code_review_fixes and ci_fixes only run
when the route before them picks them.

## Watching CI

- The watch reads the PR's head commit and its check runs together
  (`gh pr view --json headRefOid,statusCheckRollup` or equivalent) and only
  trusts results whose head is the commit it pushed; until GitHub shows that
  commit, it keeps waiting.
- It polls every 30 s **(my call)**, off the UI thread, while the app runs.
  An app restart resumes the watch (the stage is still Running; the app
  re-enters it on load).
- Outcomes: every check passed or skipped → `green`, but only once at least
  2 minutes have passed since the push, so a check that registers late is
  not missed **(my call, added during the build)**; any check failed or was
  cancelled → `red` as soon as all checks have finished **(my call: waiting
  for all, so ci_fixes sees every failure at once)**.
- **No checks:** if no check has appeared 5 minutes after the push, the
  outcome is `green`, recorded as "no CI checks" **(my call)**: the repo has
  no CI. But when the worktree has GitHub Actions workflow files
  (`.github/workflows/*.yml|yaml`), no checks means CI did not start, and
  the run stops for the owner ("CI did not start on the PR") **(my call,
  from the final review)**.
- **Merge conflicts:** a PR GitHub reports as conflicting gets no
  `pull_request` CI, so the run stops ("the PR has merge conflicts, so CI
  did not run") **(my call, from the final review)**.
- **Only skipped checks** (e.g. a repo whose CI skips draft PRs): CI never
  ran, so the run **stops for the owner** (Failed, "CI skipped every check
  on the draft PR") and the PR stays a draft (owner's choice, 2026-11-27).
  Retry watches again. A mix of passed and skipped checks is `green`.
- **Timeout:** checks still running after 120 minutes fail the run ("CI
  still running after 120 min"); Retry resumes watching **(my call: this
  repo's own Windows job allows 120 minutes)**.
- The watch's outputs, which ci_fixes reads as `monitor_ci`: `outcome`, the
  pushed `commit`, and `checks` — each check's name, state and link, and for
  failed GitHub Actions runs the last 200 lines of `gh run view --log-failed`
  **(my call)**, written by the app into the stage folder and quoted in the
  outputs. The forge gains the calls this needs (head + rollup, failed log,
  mark ready).

## Choosing a workflow

- **Where workflows come from:** the two built-ins, plus every
  `~/.openorchestra/factory/workflows/<folder>/blueprint.yaml` (with its own
  `stages/` folder). The existing `~/.openorchestra/factory/blueprint.yaml`
  keeps working and is listed too. A user workflow whose `name:` equals a
  built-in's replaces it in the list **(my call)**. A file that does not load
  is left out of the list with a warning, as today.
- **New Task**, with "Run as factory" ticked: a **Workflow** picker above the
  approval ticks, showing each workflow's name; the ticks follow the chosen
  workflow. It starts on the workflow last used **(my call)**, else Request
  to PR.
- The run's saved snapshot (milestone 2) already keeps the chosen workflow;
  the Factory view's header already shows its name.

## Agent per stage, where it shows

- **Before a run starts**, every `agent:` named in the chosen workflow
  (with `other` resolved against the task's agent) must be a kind the
  factory supports and must be found on PATH; otherwise New
  Task refuses with a note naming the stage and the agent ("self_review needs
  Codex, which isn't installed") and nothing is created **(my call, from the
  umbrella plan)**.
- The stage tab, its graph box icon and the stage record show **the stage's
  own agent** (a Codex review on a Claude task shows the Codex icon and
  "Codex · self_review"). The record's header line shows model and effort
  when the stage set them.
- Answers, corrections and nudges go to that stage's own tab, as today.

## The graph

Nine stages in a line with two back loops (code_review_fixes → self_review,
ci_fixes → monitor_ci). The layout already draws back edges; boxes stay the
fixed 150×46 from milestone 2, and the graph scrolls sideways when the pane
is narrow (today's rule). App stages show the app glyph, as handoff does now.

## Errors and edge cases

- `open_pr` or `watch_ci` push fails (no remote, auth): the run fails with
  the git error, as handoff does today; Retry repeats the stage.
- The PR is merged by hand while the run is in `watch_ci` (at any poll,
  whatever its checks say, or before the watch's push on a Retry or after a
  round of CI fixes): the run ends there, completed, with the PR recorded as
  merged and the note "the PR was merged". Nothing is pushed or marked ready,
  and a split idea's next item starts. (Changed 2026-12-05: the first cut
  failed the run with "the PR was closed", which held the next item.)
- The PR is closed without merging while the run is in `watch_ci`: the run
  fails with "the PR was closed without merging" ("the PR was not found"
  when gh finds none).
- `deliver` reached with a PR open but the last watch not green (only
  possible in a hand-written workflow): it leaves the PR a draft and finishes
  with a note saying so.
- Older runs and snapshots: no `does` = `deliver`; no `agent` = task's agent.
  Nothing in existing `run.json` files changes.

## Testing

- Factory crate: parsing and rejection of the new keys; foreman routing by
  outcome; `max_rounds`; Retry after a cap; deliver's three cases; the
  built-in Request to Ready PR loads and round-trips through `to_yaml`.
- Forge: recorded-output tests for head + rollup, failed log and `pr ready`.
- App: the watch's state machine as pure functions (pushed commit vs head,
  no-checks timer, timeout, outcome); launch-flag mapping per agent kind;
  the pre-start agent check; New Task's picker and ticks.
- Live: on the sandbox repo, a run that goes through a review fix round, a
  red then green CI (the sandbox gains a GitHub Actions workflow that can be
  made to fail), and ends with a PR marked ready; the review ran on Codex
  while implement ran on Claude Code. This is the milestone's "done when".
  The `agent: other` swap (Claude Code reviewing a Codex task) is covered by
  unit tests.

## Left to the builder

- The exact Rust shapes (enum for `does`, where the per-stage launch
  options are threaded into `prepare_agent_launch`).
- The exact prompt wording for the three new stage prompts, within the rules
  above.
- How the watch is scheduled (a timer per watching run, or one shared poll).
