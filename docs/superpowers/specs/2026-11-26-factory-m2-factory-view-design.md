# Factory milestone 2: approvals and the Factory view

Status: design, 2026-11-26. Builds on milestone 1 (the stage runner), which is
on `feat/software-factory`. Umbrella plan:
`docs/plans/2026-11-26-software-factory.md` ("What you see", "Approvals",
Milestones → 2). M1 follow-ups this milestone takes:
`docs/superpowers/plans/2026-11-26-factory-m1-stage-runner.md` → "Outcome
and follow-ups" → "M2 (Factory view)".

Lines marked **(my call)** were decided by the author of this design, not by
the project owner. The owner chose the placement, the layout, the stage
panel's contents and how answers reach an agent, in conversation on
2026-11-26.

Mockup the owner picked (layout A):
`.superpowers/brainstorm/98026-1795740231/content/factory-layout.html`
(local only, git-excluded).

## Intent

One place to watch the factory and move it on. The owner wants a dashboard
that shows each run's workflow, where the run is in it, and lets them drill
into any stage. Today the only window onto a run is the one-line run bar
above a task's tabs, with one button (Approve or Retry). Anything else means
reading `run.json`.

The anti-goal from the umbrella plan applies directly: **a black box**. If
you cannot open a stage and see what the agent was asked, what it answered
and why the run went where it did, the factory has failed.

## Goals

- A **Factory** entry at the top of the sidebar opens the Factory view in the
  middle of the window.
- The view lists **every run** (the morning report) and shows **the chosen
  run's graph** beside the list, on one screen.
- Clicking a stage in the graph opens its **record**: each attempt and what it
  was given and returned.
- You can **approve**, **send feedback** on a spec, **answer** an agent's
  question and **retry** from the view.
- The **start dialog** lets you change which stages need approval for one run.
- **Stage tabs** say which stage they serve, and **task rows** in the sidebar
  show the run's stages as chips.

*Done when* (from the umbrella plan): a request that needs a spec parks, you
approve it from the list, and it finishes, with the graph showing the path it
took.

## Non-goals

- The workflow editor (its own milestone, after this one). The graph here is
  read-only, but its layout code is written so the editor can reuse it.
- A live copy of a stage's terminal inside the view. The owner chose "just
  the record"; the stage's tab is one click away. (Kept by the owner on
  2026-11-27: the redesign shows whether the agent is working, quiet or
  paused instead.)
- The `plan` stage, `split`, child runs and the active-run cap (milestone 3).
  The view must not assume a run has one linear path, but nothing here draws
  child runs.
- Unattended hardening (milestone 4): usage limits, pre-trusting worktrees,
  lease edge cases.
- Risk badges and proof (milestone 5). The Done row leaves room for them.

## Anti-goals

