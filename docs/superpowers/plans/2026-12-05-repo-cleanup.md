# Repo Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix stale docs, archive finished historical notes, and split the largest harness-app source files along existing module seams, with no change in behavior.

**Architecture:** The docs tasks only edit text and move files with `git mv`, updating every reference. The code tasks are pure moves. Whole items (with their doc comments and attributes) go into new sibling modules, declared next to the existing `factory_*` modules in `crates/harness-app/src/workspace.rs`. Visibility is widened only as far as needed (`pub(super)`, or `pub(crate)` when another module already calls the item). Nothing is renamed or rewritten.

**Tech Stack:** Rust (harness-app is a standalone Cargo workspace on gpui/zed), Markdown.

**Spec:** None. This plan comes from the repo audit of 2026-12-05. Its findings are summarized under Background.

## Background (the audit's findings)

- Four plans in `docs/plans/` have wrong status lines: they say "nothing implemented" or "draft" for work that shipped.
- `Cargo.toml` says harness-app is standalone "for the spike phase". The exclusion is still right, but the reason is out of date.
- Early spike and milestone notes (`docs/spike2-notes.md`, `docs/m1-gh-verification.md`, `docs/m2-pi-pin.md`) are finished history. Source comments and tests still cite them.
- `docs/2026-07-22-main-diff-editor-design.md` sits loose at the top of `docs/`.
- Several harness-app files are too big:
  - `workspace/factory.rs` is 19,367 lines: about 10,950 of code and 8,400 of tests.
  - `browser_pane/webview.rs` holds an inline `mod mac` of about 2,000 lines. Its Windows sibling already lives in `webview_win.rs`.
  - `workspace/ui/factory_view.rs` has about 1,000 lines of render methods. They can be separated from its state and sync code.

## Global Constraints

- Build and test harness-app **from `crates/harness-app`**. The root workspace excludes it, so a root `cargo` run skips it and passes falsely.
- **Never run `cargo fmt`** in harness-app. The crate is not fmt-clean, and fmt rewrites about 65 unrelated files.
- Code tasks must be **move-only**. No renames, no logic edits, no reordering of match arms or statements. The only allowed edits are:
  - `use` lines
  - visibility modifiers (`pub(super)` / `pub(crate)`)
  - `mod` declarations
  - fixing intra-doc links that the move broke
- Clippy must stay clean: `cargo clippy --all-targets -- -D warnings`. CI runs exactly that command on macOS and Windows.
- The Windows build of harness-app can only be checked in CI. Moved code inside `#[cfg(windows)]` or `#[cfg(not(target_os = "macos"))]` must keep its attribute, and its imports must keep compiling under that cfg.
- No CHANGELOG.md line. Nothing here is user-visible.
- One commit per task. Commit messages end with the attribution line the session gives.
- Line numbers below are as of commit `8b1ba6d`. Confirm each item's boundaries by reading before moving it.

## Review Focus

1. **A cfg-gated import or item is dropped in a move.** The macOS build passes but the Windows CI job fails. Expect every `#[cfg(...)]` on a moved item or `use` to come along. Check by grepping the new file for `cfg(` and comparing with the old range.
2. **A test-only helper loses its `#[cfg(test)]`.** For example, `proof_files` at `factory.rs:3157`. Without the attribute it becomes dead code in a non-test build, and clippy fails with `dead_code`. Expect test-only helpers to stay gated, and `cargo clippy --all-targets` to stay clean.
3. **A move hides an edit.** Expect the diff to be moves only. Check with the move-only check in each task: `git diff --color-moved=plain --color-moved-ws=allow-indentation-change`. Every line it shows as added must be a `use`, `mod`, visibility or doc-link line.
4. **The factory.rs test module stops seeing a moved item.** Its tests use `use super::*`. Expect them to compile unchanged, because `factory.rs` imports each new module's items. Check with `cargo test --bin harness-app factory` after each split.
5. **A doc reference to a moved Markdown file goes stale.** Expect `git grep` for each old path to return nothing outside `docs/superpowers/`. Those dated plans and specs are historical records and are left as written.

---

### Task 1: Correct stale status lines and comments

**Files:**
- Modify: `docs/plans/2026-11-26-software-factory.md` (the `Status:` line)
- Modify: `docs/plans/2026-12-05-task-environments.md` (lines 3–5)
- Modify: `docs/plans/2026-07-26-worktree-bootstrap-scripts.md` (the `**Status:**` line)
- Modify: `docs/plans/2026-11-18-linux-windows-support.md` (line 3)
- Modify: `Cargo.toml:21-23`
- Modify: `.gitignore` (remove the `.spike3-sync.tar.gz` line)

