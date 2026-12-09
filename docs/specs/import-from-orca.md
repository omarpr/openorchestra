# Import from Orca

Feasibility note, December 8, 2026. A first version for local Git projects looks like **2–4 engineering days**, subject to validating the CLI output against a real Orca installation. Conversation import, terminal restoration, and remote workspaces each need further investigation.

## What we found

- Orca stores worktrees as ordinary Git linked checkouts. Its CLI can enumerate projects with `orca repo list --json` and worktrees with `orca worktree list --repo id:<repoId> --json`. Orca can associate several workspace records with one checkout, so use the verified local path as the import identity. [Orca CLI](https://github.com/stablyai/orca/blob/main/skill-guides/orca-cli.md#worktrees) · [Orca worktrees](https://github.com/stablyai/orca/blob/main/docs/site/content/docs/model/worktrees.mdx)
- openOrchestra loads projects from `repos.json` and shows worktrees from its own registry. Registry entries already store an absolute checkout path, a branch, a display name, and an optional PR number. The existing creation path runs `git worktree add`, so importing needs a separate registration path for checkouts already on disk. [Project loading](../../crates/harness-app/src/workspace/construct.rs#L22) · [Workspace views](../../crates/harness-app/src/data.rs#L136) · [Worktree creation](../../crates/worktrees/src/lib.rs#L181) · [Registry fields](../../crates/worktrees/src/registry.rs#L119)
- I verified with a temporary Git repository that Git lists an existing linked checkout with spaces in its path and reports its staged, unstaged, and untracked changes when opened in place. This covers the Git behavior. End-to-end import and session resume still need verification against a real Orca installation.

## Proposed first version

1. Add **Import from Orca** to the Projects UI. Read Orca’s local project and worktree lists and verify each checkout and branch against Git. Preview the projects and worktrees the user can select, along with reasons for skipped entries such as missing paths, duplicates, and remote workspaces.
2. Merge the selected projects into the existing project list and register the selected checkouts as plain worktrees under those projects. Keep each original path and branch. Bring over display names and GitHub PR numbers where the metadata maps cleanly. Deduplicate by canonical checkout path so retrying the import is safe.
3. Treat imported checkouts as externally managed. **Remove from openOrchestra** should unregister the entry and preserve the checkout and branch. Review both archive and delete handlers before exposing those actions for imported worktrees. Today, archive removes the checkout, and delete removes the checkout and branch. [Current lifecycle behavior](../../crates/worktrees/src/lib.rs#L227)
4. Check the import with a real Orca installation, a dirty checkout, duplicate or missing paths, and an already-registered project. Confirm that a second import creates no duplicates and that removing an imported entry preserves the staged, unstaged, and untracked files.

Keeping the original paths also gives Claude Code and Codex a way to resume a conversation if their CLI can see the native session data. openOrchestra already has directory-scoped resume support for restarts. Automatically matching each Orca agent tab to its exact session would need separate verification and an explicit session mapping. [Existing resume support](../../crates/agent-runtime/src/lib.rs#L320)