- **The view becomes the only way to act.** The run bar keeps its buttons.
- **Anything a person or agent typed runs as a shell command.** No text from
  the user or an agent is ever typed into a pane. Only fixed lines that name
  files the app wrote are typed (M1's rule, kept).
- **A run's record changes when the blueprint changes.** An old run's graph
  must still show the path it really took.

## Constraints found in the code

- **Only some runs are in memory.** `HarnessWorkspace.factory.runs` holds, per
  task, the newest run that is not completed (`resumable_runs`). The Done list
  needs every run of every non-archived task, read from
  `~/.openorchestra/tasks/<slug>/factory/<run_id>/run.json` with `factory::load_runs`.
- **`Run.blueprint` is only a name.** The app has one current blueprint
  (`factory.blueprint`, built-in or the user's copy), loaded once at startup
  and passed to every state-machine call. The built-in's prompts come from
  `include_str!` and a user's may be `file:` paths, and `Blueprint` has no
  serializer, so a raw copy of the YAML is not a complete record.
- **Stage folders live in the worktree**, under `.harness/factory/...`
  (`factory::stage_dir`), and hold `prompt.md`, `result.json` and
  `correction.md`. Removing the worktree removes them. `run.json` holds each
  attempt's inputs and result, but not its prompt.
- **An `ask` cannot be resumed today.** `apply_result` stores the `Ask`
  result on the attempt and parks as `NeedsYou`. `resume_stalled` refuses a
  stored result, and `retry` always begins a new attempt. Asks and stalls
  are both `NeedsYou`; `Run::is_stalled` tells them apart.
- **Typing into a stage** goes through `type_into_stage`, which types only
  once the agent is confirmed alive in that tab. If the agent is gone,
  `factory_agent_gone` parks the run as a stall.
- **Approve and Retry are keyed by task** (`factory_approve(task_id)`), via
  `factory_run_id_for_task`, which duplicates `factory_run_for_task`.
- **Approval is read from the blueprint** (`stage.approval` in
  `apply_result`). There is no per-run override.
- **Timestamps are epoch seconds** as strings (`now_stamp`), not fit for
  display.
- **The handoff records its PR** as `pr_url` in the handoff attempt's
  outputs. An answer-only run's answer is triage's `answer` output, so both
  are in `run.json` already.
- **Center views are task-bound.** `render_center` draws the selected task's
  tab strip and active tab. `Selection` has `Main`, `Worktree` and `Task`.
  Settings is a flag (`settings_open`) drawn as an overlay.

## Approaches

### Where the view lives (owner's choice)

- **A. Its own sidebar entry, filling the middle of the window.** Chosen. It
  lists runs from every task and leaves room for a wide graph.
- B. A "Factory" tab in the right-hand panel. Always close by, but shows one
  task and is too narrow for a graph.
- C. A tab in the task's own tab row. One task at a time, so no list across
  tasks.

### Layout (owner's choice)

- **A. One screen: run list on the left, the chosen run's graph on the right,
  the clicked stage's record under the graph.** Chosen. You see the report and
  the detail at once. The graph gets less width.
- B. Two screens: the list full width, then a run page with a back link.

### What a stage shows (owner's choice)

- **The record:** attempts with times, corrections, nudges and outcome, and
  each attempt's prompt, inputs and result as expandable text. Chosen.
- The record plus a read-only copy of the bottom of the stage's terminal.
  Not chosen: costlier, and an exited agent with a closed tab has nothing to
  show.

### How an answer reaches the agent (owner's choice)

- **Into the same agent while it is still running, else a fresh attempt
  carrying the answer.** Chosen. The agent keeps what it already read.
- Always a fresh attempt. Simpler, but the agent redoes its research.

### When the blueprint changes mid-run (owner's choice)

- **Each run keeps the blueprint it started with**, for running and drawing.
  Chosen. Its graph always matches it. Fixing a prompt means starting a new
  run.
- Runs pick up the edit. Cheaper and matches M1, but a run's graph could show
  routes its blueprint no longer has.

### Drawing the graph (my call)

- **Hand-rolled layered layout, drawn with gpui.** Stages are ordinary
  positioned elements (clickable, with accessible labels); routes are paths
  painted on a `canvas` behind them. Chosen: a blueprint has about a dozen
  stages at most, it works for any blueprint, and the editor can reuse it.
- A graph-layout crate. Too much for a dozen boxes, and none draw in gpui.
- A list of stages instead of a graph. Cheaper, but not what the owner asked
  for.

### Hosting the view (my call)

- **A flag over the center, like Settings** (`factory_view: Option<FactoryView>`
  on the workspace). Chosen. While it is set, the center draws the Factory
  view instead of the task's tabs, and nothing keyed on `selection` changes.
  The selected task stays selected underneath, so leaving the view returns to
  it.
- A new `Selection::Factory` variant. Cleaner in name, but `resolve()` and
  every site keyed on the selection (tab strip, tool panel, persisted
  selection, shortcuts) would need a case for "no pane".

## Design

### The sidebar entry

- A **Factory** row at the top of the sidebar, under STATS and above TASKS
  **(my call)**. It shows a "N need you" pill (amber, the waiting pill's look)
  when any run is awaiting approval or needs you, and a second line such as
  "1 running · 4 done today".
- The row is shown whenever at least one project is open, even with no runs
  yet **(my call)**. The dialog's own "Run as factory" test needs an open
  dialog, so it cannot decide this.
- Clicking it opens the view. It is drawn selected while the view is open,
  and the selected task row is drawn unselected. Clicking any task, project or
  archived row closes the view and selects that row as today.
- While the view is open, **the right-hand tool panel is hidden**, so the
  graph gets the width; it comes back when the view closes **(my call)**.
- Not persisted across restarts: the app opens on the task, as today **(my
  call)**.

### The run list (left column)

- Groups, in this order: **Needs you** (awaiting approval, or needs you),
  **Running**, **Failed**, **Done**. Empty groups are hidden. Within a group,
  newest first.
- Every run of every non-archived task, loaded from disk when the view opens
  and refreshed whenever a run this instance drives is saved. Runs that
  another instance drives are re-read from disk on the view's own refresh
  **(my call: every 5 s while the view is open)**.
- Each row: the run's title (the task name; M3's child runs will change
  this), and one line of state:
  - awaiting approval: "<stage> ready for approval", with **Approve**;
  - needs you, an ask: the question, one line;
  - needs you, a stall: the stall's question, with **Retry**;
  - running: "<stage> · <elapsed>";
  - failed: "<stage> failed: <reason>", with **Retry**;
  - done with a PR: "PR #N draft", a link that opens the PR in the browser;
  - done, answer only: "answered, no change".
- A run another instance drives shows "(another openOrchestra instance is
  running it)" and no buttons, as the run bar does.
- Clicking a row chooses it for the right-hand side. A button acts without
  changing the choice. Opening the view chooses the first row, or the run
  that "Open in Factory" named.
- The header: "FACTORY", and "N running".
- **Empty state:** "No factory runs yet" and a **Start a factory run** button,
  which opens the new-task dialog with "Run as factory" ticked and the
  selected task's project chosen, else the first project **(my call)**. If the
  factory cannot run that choice (say the agent is not supported), the dialog
  shows why, as it does today.
- **Which rows get buttons:** only a task's newest run can be acted on. An
  older run that a later run replaced shows "replaced by a later run" and no
  buttons **(my call)**. Acting on the newest run of a task whose run is not
  in memory (it completed or failed before a restart) loads it from disk and
  takes its lease first; the one-active-run-per-task guard is unchanged.

### The run's graph (right, top)

- A header: the run's title, "task <name> · <blueprint name>", and **Open
  task** (closes the view and selects the task).
- **Each run keeps its own blueprint, for drawing and for running** (the
  owner's choice). See "A run's own blueprint" below. The graph is always
  drawn from it, so it matches the run exactly.
- **Layout** is a pure function in the `factory` crate, so it is unit-tested
  on every CI platform:
  - Input: the stages, their routes and the start stage. Output: a column and
    row per stage, and each route as either a forward edge, a back edge or a
    self-loop.
  - Back edges are found by a depth-first walk from the start, in route order.
    Columns are longest-path layers over the remaining forward edges, so the
    default blueprint lays out as triage │ spec │ implement │ handoff, as in
    the mockup. Rows within a column follow first-visit order. Stages not
    reachable from the start go in a last column.
  - The `end` target is not drawn; a stage that can end has no outgoing edge.
  - Tests: the default blueprint, a cyclic one, a self-loop, an unreachable
    stage, one stage.
- **Drawing:** each stage is a box with its name, its worker (agent kind, or
  "app" for the foreman) and a status line. Forward edges are curves from the
  right side of one box to the left side of the next; edges that skip columns
  route below the boxes; back edges route above; a self-loop is a small arc
  on top of the box. A route's `when` text is its hover tooltip, since the
  prose is too long to print along the curve.
- **Reruns are drawn as loops** **(my call; the owner's mockup shows a
  feedback loop on spec)**. The layout function takes, besides the
  blueprint's routes, a list of stages that can rerun: every stage with
  approval on (feedback), plus, in a run's graph, every stage the run
  attempted more than once. Each gets a self-loop, labelled "feedback" or
  "retry". The editor will call it with the approval stages only.
- **The run's path** is drawn over it: every route the run took (from each
  attempt to the next, a rerun taking its loop) in green, routes not taken in
  grey, and the current
  stage lit (blue while running, amber while it waits on you, red when it
  failed). A stage with more than one attempt says "2 attempts". A stage not
  reached says "not reached".
- Stage boxes are a fixed size, 150 px wide (owner ruling): in a wide pane
  the column gaps stretch (up to 3×) to fill it, and the boxes never grow.
  In a narrow one the graph shrinks to 0.8× at most, then scrolls sideways
  instead **(my call)**. An agent stage's box wears its agent's icon, with
  the agent's name in its tooltip; the app's own stages have none.
- Clicking a stage box opens that stage's record below. The current stage's
  record is open when a run is chosen.

### The stage record (right, bottom)

- A header: the stage name, its worker, and "approval required" when the run
  stops after it.
- One row per attempt, newest first: "#N", start → finish time (local time,
  "21:06", with the date when it is not today), corrections, nudges, and the
  outcome: "done → implement", "asked a question", "failed: <reason>",
  "stalled: <cause>", or "running".
- Per attempt, buttons that expand text in place:
  - **Prompt:** the prompt the agent was given. At stage start the app copies
    `prompt.md` into the run folder as
    `factory/<run_id>/<stage>-<n>/prompt.md` (next to `run.json`), so it outlives the worktree
    **(my call)**. If it is missing, the button says "prompt not kept".
  - **Inputs:** each input's name and text.
  - **Result:** the outputs as name: value, or the question or failure
    reason.
  - **Tab:** closes the view, selects the stage's task and makes that
    attempt's tab active. Disabled with "tab closed" when the tab is gone.
- Expanded text is selectable and copyable, and long text scrolls inside the
  panel.
- **Controls by state**, for the current stage only:
  - Awaiting approval: a **review brief**, then a feedback box, **Send
    feedback** (disabled while the box is empty) and **Approve**. The owner
    asked (2026-11-26, after seeing the view) that an approval explain what
    needs reviewing. The brief, above the feedback box:
    - A heading: "<stage> is waiting for your approval".
    - One line saying what each button does: "Review what it produced below.
      Approve starts <next>; Send feedback runs <stage> again with your note."
      `<next>` is the stage the result proposes.
    - Every output the stage declares, in blueprint order: its name, its
      description from the blueprint (what it is), and the value the agent
      returned, shown in full (selectable, scrolls past about 12 lines). A
      declared output the agent left out says "not given".
    - An output whose value is a path to a file in the task's worktree (for
      the default blueprint, `spec_path`) gets **Open**, which opens that file
      in the task's editor (closing the view, as Tab does) **(my call)**.
    - The route's `when` text for the proposed next stage, as "Moves on
      when: <when>" **(my call)**.
  - Needs you after an ask: the question, an answer box and **Send answer**.
  - Needs you after a stall, or failed: **Retry**.
