# Sidebar Rail, Phase 1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the sidebar's stacked sections with a left icon rail plus a foldable list panel, move the tools panel's tabs to a right icon rail, and move CPU/memory to the top bar.

**Architecture:** A new `ui/rail.rs` holds the rail section model, the click rules (pure, tested) and both rails' rendering. `render_sidebar` becomes the list panel, showing one section at a time from `prefs.rail_section`. The Factory view and Workflows page give their list columns to the panel when it is showing Factories. The tools panel loses its tab strip to the tools rail. The top bar trades its two toggles for a CPU/memory chip that opens today's resource band.

**Tech Stack:** Rust, gpui (Zed's UI crate), serde prefs in `~/.openorchestra/prefs.json`.

**Spec:** `docs/superpowers/specs/2026-12-04-sidebar-rail-design.md` (design canvas: https://claude.ai/artifact/YNkDd27ux3jgdcjZfu4ygM, boards A and B).

## Global Constraints

- Build, test and clippy from `crates/harness-app` itself (`cd crates/harness-app && cargo test`); the root workspace silently skips this crate.
- Never run `cargo fmt` in harness-app: it rewrites about 65 unrelated files.
- App text: no em-dashes, no Oxford commas. Lists that only show things close with **Close**.
- Rail order exactly: Tasks, Factories on top; Projects, Archived at the foot. (Needs you comes in phase 2, at the top.)
- Rail widths: left 56 px with 40 px buttons and 20 px icons; tools rail 48 px with 36 px buttons and 18 px icons.
- Icons: Tasks `icons/list_todo.svg`, Factories `icons/oo/factory.svg`, Projects `icons/folder.svg`, Archived `icons/archive.svg`, Files `icons/file_tree.svg`, Git `icons/git_branch.svg`, Review `icons/chat.svg`, Ports `icons/server.svg`, Devices `icons/oo/devices.svg`.
- Badge colours from `HarnessTheme`: needs you `hx.amber`, working `hx.accent`, Git `hx.amber`, Review `hx.accent`, Ports `hx.green`.
- Devices (`ToolTab::Device`) stays macOS-only (`#[cfg(target_os = "macos")]`); its label becomes "Devices".
- Keep ⌘B (list panel) and ⌘⇧B (tools panel). ⌘1–⌘9 stay as tab shortcuts; no section shortcuts in this phase.
- Keep `app_menu_button()` in the top bar: on Windows and Linux it is how Settings is reached.
- Each user-visible commit adds a line under CHANGELOG.md **Unreleased**.
- Visual checks only in an isolated scratch app with its own HOME and TMUX_TMPDIR, never the user's running Dev app.

## Review Focus

1. **Panel folded while on Factories:** with `sidebar_open == false` the Factory view and Workflows page must draw their own list column again, or there is no way to pick a run. Pinned by `factory_list_in_panel` tests (Task 3).
2. **A run opened from elsewhere** (a notification, the conductor, a task's Factory tab) while the rail is on Tasks: the rail moves to Factories, so the panel never shows Tasks beside a run page. Pinned by `section_for_center_page` tests (Task 3).
3. **Prefs from another build:** a missing or unknown `rail_section` reads as Tasks, and an older build reading the new prefs ignores the field instead of resetting every pref. Pinned by the lenient-read test (Task 1).
4. **Fresh install with no projects or tasks:** the Tasks panel shows its empty line with +; Projects shows "No projects yet". Covered in Task 2's visual check.
5. **A Factory/Workflows page is open when you click Tasks or Projects:** the page closes so the task or project you pick is visible. Pinned by `rail_click` + `leaves_center_page` tests (Task 3).

---

### Task 1: Rail section pref and click rules

**Files:**
- Create: `crates/harness-app/src/workspace/ui/rail.rs`
- Modify: `crates/harness-app/src/workspace/ui.rs` (add `pub(crate) mod rail;`)
- Modify: `crates/harness-app/src/workspace/prefs.rs` (new field and its default)

**Interfaces:**
- Produces, in `rail.rs`:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)] #[serde(rename_all = "lowercase")] pub(crate) enum RailSection { #[default] Tasks, Factories, Projects, Archived }` with `pub(crate) fn title(self) -> &'static str` ("Tasks", "Factories", "Projects", "Archived") and `pub(crate) fn deserialize_lenient` shaped like `ToolTab::deserialize_lenient` (prefs.rs:44).
  - `pub(crate) fn rail_click(current: RailSection, open: bool, clicked: RailSection) -> (RailSection, bool)`: same section while open folds it; anything else shows `clicked` with the panel open.
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub(crate) enum ToolClick { Fold, Show(ToolTab) }` and `pub(crate) fn tool_click(open: bool, current: ToolTab, clicked: ToolTab) -> ToolClick`.
- Produces, in `Prefs`: `#[serde(default, deserialize_with = "RailSection::deserialize_lenient")] pub(crate) rail_section: RailSection`.

- [ ] **Step 1: Write the failing tests** in `rail.rs` `#[cfg(test)] mod tests`:

```rust
#[test]
fn clicking_the_open_section_folds_the_panel() {
    assert_eq!(rail_click(RailSection::Tasks, true, RailSection::Tasks), (RailSection::Tasks, false));
}
#[test]
fn clicking_the_folded_section_opens_it() {
    assert_eq!(rail_click(RailSection::Tasks, false, RailSection::Tasks), (RailSection::Tasks, true));
}
#[test]
fn clicking_another_section_shows_it_open() {
    assert_eq!(rail_click(RailSection::Tasks, false, RailSection::Factories), (RailSection::Factories, true));
    assert_eq!(rail_click(RailSection::Tasks, true, RailSection::Archived), (RailSection::Archived, true));
}
#[test]
fn clicking_the_shown_tool_folds_the_tools_panel() {
    assert_eq!(tool_click(true, ToolTab::Git, ToolTab::Git), ToolClick::Fold);
    assert_eq!(tool_click(false, ToolTab::Git, ToolTab::Git), ToolClick::Show(ToolTab::Git));
    assert_eq!(tool_click(true, ToolTab::Git, ToolTab::Ports), ToolClick::Show(ToolTab::Ports));
}
```

And in `prefs.rs`'s tests, beside the `tool_tab` round-trips:

```rust
#[test]
fn rail_section_reads_leniently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prefs.json");
    for (json, want) in [
        (r#"{"rail_section":"inbox"}"#, RailSection::Tasks),
        (r#"{}"#, RailSection::Tasks),
        (r#"{"rail_section":"factories"}"#, RailSection::Factories),
    ] {
        std::fs::write(&path, json).unwrap();
        assert_eq!(load_prefs(&path).rail_section, want, "{json}");
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cd crates/harness-app && cargo test rail`
Expected: compile errors for `rail_click`, `tool_click`, `RailSection`.

- [ ] **Step 3: Implement** the enum, both functions and the `Prefs` field (`rail_section: RailSection::default()` in `Prefs::default`).

- [ ] **Step 4: Run the tests**

Run: `cd crates/harness-app && cargo test rail && cargo test prefs`
Expected: PASS.

- [ ] **Step 5: Commit** `feat(sidebar): rail sections and their click rules` (no changelog line: nothing visible yet).

---

### Task 2: Left rail and the list panel

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/rail.rs` (rendering)
- Modify: `crates/harness-app/src/workspace/ui/sidebar.rs` (`render_sidebar` → list panel; remove the STATS head, the Factories and Workflows entries, the TASKS/PROJECTS section headers and `tasks_max_share`)
- Modify: `crates/harness-app/src/workspace/ui/sidebar.rs` `SidebarSection` (drop `Stats`, `Tasks`, `Projects`; keep `PortsTask`, `PortsOther`) and the prefs test that pins its keys (`prefs.rs` `section_labels_are_the_persistence_keys` → pins only the Ports keys)
- Modify: `crates/harness-app/src/workspace/render.rs:98-104` (rail always, then panel + splitter when `sidebar_open`)
- Modify: `crates/harness-app/src/workspace/navigation.rs` (`toggle_sidebar` unchanged; add `pick_rail_section`)

**Interfaces:**
- Consumes: `rail_click`, `RailSection` (Task 1).
- Produces:
  - `impl HarnessWorkspace { pub(crate) fn render_left_rail(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement }` in `rail.rs`.
  - `pub(crate) fn pick_rail_section(&mut self, clicked: RailSection, window: &mut Window, cx: &mut Context<Self>)` in `navigation.rs`: applies `rail_click` to `prefs.rail_section`/`prefs.sidebar_open`, saves prefs, notifies. (Task 3 adds the center-page side.)
  - `fn rail_button(hx, id: &'static str, icon: &'static str, label: SharedString, selected: bool, badge: Option<(usize, Rgba)>) -> Stateful<Div>` in `rail.rs`, shared by both rails.
  - `fn panel_header(&self, hx, title: &'static str, actions: Vec<AnyElement>, cx) -> AnyElement` in `sidebar.rs`, ending in a « button that sets `prefs.sidebar_open = false`.

- [ ] **Step 1: Render the rail.** Buttons per Global Constraints; selected = `prefs.rail_section == s && prefs.sidebar_open`, drawn with `selected_row_bg(hx)` and `hx.accent` icon colour; a 2 px accent edge is not used on rail buttons. Tooltip = the section title (counts come in Task 4). `role(Button)` and `aria_label` = the title. On click: `pick_rail_section`.

- [ ] **Step 2: Turn `render_sidebar` into the panel.** Width `prefs.sidebar_width`, `bg1`, right border. Header via `panel_header`; body by section:
  - Tasks: today's task rows (`sidebar_sort::sorted_by_name` + `render_task_row`), scrolling, with the "No tasks. Click + to start one" line when empty; header action = `tasks_add_button`.
  - Projects: today's repo groups (`repos_shown` + `render_repo_group`) and `render_legacy_hooks_notice` at the foot; header actions = the sort button and `projects_add_button`; "No projects yet" when there are none.
  - Archived: the two rows `render_archived_entries` draws today (without its top border), or "Nothing archived." when both counts are 0.
  - Factories: a placeholder line until Task 3.

- [ ] **Step 3: Wire `render.rs`**: `render_left_rail` first, always; then, when `sidebar_open`, the panel and `Drag::Sidebar` splitter as today.

- [ ] **Step 4: Remove the dead pieces** listed under Files, fix the tests that named them (`tasks_cap_only_applies_while_projects_is_open` goes; `section_labels_are_the_persistence_keys` pins only `PortsTask`/`PortsOther`).

- [ ] **Step 5: Check**

Run: `cd crates/harness-app && cargo test && cargo clippy --tests 2>&1 | grep -E "^(warning|error)" | head`
Expected: tests pass, no new warnings.

- [ ] **Step 6: Visual check** in the scratch app: each rail icon shows its list; clicking the shown icon folds the panel; ⌘B still toggles; resizing the panel still works; a fresh HOME shows the empty Tasks and Projects lines.

- [ ] **Step 7: Commit** with a CHANGELOG **Changed** line: "The sidebar is an icon rail (Tasks, Factories, Projects, Archived) with a list panel beside it. Click an icon to show its list there; click it again, or «, to fold the panel. ⌘B still toggles it."

---

### Task 3: Factories in the list panel

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/rail.rs` (pure rules below)
- Modify: `crates/harness-app/src/workspace/ui/sidebar.rs` (Factories body)
- Modify: `crates/harness-app/src/workspace/ui/factory_view.rs:2288-2301` (list column only when the panel isn't showing it) and `open_factory_view` (sets the section)
- Modify: `crates/harness-app/src/workspace/ui/workflows_view.rs` (same in `render_workflows_view` and `open_workflows_view`; `render_workflows_list` becomes `pub(crate)`)
- Modify: `crates/harness-app/src/workspace/ui/factory_list.rs:262` (`render_factory_list` becomes `pub(crate)`)
- Modify: `crates/harness-app/src/workspace/navigation.rs` (`pick_rail_section` opens or closes the center page)

**Interfaces:**
- Consumes: `RailSection`, `pick_rail_section` (Tasks 1–2).
- Produces in `rail.rs`:
  - `pub(crate) fn factory_list_in_panel(sidebar_open: bool, section: RailSection) -> bool` (true only for open + Factories).
  - `pub(crate) fn leaves_center_page(from: RailSection, to: RailSection) -> bool` (true when `from == Factories && to != Factories`).
  - `pub(crate) fn section_for_center_page() -> RailSection` returning `Factories` (one place that says which section owns the pages; `open_factory_view` and `open_workflows_view` set `prefs.rail_section` from it).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_panel_hosts_the_factory_lists_only_while_it_shows_factories() {
    assert!(factory_list_in_panel(true, RailSection::Factories));
    assert!(!factory_list_in_panel(false, RailSection::Factories));
    assert!(!factory_list_in_panel(true, RailSection::Tasks));
}
#[test]
fn leaving_factories_closes_the_center_page() {
    assert!(leaves_center_page(RailSection::Factories, RailSection::Tasks));
    assert!(leaves_center_page(RailSection::Factories, RailSection::Projects));
    assert!(!leaves_center_page(RailSection::Factories, RailSection::Factories));
    assert!(!leaves_center_page(RailSection::Tasks, RailSection::Projects));
}
#[test]
fn run_and_workflow_pages_belong_to_factories() {
    assert_eq!(section_for_center_page(), RailSection::Factories);
}
```

- [ ] **Step 2: Run them to see them fail** (`cargo test rail`; expected: unresolved names).

- [ ] **Step 3: Implement the rules**, then use them:
  - `pick_rail_section`: if `leaves_center_page(old, new)` → `close_center_page`; if the new section is Factories and `!center_covered()` → `open_factory_view(None, false, …)`.
  - `open_factory_view` / `open_workflows_view`: set `prefs.rail_section = section_for_center_page()` (do not change `sidebar_open`).
  - Factory view and Workflows page: draw their `LIST_W` column only when `!factory_list_in_panel(prefs.sidebar_open, prefs.rail_section)`.
  - Factories panel body: a two-button switch, **Runs** and **Workflows**, the shown one being whichever page is open (Runs → `open_factory_view(None, false, …)`, Workflows → `open_workflows_view`), above that page's own list (`render_factory_list(view, …)` or `render_workflows_list(view, …)`). The header has no + in this phase.

- [ ] **Step 4: Run the tests** (`cargo test` in `crates/harness-app`; expected PASS).

- [ ] **Step 5: Visual check:** Factories shows Runs with the run list and the run at full width; Workflows switches the page and the list; folding the panel brings each page's own list back; clicking Tasks closes the page; opening a run from a notification while on Tasks moves the rail to Factories.

- [ ] **Step 6: Commit** with a CHANGELOG **Changed** line: "Factories and Workflows are one rail entry: its panel switches between Runs and Workflows, and the run or workflow you pick gets the full width."

---

### Task 4: Rail badges and names with counts

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/rail.rs`

**Interfaces:**
- Consumes: `factory_entry_summary()` (factory_view.rs:2132, `(need_you, line)`), `agent_look(&Path) -> Look` (state/alerts.rs:121), `Look::needs_you()`, `Look::Working(_)`.
- Produces:
  - `pub(crate) enum BadgeTone { NeedsYou, Working }`
  - `pub(crate) fn tasks_badge(working: usize, needs_you: usize) -> Option<(usize, BadgeTone)>`: needs you wins; working next; none when both are 0.
  - `pub(crate) fn rail_tip(title: &str, working: usize, needs_you: usize) -> String`: "Tasks", "Tasks · 2 working", "Tasks · 1 needs you", "Tasks · 1 needs you, 2 working".
  - `fn task_activity(&self) -> (usize, usize)` on `HarnessWorkspace`: per live task, its members' and (multi-project) coordinator's looks; a task counts once, as needs-you if any look needs you, else working if any is `Working`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn needs_you_outranks_working_on_the_tasks_badge() {
    assert_eq!(tasks_badge(2, 1), Some((1, BadgeTone::NeedsYou)));
    assert_eq!(tasks_badge(2, 0), Some((2, BadgeTone::Working)));
    assert_eq!(tasks_badge(0, 0), None);
}
#[test]
fn the_rail_name_says_its_counts() {
    assert_eq!(rail_tip("Tasks", 0, 0), "Tasks");
    assert_eq!(rail_tip("Tasks", 2, 0), "Tasks · 2 working");
    assert_eq!(rail_tip("Tasks", 0, 1), "Tasks · 1 needs you");
    assert_eq!(rail_tip("Tasks", 2, 1), "Tasks · 1 needs you, 2 working");
}
```

- [ ] **Step 2: Run them to see them fail** (`cargo test rail`).
- [ ] **Step 3: Implement** and draw: Tasks gets `tasks_badge(task_activity())` (amber for NeedsYou, accent for Working); Factories gets `need_you` from `factory_entry_summary()` in amber with tip `rail_tip("Factories", 0, need_you)`. The badge's number is part of each button's `aria_label`.
- [ ] **Step 4: Run the tests** (expected PASS).
- [ ] **Step 5: Commit** with a CHANGELOG **Added** line: "Rail icons carry counts: tasks that need you or are working, and factory runs that need you."

---

### Task 5: Tools rail

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/rail.rs` (`render_tool_rail`)
- Modify: `crates/harness-app/src/workspace/ui/tool_panel.rs:40-150` (tab strip → header: tool name, review actions when on Review, maximize, »; "Device" → "Devices")
- Modify: `crates/harness-app/src/workspace/render.rs:120-125` (tools rail at the right edge whenever `!center_covered()`)

**Interfaces:**
- Consumes: `tool_click`, `ToolClick` (Task 1), `rail_button` (Task 2), `set_tool_tab`, `toggle_diff` (state/hosted.rs), `selection_dirty_count()`, `self.review.count(&key)`, `ports_task_count()`.
- Produces: `pub(crate) fn render_tool_rail(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement`.

- [ ] **Step 1: Render the rail** with the five tools (Devices under `cfg(target_os = "macos")`), selected = `prefs.diff_open && prefs.tool_tab == tab`. Badges: Git dirty count (`hx.amber`), Review comment count (`hx.accent`), Ports count (`hx.green`), each only when > 0. Tooltips: "Files", "Git · 15 files changed" ("1 file changed" for one), "Review · 2 comments" ("1 comment"), "Ports · 3 listening", "Devices". On click: `tool_click(prefs.diff_open, prefs.tool_tab, tab)` → `Fold` = `toggle_diff`, `Show(t)` = `set_tool_tab(t)`.
- [ ] **Step 2: Replace the tab strip** with the header: the tool's name, `render_review_bar` when on Review with comments, the existing maximize button, and » (`toggle_diff`).
- [ ] **Step 3: Wire `render.rs`**: the rail is the last child of the row, after the panel; hidden while `center_covered()`.
- [ ] **Step 4: Check** (`cargo test && cargo clippy --tests` in `crates/harness-app`; expected PASS, no new warnings).
- [ ] **Step 5: Visual check:** each tool opens the panel on itself; clicking it again folds it; ⌘⇧B still toggles; maximize still works; the rail hides under a run page.
- [ ] **Step 6: Commit** with a CHANGELOG **Changed** line: "The tools panel's tabs are an icon rail on the right edge, with counts on Git, Review and Ports; click a tool again to fold the panel. The Device tab is called Devices."

---

### Task 6: Top bar: CPU and memory in, toggles out

**Files:**
- Modify: `crates/harness-app/src/workspace/ui/chrome.rs` (remove `sidebar_toggle` and `tools_toggle`; add the chip)
- Modify: `crates/harness-app/src/workspace/ui/sidebar.rs` (`stats_summary` → `pub(crate)` and reused; `render_resource_band` reused in the popover)
- Modify: `crates/harness-app/src/workspace.rs` and `construct.rs` (new field `stats_popover: bool`, false)
- Modify: `crates/harness-app/src/workspace/state/tabs.rs:1020-1040` (the overlay-open check includes `stats_popover`)

**Interfaces:**
- Produces: `fn render_stats_chip(&self, hx, cx) -> AnyElement` in `chrome.rs`; `pub(crate) fn toggle_stats_popover(&mut self, cx)`.

- [ ] **Step 1: Build the chip** at the right end of the top bar (before the Windows caption buttons): "CPU", a 56×12 px `sparkline` of the CPU history in `hx.accent`, the value; then "MEM", its sparkline in `hx.green`, the value; values from what `stats_summary` shows today. It occludes the drag area on Windows (`BAR.drag_area_takes_clicks`) like the old toggles, stops propagation, and toggles `stats_popover`.
- [ ] **Step 2: The popover**: anchored under the chip, `render_resource_band` inside a card (`surface2`, `border2`, `rounded_lg`, `shadow_lg`); a click outside or Escape closes it.
- [ ] **Step 3: Remove** the two toggles; the centre title keeps its place; `app_menu_button()` stays.
- [ ] **Step 4: Check** (`cargo test && cargo clippy --tests`; expected PASS).
- [ ] **Step 5: Visual check** on a run page and a task: the chip is there on both; the popover shows the per-worktree breakdown; dragging the window by the bar still works.
- [ ] **Step 6: Commit** with a CHANGELOG **Changed** line: "CPU and memory moved from the sidebar to the top bar, so they show on every screen; click them for each worktree's share. The top bar's sidebar and tools toggles are gone: the rails do that now."

---

### Task 7: Docs and the whole-branch check

**Files:**
- Modify: `docs/architecture.md` (the Worktree sidebar paragraph: rails, panels, top-bar stats)
- Modify: `README.md` where it names the sidebar's sections (grep "sidebar")

- [ ] **Step 1: Update the docs** to the new layout, in the app's text style.
- [ ] **Step 2: Run everything**

Run: `cd crates/harness-app && cargo test && cargo clippy --tests 2>&1 | grep -cE "^(warning|error)"`
Expected: tests pass; the warning count is no higher than on master.

- [ ] **Step 3: Full visual pass** in the scratch app against boards A and B: rail order, badges, both panels folding, Factories Runs/Workflows, Archived dialogs, light theme.
- [ ] **Step 4: Commit** `docs: describe the rail layout`.
