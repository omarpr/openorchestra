# Merge from the app, and hear about a task's PR — design

Approved approach 2026-12-03 (user picked "A: ask first" and "B: a separate
PR watcher", and that comments from everyone but their own `gh` account
count, bots included).

## Intent

Paradev and T3 Code handle a PR inside the app: merge it, and react when
reviewers comment, CI fails or a conflict appears ("babysit"). In
openOrchestra only the factory watches CI, and nothing merges a PR or reads
review comments. For an ordinary task you leave the app to merge and to
notice reviews. This brings both into the app for every task that isn't a
factory run, without the app acting on the agent by itself.

## Goals

- **Merge** a task's PR from the task row's menu: *Merge pull request #N…*
  opens a confirm dialog offering only the repo's allowed methods (squash
  first when allowed). After a merge, the dialog offers *Archive task*; it
  never archives by itself.
- **Hear about the PR**: a watcher notices, for each open PR of an active
  non-factory task, new review comments (review bodies and line comments),
  CI that turned red on the PR's current head, and a merge conflict.
- **Ask first** (user's pick A): the task row shows a chip ("2 new review
  comments", "CI failed", "Merge conflict") and a native notification names
  it. Clicking the chip shows a small card with the summary and **Send to
  agent** / **Dismiss**. Nothing is typed into a terminal unless the user
  presses Send.
- **Send to agent** types a message into the task member's running agent
  (same liveness check the factory uses before it types): the new comments
  quoted with author and file:line, or the CI failure summary with log tails
  (the factory's `ci_failures_text`), or a "merge conflict with <base>,
  rebase onto it and resolve" line.

## What counts as news

- **Review comments (user's decision):** review bodies and line comments
  from everyone except the signed-in `gh` account (`gh api user`), bots such
  as CodeRabbit and Copilot included. The agent pushes and replies under the
  user's account, so its own replies and the user's never raise a chip. A
  review with an empty body (a bare approval) is not news.
- **First sight of a PR (my call):** when a PR has no `pr-watch.json` yet,
  the comments already on it are announced once as "N unread review
  comments", then recorded as seen. An upgrade therefore announces each
  open PR's existing comments once.
- **CI failed (my call):** the factory's rule (`CiDecision`): red only once
  no check is still running; failed, cancelled, timed-out and
  action-required count as failures. Announced once per head SHA, so a new
  push that is red again is new news.
- **Merge conflict (my call):** announced when GitHub reports the PR as
  conflicting; the flag resets when the conflict clears, so a later
  conflict is announced again.
- **Dismiss and Send (my call)** mark what's shown as seen for good.
- **One chip per task member (my call)**, with one card listing every kind
  of news it has.

## Non-goals

- Typing into the agent automatically (options B/C were declined).
- Factory runs: their own CI watch and stages handle them; the watcher skips
  any task with an active factory run.
- Deleting branches, enabling auto-merge, merge queues, stacked merges.
- Replying to or resolving review threads on GitHub.
- GitLab and other forges (`gh` only, like the rest of forge).

## Anti-goals

- Typing into a shell: Send only goes to a live agent; with none, the button
  says so and is disabled.
- A chip that lies: a chip clears when the user sends or dismisses it, when
  the condition goes away (CI green again on a new head, conflict resolved),
  or when the PR is merged or closed.
- Rate-limit trouble: the watcher must stay cheap (see Constraints).
- Re-announcing what was already seen after a restart.

## Constraints

- No `gh` call on the UI thread.
- Cadence: every 2 minutes per open PR, only for PRs of active tasks that
  aren't factory runs; at most 2 `gh` calls per PR per cycle
  (`gh pr view <url> --json …` for state, mergeable, reviews, review comments
  count, checks and head; `gh api repos/{o}/{r}/pulls/{n}/comments` for line
  comments only when the count changed).
- The existing fast badge poller is unchanged.
- What was seen (comment ids, the head SHA a CI failure was announced for,
  whether a conflict was announced) persists per task member in
  `tasks/<slug>/pr-watch.json`, so a restart doesn't re-announce.
- Comment text is written by other people: the message sent to the agent
  introduces it as the reviewers' feedback, quoted.
- Merging is outward-facing: it always goes through the confirm dialog.

## Approaches

- **Chosen — a separate PR watcher** (2-minute loop, its own thread/channel
  like the forge poller, its own state). Keeps the badge poller fast and
  cheap; remembers what's been seen.
- Rejected — extend the existing badge poller: its 20 s / 5 s cadence would
  multiply calls (≈1,800/h for ten open PRs) unless it grew a second
  schedule inside.
- Rejected — GitHub's notifications API: covers everything the user is
  subscribed to, not just their tasks' PRs.

## Which PRs (my calls)

- Open PRs, drafts included, of active task members that aren't factory
  runs, found the way the sidebar already finds a member's PR (branch
  lookup), so a PR opened by hand on the task's branch counts too. Plain
  worktrees that aren't tasks are not watched and get no Merge item.
- Fetching CI log tails for Send happens only on the user's click, outside
  the 2-calls-per-cycle budget.
- Send goes to the member's active agent tab, else its most recently used
  live one; without tmux (Windows) it uses the factory's direct-agent path.
  Typing while the agent is mid-turn is allowed, as the factory does.
- Merge never passes `--delete-branch`; the remote branch stays.

## Design

- **forge:** `pr_watch(repo_dir, pr_url) -> PrWatch` (state, draft,
  mergeable, head SHA, base, reviews with id/author/body/state, the PR's
  review-comment count, checks); `pr_review_comments(repo_dir, repo, number)`
  (id, author, body, path, line); `merge_methods(repo_dir)` (allowed
  methods); `merge_pr(repo_dir, pr_url, method)`. All via `gh`, tested
  against recorded output.
- **Watcher:** a background loop that, every 2 minutes, takes the list of
  (task member, repo dir, PR url) for open PRs of active non-factory tasks
  from the app, reads each, diffs against the member's `pr-watch.json`, and
  sends the app "news" (new comments, CI red on head X, conflict) over a
  channel. The app keeps pending news per member and renders the chip.
- **Chip and card** on the task row (member rows for multi-repo tasks); the
  notification's View opens the task with the card shown.
- **Send to agent:** picks the member's active or latest live agent tab; uses
  the existing type-into-agent path with its liveness gate. Marks the news
  seen.
- **Merge dialog:** methods from `merge_methods`; disabled with a reason when
  the PR is a draft or conflicting; `gh`'s own error (branch protection,
  failing required checks) is shown as is. On success: a note, the chip
  cleared, and an *Archive task* button.

## Left to the builder

Type and module names, the exact chip and card layout (match the sidebar's
existing chips), notification wording, how many comments a message quotes
before it says "and N more", and test layout.
