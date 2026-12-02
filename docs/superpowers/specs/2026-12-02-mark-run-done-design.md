# Mark a factory run as done

Date: 2026-12-02. Status: approved by the owner, 2026-12-02 ("build it all").

## Intent

Owner: "allow a factory run to be overriden as done, sometimes it gets stuck
and we want to know that we are done with it." Today the only way out of a
stuck run is Stop run, which records it as failed and keeps it under "Needs
you" / failed. The owner wants to close it as finished.

## Design (approved)

- **Mark as done**: a new item in the run's ⋯ menu, next to Stop run. Offered
  while the run is not Completed: Running, AwaitingApproval, NeedsYou, Failed
  (stopped included), Limited, Queued, Held. Not offered on a Split idea (its
  items carry the work); each item has its own. An item is marked only in its
  turn (every item before it done) and, unless it is the last, once it has
  started (the next item is cut from its branch); otherwise a note says to
  stop the plan instead.
- Confirm first: "Mark this run as done? Its agent is stopped and the run
  won't continue." Buttons "Cancel" / "Mark as done".
- What it does:
  - closes the current stage's agent tab, as Stop run does;
  - an unfinished current attempt ends at now with a `Fail` result whose
    reason is `ENDED_REASON` ("ended by you"); with the run's
    `marked_done_at` it reads as ended by you, not as a failure
    (`Run::ended_by_you`). No new `StageResult` variant: dev and release
    builds share the run files;
  - the run's state becomes `Completed`; pause/limit/park/skill-review fields
    clear as on stop;
  - a new optional `marked_done_at: Option<String>` (RFC 3339) on `Run`,
    `#[serde(default)]`, so a run.json written before it still loads. Older
    builds ignore the field and read the attempt as an ordinary `Fail`: they
    show it as failed, in a Completed run;
  - nothing is pushed, no PR is opened or changed, no worktree is touched.
- An idea still waiting for its split approval loses its unbuilt items, as
  Stop does (`remove_idea_items`).
- An item of a chain marked done counts as that item completing: the chain
  continues as after a normal completion.
- Display: the run leaves "Needs you" and the run bar; it lists with finished
  runs; its header status reads "Done · marked by you"; the ended attempt
  shows "Ended by you" in the stage record.

## Changelog

**Added**: "Mark a stuck factory run as done from its ⋯ menu; it closes the
run without counting it as failed."

## Left to the builder

- How the graph colours an attempt ended by you (neutral, not red).
- How chain continuation is triggered (reuse the path a normal completion
  takes).
