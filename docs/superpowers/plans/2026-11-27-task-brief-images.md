# Images in task briefs — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Images dropped or pasted into the New Task Brief are saved with the task and reach every agent, factory stages included.

**Architecture:** `crates/worktrees` stores attachments next to `brief.md` and lists them in it; the New Task dialog collects image files from drop and paste; agent launch adds each kind's native attach flag; the factory's request input lists the images.

**Tech Stack:** Rust, GPUI (`ExternalPaths` drop, clipboard image entries).

**Spec:** `docs/superpowers/specs/2026-11-27-task-brief-images-design.md`

## Global Constraints

- Attachments live in `tasks/<slug>/attachments/`; never in the repo or worktree.
- Accepted extensions (case-insensitive): `png`, `jpg`, `jpeg`, `gif`, `webp`; at most 10 images; at most 20 MB each.
- Copy: the brief's section heading `## Attached images`, one `- <absolute path>` line per image; refusal notes `‘<file>’ is not an image (PNG, JPEG, GIF or WebP)`, `‘<file>’ is over 20 MB`, `A brief takes at most 10 images`.
- Codex: one `-i <path>` per image before the prompt; Pi: one `@<path>` per image before the prompt; Claude Code: paths only (through the brief).
- Build/test harness-app from its own directory (`cargo test && cargo clippy --all-targets -- -D warnings`), never `cargo fmt` there; `cargo test -p worktrees` and `cargo fmt -p worktrees --check` for the worktrees crate.
- Commits end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; one CHANGELOG `### Added` line: `- Task briefs take images: drop or paste them into New Task's Brief, and every agent on the task sees them.`

## Review Focus

1. **Two images with the same name** (two `screenshot.png` from different folders) both survive as `screenshot.png` and `screenshot-2.png` (Task 1 test `same_names_get_numbered`).
2. **A path with spaces or quotes** reaches Codex/Pi as a single argument (Task 3 test `attach_flags_keep_odd_paths_whole`).
3. **A pasted image** (no file on disk) is saved as `pasted-<n>.png` (Task 2 test via the pure helper `pasted_name`).

---

### Task 1: Attachments in the task folder

**Files:** Modify `crates/worktrees/src/tasks.rs`.

**Produces:**
- `pub fn task_attachments_dir(tasks_root: &Path, slug: &str) -> PathBuf`
- `pub fn save_attachments(tasks_root: &Path, slug: &str, files: &[Attachment]) -> io::Result<Vec<PathBuf>>` where `pub enum Attachment { File(PathBuf), Bytes { name: String, data: Vec<u8> } }` — copies/writes into the dir, numbering clashes.
- `pub fn read_task_attachments(tasks_root: &Path, slug: &str) -> Vec<PathBuf>` (sorted).
- `write_task_brief` gains `attachments: &[PathBuf]` and appends the `## Attached images` section when non-empty.

- [ ] Tests: `same_names_get_numbered`; `brief_lists_attached_images`; `no_attachments_no_section`. RED, implement, GREEN; worktrees checks. Commit `feat(worktrees): tasks keep attached images next to their brief`.

### Task 2: New Task collects images

**Files:** Modify `crates/harness-app/src/workspace/ui/new_task.rs`, `workspace/actions/tasks.rs` (submit), the dialog state.

**Produces:** the dialog holds `Vec<Attachment>`; the Brief accepts `ExternalPaths` drops and clipboard images (paste with an image on the clipboard adds it, text paste unchanged); thumbnails (about 64 px) in a row under the Brief with ✕; refusals per Global Constraints as a note under the Brief; pure helpers `accept_image(path, size) -> Result<(), String>` and `pasted_name(n) -> String`.

- [ ] Tests: `accept_image_rules` (extensions, size, count), `pasted_name_numbers`. Implement; on Create pass the attachments to `save_attachments` and their saved paths to `write_task_brief`. App checks. Commit `feat(app): drop or paste images into a task's brief`.

### Task 3: Agents get the images

**Files:** Modify the agent launch path in `crates/harness-app/src/workspace/state.rs` (`FirstTurn` / `AgentLaunchPrep::resolve`), `workspace/factory.rs` (request input).

**Produces:** `pub(crate) fn attach_flags(kind: &AgentKind, images: &[PathBuf]) -> Vec<String>` (Codex `-i`, Pi `@path`, others none) applied before the first prompt for agent tabs of a task with attachments (plain and factory first turns); the factory's `request` input is the brief text followed by the attached images section (from `read_task_attachments`).

- [ ] Tests: `attach_flags_per_agent`, `attach_flags_keep_odd_paths_whole`, `factory_request_lists_images`. App checks. CHANGELOG line. Commit `feat(app): agents receive a task's attached images`.