- [ ] **Step 1: Software factory plan.** Replace the status with: `Status: proposed on 2026-11-26 and built in milestones M1 to M6 (PR #32 and later). The code is in crates/factory and the factory_*.rs modules of harness-app; each milestone's design is in docs/superpowers/specs/.`
- [ ] **Step 2: Task environments plan.** Replace "Nothing implemented yet. Milestone 2 (the `sbx` spike) is done; its answers are below." with: `Milestones 1 (#41), 2 (the sbx spike, #40), 3 (#55) and 4 (#53) are built.` Keep the rest of the paragraph. First confirm with `git log --oneline -i --grep='Task environments'` that no later milestone has landed.
- [ ] **Step 3: Worktree bootstrap plan.** Replace the status with: `**Status:** Built in PR #3 (worktree bootstrap scripts; see crates/worktrees/src/hooks.rs and .openorchestra/hooks.toml).`
- [ ] **Step 4: Linux and Windows plan.** Rewrite line 3 to match what the README's "Windows (beta)" section says shipped: Windows 10/11 builds from source in beta, and Linux is still not supported. Keep "File and line references are as of commit `1f5dd98`."
- [ ] **Step 5: Cargo.toml comment.** Replace the "for the spike phase" sentence with a reason that is still true: harness-app pulls in the zed git dependency cone, so keeping it out of this workspace lets the headless crates build fast with their own lockfile. Do not change `exclude`.
- [ ] **Step 6: .gitignore.** Delete the `.spike3-sync.tar.gz` line.
- [ ] **Step 7: Verify.** Run `git grep -n 'Nothing implemented yet' docs/plans`. Expected: no hits in the four files above. Run `cargo metadata --no-deps --format-version 1 >/dev/null` from the repo root. Expected: exit 0.
- [ ] **Step 8: Commit**

```bash
git add docs/plans Cargo.toml .gitignore
git commit -m "docs: correct stale plan status lines and the harness-app exclude comment"
```

### Task 2: Archive the finished spike and milestone notes

**Files:**
- Move: `docs/spike2-notes.md` → `docs/archive/spike2-notes.md`
- Move: `docs/m1-gh-verification.md` → `docs/archive/m1-gh-verification.md`
- Move: `docs/m2-pi-pin.md` → `docs/archive/m2-pi-pin.md`
- Move: `docs/2026-07-22-main-diff-editor-design.md` → `docs/superpowers/specs/2026-07-22-main-diff-editor-design.md`
- Create: `docs/archive/README.md`
- Modify (references, as found at `8b1ba6d`):
  - `crates/status-watch/src/lib.rs:4`
  - `crates/forge/src/gh.rs:979`
  - `crates/forge/tests/gh_parsing.rs:9,205`
  - `crates/harness-app/src/platform.rs:225`
  - `crates/agent-runtime/src/pi.rs:14`
  - `docs/architecture.md:360,372,376,388,456,458,555`

