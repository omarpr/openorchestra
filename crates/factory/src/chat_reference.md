# Workflow format reference

A workflow is a folder: `blueprint.yaml` plus one prompt file per agent stage at `stages/<stage>.md`. Edit only those files. A built-in workflow named "Request to PR" (shown after this reference) is a worked example of everything below.

<!-- covers: watch_ci_routes, takes_one_route, sync_base_plain_route, conflict_target, sync_base_routes, max_rounds, split, second_verifier, not_on_foreman, empty_key, plain_key, reserved -->

## Shape of blueprint.yaml

```yaml
blueprint:
  name: My workflow          # required in practice; must not be blank
  worker: foreman            # the worker name that means "the app does this stage"
  permissions: unattended    # leave alone (see Rules)
  start:
    to: triage               # the first stage
  stages:
    triage:
      about: One or two lines for people. Not the agent's prompt.
      worker: builder        # any name other than the blueprint's worker = an agent stage
      approval: false        # true pauses the run after this stage until a person approves
      inputs: |-
        request: what this stage is given.
      outputs: |-
        summary: what this stage hands back.
      prompt:
        file: stages/triage.md
      to:
        - stage: implement
          when: Plain words saying when to take this route.
        - stage: end
```

Top level: `blueprint.name`, `worker` (default `foreman`), `start.to` (the name of an existing stage, never `end`), `stages` (a map from stage name to stage), and optional `permissions`.

Stage keys (no others are accepted; an unknown key is an error):
- `worker`: the blueprint's `worker` value makes the stage an app (foreman) stage; any other name (for example `builder`) makes it an agent stage. A stage without a `worker` key is an app (foreman) stage, so always write `worker:` on a stage you add, with the name the workflow's agent stages already use (`builder` in the built-in workflows).
- `approval`: true or false, default false.
- `about`: short text for people.
- `inputs`, `outputs`: block text, one field per line, written `name: description`. A field name is lowercase letters, digits and `_`, starting with a letter or `_`. A line that does not start that way continues the previous field's description; the first line must be a field.
- `prompt`: either a plain string, or `file: stages/<stage>.md`. Agent stages should use a file, named after the stage. App stages keep a short prompt inline.
- `to`: where the run goes next. Either one stage name (`to: implement`) or a list of routes, each `stage:` plus an optional `when:` (words describing the condition, which the agent reads to choose). `end` finishes the run. Every stage needs at least one route.
- Agent stages only: `agent` (one of `claude-code`, `codex`, `pi`, `antigravity`, `other`; leave out to use the task's agent), `model`, `effort`, `max_rounds`, `split`, `verifies`.
- App stages only: `does`, one of `deliver` (default), `open_pr`, `watch_ci`, `sync_base`, `write_report`.

## Agent stages

- `model` and `effort`, if present, must not be blank and may use only letters, digits and `.` `_` `:` `-` `/` `[` `]` `@`, and must not start with `-`. Effort levels: claude-code takes low, medium, high, xhigh, max; codex takes minimal, low, medium, high, xhigh; pi takes off, minimal, low, medium, high, xhigh, max; antigravity takes low, medium, high, xhigh, max, and ignores the effort when a model is set (its model names carry one). An effort outside the agent's levels is only a warning.
- `max_rounds: N` limits how many attempts the stage may have in one run, and N must be at least 1. Without it there is no limit.
- `verifies: true` marks the stage that proves the change on the running app. At most one stage in the workflow may verify.
- `split: <stage>` makes the run fan out: once this stage is approved, one item run starts at `<stage>` for each entry of this stage's `items` output. The requester can instead build the whole plan as one pull request, and a plan of one item is never split. An output named `split_reason` (optional) is shown on the approval card as why the work is several pull requests. It needs `approval: true`, an output named `items`, and `<stage>` must be an agent stage. Since you can't change `approval`, add `split` only to a stage that already has `approval: true`.
- `does` is not allowed on an agent stage.

## App stages (foreman jobs)

- An app stage must not have `agent`, `model`, `effort`, `max_rounds`, `split` or `verifies`.
- `deliver`: reports or hands over the result. Normally ends the run; give it one route.
- `open_pr`: pushes the branch and opens a draft pull request. It takes exactly one route, with no `when`.
- `watch_ci`: waits for the pull request's checks. It needs exactly two routes: one with `when: green` and one with `when: red`. These two words are matched literally.
- `sync_base`: rebases the branch onto its base branch. It takes one plain route (no `when`), and optionally one more route with a `when` for a rebase that stopped on a conflict. That conflict route must go to an agent stage whose only route leads back to this `sync_base` stage.
- `write_report`: saves the previous stage's report (`report`, `markdown`, `answer`, `summary`, or an in-worktree `report_path`) as a `.md` or `.txt` file under openOrchestra's reports folder, without pushing or opening a pull request. Optional previous-stage outputs `title`, `filename`, and `format` (`markdown` or `txt`) customize the output. Takes one route (usually `end`).

## Rules the app's validator enforces

Errors block saving. Check each of these before you finish.
- The workflow name must not be blank, and must not be the name of another workflow.
- `start.to` must be an existing stage, never `end`. Every route target must be an existing stage or `end`.
- Stage names use only letters, digits, `-` and `_`, and are not `end`. No two stage names may differ only by letter case. A stage name must not be a reserved Windows file name (`con`, `prn`, `aux`, `nul`, `com1` to `com9`, `lpt1` to `lpt9`), because prompt files are named after stages.
- Every stage has at least one route, and a stage that has a prompt file points at `stages/<stage>.md`, which must exist.
- A field name in `inputs` or `outputs` must follow the field-name pattern above.
- The workflow must write to YAML and read back as the same workflow.
- The route rules for `open_pr`, `watch_ci` and `sync_base`, the `max_rounds`, `split` and `verifies` rules, the not-allowed-on-an-app-stage keys, and the `model` and `effort` rules, all as described above.

Warnings do not block saving, but fix them when you can: a stage not reachable from the start; no path from the start to `end`; an `effort` that is not one of the stage's agent's levels.

## What you must not change

Never edit `permissions` and never change `approval` on an existing stage; the app protects them. A stage you add gets `approval: false`. Never rename, delete, or route around a stage that has `approval: true` (by changing routes or `start.to` so a run can skip it, or no longer reach it): the app refuses such a change. To add a stage, add its entry to `stages` with a `worker:` (an agent stage's worker, as above), route to it from another stage, route it onward (often to `end`), and write its `stages/<stage>.md` file. When you rename or delete any other stage, update every route, `start.to` and `split` that mentions it, and the prompt file name.

## Writing a stage prompt

A stage prompt is the instruction the stage's agent receives, in Markdown. Say what to do, what to read from the inputs, and what to put in each output, using the output names exactly as listed. Keep it specific to that stage.