- An answer-only run shows its answer in the triage record, and in the Done
  row's tooltip **(my call)**.

### A run's own blueprint

The owner's choice: a run follows the workflow it started with, even if the
user's blueprint changes while it runs.

- **At start** the app writes the run's blueprint to `blueprint.yaml` next to
  its `run.json`, as a complete, self-contained file: every stage prompt
  inlined as text, none as a `file:` path, so the run never depends on files
  the user can later change. That needs a serializer for `Blueprint` in the
  `factory` crate, whose output `Blueprint::parse` reads back to an equal
  value (tested on the built-in and on a user blueprint with `file:`
  prompts).
- **Every state-machine call for a run** (`apply_result`, `approve`,
  `send_feedback`, `retry`, `answer`, `foreman_done`, prompt rendering) uses
  that run's blueprint, held on its `LiveRun`, not the app-wide one. On
  restart a resumed run loads its snapshot.
- **The app-wide blueprint** is only for new runs and the start dialog.
- **Retry** reruns a stage with the run's own prompt. To use a fixed prompt
  you start a new run. The Failed row's tooltip says so **(my call)**.
- **A run from before this milestone** has no snapshot. The first time it is
  loaded, the app writes one from the current blueprint and uses it from then
  on. Its graph header says "workflow saved when this run was reloaded"
  **(my call)**. A stage it already visited that this blueprint lacks is
  drawn as a loose box with no routes.