Leave these where they are; they are still in active use:
- `docs/windows-port-test-checklist.md` (CONTRIBUTING.md uses it for what CI can't check)
- `docs/harness-ui/` (the design reference `workspace.rs` cites)
- `crates/harness-app/SPIKE_NOTES.md` (the crate README links it)
- `docs/architecture.md`

- [ ] **Step 1:** Move the four files with `git mv`, so their history follows them.
- [ ] **Step 2:** Write `docs/archive/README.md`, about 3 lines. It says these are finished records of early spikes and milestones, kept because source comments cite them, and that current behavior is in the source and crate READMEs.
- [ ] **Step 3:** Update every reference listed above to the new path. Do not edit files under `docs/superpowers/`: they are dated records.
- [ ] **Step 4: Verify.** Run `git grep -nE 'docs/(spike2-notes|m1-gh-verification|m2-pi-pin)\.md|docs/2026-07-22-main-diff-editor' -- ':!docs/superpowers'`. Expected: no output. `docs/architecture.md:360` names `spike2-notes.md` without a path, so that grep misses it; check it by eye.
- [ ] **Step 5: Build the headless crates.** These are comment-only edits. Run `make test` from the repo root. Expected: passes.
- [ ] **Step 6: Commit**

```bash
git add -A docs crates/status-watch crates/forge crates/harness-app/src/platform.rs crates/agent-runtime/src/pi.rs
git commit -m "docs: archive the finished spike and milestone notes"
```

### Task 3: Record the harness-app baseline

**Files:** none

- [ ] **Step 1:** From `crates/harness-app`, run `cargo clippy --all-targets -- -D warnings`. Expected: clean. If it is not clean on `8b1ba6d`, stop and report. The code tasks must not start from a red build.
- [ ] **Step 2:** Run `cargo test --bin harness-app 2>&1 | grep -E '^test result'`. Save the passed, failed and ignored counts in the task notes. Every later task must reproduce these counts exactly.

### Task 4: Move `mod mac` out of `webview.rs`

**Files:**
- Create: `crates/harness-app/src/browser_pane/webview_mac.rs`
- Modify: `crates/harness-app/src/browser_pane/webview.rs:1400-3405` (the `#[cfg(target_os = "macos")] mod mac { … }` block, including its nested `mod tests` at about line 3273)

**Interfaces:**
- Produces: the same `mac` module, re-exported at `webview.rs:1291-1295` exactly as now.

- [ ] **Step 1:** Cut the body of `mod mac { … }`, without the braces, into `webview_mac.rs`. Remove one level of indentation, and copy the file-level doc comment style of `webview_win.rs`. In `webview.rs`, replace the block with:

```rust
/// WKWebView in a child view of gpui's (see the file's docs).
#[cfg(target_os = "macos")]
#[path = "webview_mac.rs"]
mod mac;
```

- [ ] **Step 2:** From `crates/harness-app`, run clippy and the tests as in Task 3. Expected: clean, and the same counts as the baseline.
- [ ] **Step 3: Move-only check.** Run `git diff --color-moved=plain --color-moved-ws=allow-indentation-change -- src/browser_pane`. Expected: the only non-moved lines are the new `mod mac;` declaration and the new file's top doc comment.
- [ ] **Step 4: Commit**

```bash
git add src/browser_pane/webview.rs src/browser_pane/webview_mac.rs
git commit -m "refactor(browser): move the macOS web view into webview_mac.rs"
```

### Tasks 5–11: Split `workspace/factory.rs` into sibling modules

Every one of these tasks follows the same recipe. Each task below lists only its file and the items it moves.

**Recipe:**
1. **Create the new file.**
   - Give it a `//!` doc comment of 2–4 lines saying what it holds, in the style of `factory_ci.rs`.
   - Start it with `use super::*;` plus the specific `use` lines its items need, copied from the top of `factory.rs`.
2. **Move the items.** Move each listed item whole: doc comment, attributes and body.
   - For methods, wrap them in their own `impl HarnessWorkspace { … }` block in the new file.
   - A moved private item, or a private method still called from `factory.rs` or another module, becomes `pub(super)`. Keep items that are already `pub(crate)` as they are.
   - An item left in `factory.rs` that the moved code calls also becomes `pub(super)`.
3. **Declare the module.** Add `mod <name>;` beside `mod factory_link;` in `crates/harness-app/src/workspace.rs` (around line 1451).
4. **Keep the test module working.** Add `use super::<name>::*;` near the top of `factory.rs`, so its test module (`use super::*`) and its remaining code still resolve the moved names. Leave the tests in `factory.rs`.
5. **Verify.** From `crates/harness-app`, run clippy and the tests as in Task 3. Expected: clean, and the baseline counts.
6. **Move-only check.** Run `git diff --color-moved=plain --color-moved-ws=allow-indentation-change -- src/workspace`. Expected: every non-moved line is a `use`, `mod` or visibility change.
7. **Commit.** Use the message `refactor(factory): move <what> into <name>.rs`.

#### Task 5: `factory_workflows.rs`: loading workflows
Items (about lines 1103–1290): `DEFAULT_WORKFLOW`, `Origin` and its impl, `WorkflowSource`, `load_workflows`, `loaded_workflows`, `workflow_warnings`, `workflow_named`, `unlisted_workflow_note`.

#### Task 6: `factory_skills.rs`: skill review and approval
- Free items (about lines 1371–1609): `StaleApproval`, `after_stale_approval`, `held_for_skill`, `early_skill_due`, `early_skill_review`, `run_skill_review`, `SKILL_SHOWN_MAX`, `SkillAsk` and its impl, `EarlyApproval`, `early_approval`, `skill_ask`, `ask_reusable`, `head_text`.
- Methods: `factory_hold_for_skill` through `factory_skill_approved` (about lines 8025–8196), plus `factory_discard_skill` (about line 8778).

#### Task 7: `factory_deliver.rs`: building and opening the PR
- Free items: `MAX_RISK_REPORT` through `body_ref` and its helpers (about lines 3021–3306); `KEPT_THEIR_BODY` through `change_hash` (about lines 5043–5481), which includes `UPLOAD_FAILED`, `Delivered` and `rewrite_after_partial_upload`.
- Methods: `factory_pr_request` through `finish_factory_job` (about lines 8426–8975). This range includes `run_factory_deliver`, `factory_deliver`, `factory_hold`, the held-ready and retry-held methods, `run_factory_open_pr` and `push_and_open_pr`. It excludes `factory_discard_skill`, which Task 6 takes.
- Keep `#[cfg(test)]` on `proof_files`.

#### Task 8: `factory_restack.rs`: syncing the base and restacking
- Free items: `run_branch` and `sync_cut` (about lines 3307–3380); `DIRTY_TREE_NOTE` through `forge_error_text` (about lines 3837–4996), which includes `GIT_JOB_HARDENING`, `DeadlineRunner` and its impls, `restack_ended`, `push_refused_note` and `restack_note`; the `impl Deadlines for DeadlineRunner` at about line 4997.
- Methods: `run_factory_sync_base` through `factory_set_cut_from` (about lines 8976–9229).

#### Task 9: `factory_ci_watch.rs`: the CI watch loop
Methods: `run_factory_watch_ci` through `factory_ci_merged` (about lines 9230–9549). `factory_ci.rs` keeps the pure decision logic ("No gpui and no clock"). This new file holds the workspace side that drives it.

#### Task 10: `factory_stalls.rs`: stalled screens and usage limits
Methods: the two whole `impl HarnessWorkspace` blocks at about lines 9945–10112 (`factory_tab_screen`, `factory_screen_stop`, `factory_park_on_screen`) and 10115–10492 (`factory_tick_limited` through `factory_limit_fresh` and the method after it). `factory_screen.rs` and `factory_queue.rs` stay pure.

#### Task 11: `factory_controls.rs`: run controls
Methods: the whole `impl HarnessWorkspace` block at about lines 10496–10947. It includes `factory_stop_idea`, `factory_unpause` and the controls around them.

- [ ] **After Task 11:** Run `wc -l crates/harness-app/src/workspace/factory.rs`. Expected: about 14,700 lines, about 6,300 of them code (the tests stay put). Note the figure in the PR description.

### Task 12: Split the render methods out of `ui/factory_view.rs`

**Files:**
- Create: `crates/harness-app/src/workspace/ui/factory_run_render.rs`
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs:2377-3365`
- Modify: `crates/harness-app/src/workspace/ui.rs:25` (add `mod factory_run_render;` beside `pub(crate) mod factory_view;`)

- [ ] **Step 1:** Move the methods from `render_factory_empty` through `render_factory_graph` (about lines 2377–3365) into an `impl HarnessWorkspace` block in the new file. That range covers `factory_graph_width`, `render_factory_header`, `factory_stage_tab`, `render_factory_run_controls`, `render_factory_restack`, `render_mark_done_question` and `render_factory_run_menu`. Also move the free helpers that only these methods use, such as `state_pill`, `header_pill`, `HeaderControls`, `header_controls` and `pipeline_label`. Find them with `grep -n` on each helper's name.
- [ ] **Step 2:** Update the paragraph at the end of `factory_view.rs`'s `//!` doc comment. It lists which file holds what; add that the run header, controls and menus are `factory_run_render`'s.
- [ ] **Step 3:** Verify with clippy, the baseline test counts and the move-only check, as in the recipe.
- [ ] **Step 4: Commit**

```bash
git add src/workspace/ui
git commit -m "refactor(factory): move the Factory view's run rendering into factory_run_render.rs"
```

### Task 13: Open the PR

- [ ] **Step 1:** Push the branch and open one PR. List each task's commit in the description, along with the `factory.rs` line count before and after, and the unchanged test counts. Say that the Windows `app-windows` CI job is the only check of the cfg-gated moves.
- [ ] **Step 2:** Wait for CI. If `app-windows` fails on an unresolved import, the cause is a cfg-gated `use` that did not move. Fix it in a follow-up commit on the same branch.

## Not in this plan

- **Moving test modules into separate `tests.rs` files.** Candidates: `factory.rs` (about 8,400 lines), `factory/src/run.rs` (about 3,440) and `factory_board.rs` (about 2,570). No crate does this today, so it is a new convention to decide first. Also, `factory_board::tests` is `pub(crate)`, and `factory_load.rs` and `factory.rs` import its helpers.
- **Moving `factory.rs` tests next to the code they test** in the new modules. Do this as a follow-up once the splits have landed.
- **Docs layout.** Specs and plans live in three places (`docs/plans`, `docs/specs`, `docs/superpowers/{plans,specs}`). Choosing one layout is a separate decision.
- **Local disk.** About 123 GB of `target/` folders, 2.6 GB of old DMGs in `dist/`, and merged local branches. The owner clears these by hand while the Dev app is not running.
