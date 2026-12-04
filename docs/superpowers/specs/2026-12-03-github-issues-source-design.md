# GitHub Issues as a task source — design

Approved 2026-12-03. Short design (medium change).

## Intent

New Task can pick a GitHub issue the way it picks a Linear ticket today. Both
Paradev and T3 Code read GitHub issues; we only read Linear. Many repos track
work in GitHub issues, and those users get nothing from the ticket picker now.

## Goals

- One ticket box searches **both** Linear and GitHub (user's pick, option A),
  results tagged by source.
- Picking an issue names the task, writes the brief line, and attaches the
  issue text, as a Linear pick does.
- The factory comments back on the issue (PR opened, PR ready, question,
  approval) like it does on Linear tickets.
- The factory's PR body carries `Closes owner/repo#N`, so merging closes it.

## Non-goals

- Creating issues, GitHub Projects boards, GitLab/other forges.
- A GitHub sign-in UI: `gh` is the credential, as for PRs today.
- A second label setting: the existing factory label applies to both.

## Anti-goals

- Breaking Linear: existing `linear.json` tasks, the Linear picker and the
  Linear comment flow keep working unchanged.
- Treating issue text as instructions: it is attached as information, with
  the same untrusted-text note Linear tickets get.

## Approaches

- **Chosen — `gh` through `forge`, shared ticket model.** `gh issue list /
  view / comment` join the existing `gh pr` calls behind `CommandRunner`, so
  they're testable with fake output. The Linear-only spots (ticket type,
  attachment heading, persisted ref, comment queue) become source-aware.
- Rejected — a parallel GitHub copy of the Linear module: two copies to keep in
  step, and the merged picker list still needs a shared type.
- Rejected — GitHub's MCP server with OAuth (Linear's transport): a second
  sign-in when `gh` is already authenticated.

## Design

- **forge:** `issue_list(repo_dir, label, query, limit)`,
  `issue_view(repo_dir, number)`, `issue_comment(repo_dir, number, body)` via
  `gh issue … --json`. Parsed into an issue type (number, title, body, url,
  labels, state, assignee, repo `owner/name`).
- **Picker (one box):** visible when Linear is signed in **or** `gh` is
  available and authenticated.
  - Empty query: Linear tickets with the factory label + open GitHub issues
    with the factory label in the repos selected in New Task.
  - `ENG-123` → Linear only; `#123` (or `123` with no Linear match form) →
    GitHub by number; other text → both (`gh issue list --search`).
  - Each row has a small **Linear** / **GitHub** tag; GitHub rows show
    `repo#123` when the task has more than one repo.
- **Pick:** task name `<repo>-<number>`; brief "Implement GitHub issue
  owner/repo#N: <title>. Its full text is attached as github-<repo>-<N>.md …";
  attachment under a "GitHub issue" heading with the untrusted-text note.
- **Persistence:** `tasks/<slug>/github.json` (`repo`, `number`, `url`, and the
  repo dir used for `gh`), next to the existing `linear.json`. A run's posted
  comment keys reuse the existing dedupe list.
- **Comment-back:** the same `Event`s, posted with `gh issue comment` off the UI
  thread; failures become a note, as for Linear.
- **PR body:** the factory appends `Closes owner/repo#N` when the task has a
  GitHub issue.
- **Settings:** the Linear block shows `gh` status for GitHub issues; the
  factory label row is described as applying to both.

## Left to the builder

Exact type/module names, how the merged search is ordered (Linear first, then
GitHub, each in its own order), result limit per source, and test layout.