- **A snapshot that cannot be read** (edited by hand, say) fails that run
  with the parse error, as a broken user blueprint is reported today, and
  the other runs carry on.

### Open questions for the reviewer (owner request, 2026-11-26)

The owner asked that a stage waiting for approval hand the reviewer its open
questions in a structured form, so answering is easy.

- **The spec stage outputs `open_questions`**: a JSON list of the decisions it
  could not make itself, each `{"question": "...", "options": ["...", ...],
  "recommended": "...", "why": "..."}`. `options` is optional (free-text
  answer); `recommended` is one of the options, or a suggested answer; `why`
  is one line. An empty list when there are none. The stage prompt tells the
  agent to put every such decision here, not only in the spec's prose.
- **In the review brief**, `open_questions` is not shown as a raw value.
  Each question is a card: the question; "Recommended: <answer>" with the
  reason; the options as buttons with the recommended one selected; an
  "Other…" box for a different answer. A question with no recommendation
  starts unanswered.
- **What the answers do (owner's choice A):**
  - If every answer is the recommendation, **Approve** moves on as before.
  - If any answer differs, or a question has no recommendation, the primary
    button is **Send answers**. It reruns the stage with the answers (and any
    text in the feedback box) as its feedback, so the committed spec takes
    them in and stays the record of what was decided. **Approve** is disabled
    with the tooltip "You changed an answer. Send it so the spec takes it
    in." until the answers match the recommendations again.
  - The answers are saved on the attempt, so its record shows what was
    chosen, and the next spec attempt's prompt lists them.
- **A malformed `open_questions`** (not a list, or entries without a
  `question`) is shown as a plain value with its raw text, as before; it
  never blocks approval **(my call)**. A JSON list given as a string is
  accepted.

### Polish pass (owner request, 2026-11-26)

*Superseded in part by the 2026-11-27 redesign (run controls, header,
graph, record, list, sidebar): see "Design (owner rulings, 2026-11-27)" in
`docs/superpowers/plans/2026-11-27-factory-view-redesign.md`.*

The owner asked to polish the view further. From their screenshot:
- **Graph:** fill the pane's width by stretching the gaps between columns
  (up to 3×), the boxes kept at a fixed 150 px (owner ruling, superseding a
  first pass that scaled the whole graph up to 1.6×), with readable text:
  stage names 13 px and the status line under them 11 px. Each agent
  stage's box shows its agent's icon.
- **Run header:** shows the run's request (first three lines, then "Show
  all"), the task, the workflow name, when it started, and a state pill.
- **Run list rows:** a coloured state dot, the task name, the row line, and
  the elapsed or finished time right-aligned; clearer hover and selected
  states and more spacing.
- **Stage record as cards:** a Review card (the brief and open questions),
  an Attempts card (each attempt's facts on one line, its Tab / Prompt /
  Inputs / Result buttons on a second line as small quiet buttons), and an
  Actions bar (feedback box and buttons) at the bottom. Everything below the
  graph scrolls as one.

### What each stage does (owner request, 2026-11-27)

The owner asked for a short blurb in the Factory view explaining what each
step does.

- **Blueprint field `about`** on a stage: one or two plain sentences saying
  what the stage does, for people (not the agent's prompt). Optional; the
  serializer writes it, so a run's saved workflow keeps it.
- **Default texts:**
  - triage: "Reads the request and the code, then decides what it needs: just an answer, a direct change, or a spec first."
  - spec: "Writes a short spec (behaviour, approach and checks) and commits it to the branch. Waits for your approval before anything is built."
  - implement: "Makes the change, commits it, and runs the checks. Hands back a title and description for the pull request."
  - handoff: "Done by openOrchestra itself: pushes the branch and opens a draft pull request, or reports the answer."
- **Where it shows:** under the stage name at the top of the stage record,
  and as the stage box's tooltip in the graph. A stage with no `about`
  shows nothing extra.
- **Runs saved before this** have no `about` in their snapshot; for a stage
  of the built-in workflow they show the built-in text for that stage name
  **(my call)**, otherwise nothing.

### Approvals and feedback

- **Approve** works as in M1, but by run id (see Run-keyed actions).
- **Send feedback** calls the existing `Run::send_feedback`: a fresh attempt
  of the same stage, with the text as the `note` input, on the same branch.

### Answering a question

The owner's choice: into the same agent while it runs, else a fresh attempt.

- **State machine** (`factory` crate, pure, tested):
  - New `Run::answer(&mut self, text) -> Step`. Valid only when the run is
    `NeedsYou` after an ask (not a stall). It records the exchange on the
    current attempt, clears the attempt's result, sets the state back to
    `Running` on the same attempt and returns a new
    `Step::Answer { text }`.
  - New field on `StageAttempt`: `exchanges: Vec<Exchange>`, with
    `Exchange { question, answer, asked_at, answered_at }`, marked
    `#[serde(default)]` so M1 runs still load. The record shows them under
    the attempt.
  - New `Run::answer_fresh(&mut self, bp, text, now) -> Step`, for when the
    agent is gone: begins a fresh attempt of the same stage with a note of
    the form "You asked: <question>\nThe answer: <text>". It is valid in two
    states: `NeedsYou` after an ask, and `Running` on an attempt whose last
    exchange was answered and which has no result since (the state `answer`
    leaves it in when typing then fails) **(my call)**.
- **App:** on `Step::Answer` the app does what `correct_factory_stage` does
  for a correction:
  - removes the attempt's `result.json`, resets the probe and idle timer;
  - writes the answer to `answer.md` in the stage folder;
  - types one fixed line naming only app-built paths: "Your question was
    answered. Read <answer.md>, then carry on and write your result to
    <result.json>." (via `type_into_stage`).
- **Fallback:** if `type_into_stage` finds the agent gone or cannot tell,
  the run must not park as a stall (today's `factory_agent_gone` path).
  It goes to `answer_fresh` with the same text, starting a fresh attempt.
  When the app could not tell whether the agent is alive, it closes the old
  attempt's tab first, as Retry now does, so two agents never share the
  worktree **(my call)**. How `factory_agent_gone` learns that it was typing
  an answer is the builder's choice.
- The answer text is never typed. A multi-line answer works.

### Approval marks in the start dialog

- With "Run as factory" ticked, the new-task dialog lists the blueprint's
  agent stages in order, each with an "Ask me before moving on" tick, preset
  from the stage's `approval` mark **(my call on the wording)**.
- The chosen marks are stored on the run: new field
  `Run.approvals: BTreeMap<String, bool>`, `#[serde(default)]`. The state
  machine reads the run's mark and falls back to the blueprint's when the
  stage is not in the map. `Run::start` takes the marks.
- The foreman stage (handoff) is not listed.

### Run-keyed actions

- `factory_approve`, `factory_retry`, the new `factory_send_feedback` and
  `factory_answer` take a run id. The run bar passes its task's newest run.
  `factory_run_id_for_task` goes away.

### Outside the view

- **Run bar:** gains **Open in Factory**, which opens the view on that run.
  For an ask, the bar's button becomes **Answer**, which also opens the view
  on that run with the answer box focused (M1 offered Retry here).
- **Stage tabs** are titled "<agent> · <stage>", for example
  "Claude · triage" (the short name an ordinary agent tab of that kind
  shows) **(owner's order)**. When the attempt the tab
  ran is finished, the title gets a ✓, and the tab no longer counts towards
  the task's waiting pill.
- **Task rows** in the sidebar show the newest run's stages as small chips,
  in blueprint order (the layout's column order): visited stages in green,
  the current one lit in the state colour, not-reached ones grey. Only while
  the run is not completed **(my call)**; a completed run shows "PR #N draft"
  or nothing.
- **Finished alerts:** a stage tab's "agent finished" alert is suppressed
  only while its run is active. Once the run is completed or failed, the tab
  is an ordinary agent tab again.

### M1 follow-ups this milestone fixes

- Retry after a stall leaves the old agent running next to the new one. The
  new attempt now stops the old attempt's agent first, the way closing its
  tab would, after the run is saved **(my call: close the old attempt's tab)**.
- A stall found on reload parks with no note. It now raises the same note
  and alert as a live stall.
- Timestamps are shown as local time (see the stage record).
- The unexplained selected-tab change in a background pane (active 11 → 12
  in M1's run 4). Investigate; fix if the cause is in factory code, otherwise
  note it.

### What is left to the builder

- How the 5 s refresh and the in-process refresh share code.
- The exact sizes, spacing and colours, following the sidebar's and run
  bar's existing look (theme `hx.*` colours: green, amber, red, accent).
- How `factory_agent_gone` learns that a failed type was an answer.
- Whether the run list and graph are one gpui entity or several.

## Verification

- Unit tests in the `factory` crate: the layout cases above; `answer` and
  `answer_fresh` (valid only after an ask, the exchange recorded, state and
  step); approvals override and fallback; `exchanges` and `approvals`
  defaults when loading an M1 `run.json`; the blueprint serializer round
  trip; a run keeps routing on its snapshot after the app-wide blueprint
  changes.
- Unit tests in `harness-app` for pure helpers: run-list grouping and row
  text, the stage status line, timestamp formatting, chip colours, tab
  titles.
- `cargo test` and `cargo clippy --all-targets -- -D warnings` in the repo
  root and, separately, in `crates/harness-app`. No `cargo fmt` in
  harness-app.
- **Live check in the scratch app** (`/tmp/oo-lt`, own HOME and tmux, gh
  token passed at launch), driven and screenshotted with computer use from
  the desktop app, never the owner's own app:
  1. A request that needs a spec: triage → spec parks; the Factory entry
     shows "1 need you"; Approve from the list; implement → handoff opens a
     real draft PR on `omarpr/oo-factory-sandbox`; the graph shows
     triage → spec → implement → handoff in green.
  2. Send feedback on a spec: a second spec attempt appears in its record.
  3. An ask: answer it from the view and see the same agent carry on;
     then an ask whose agent was closed, answered into a fresh attempt.
  4. An approval mark changed in the start dialog takes effect.
  5. Stage tab titles, ✓ on finished tabs, and chips on the task row.
