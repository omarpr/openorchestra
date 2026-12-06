//! The two icon rails: the left rail's sections and the tools rail at the
//! window's right edge, their views and their click rules.

use super::super::*;
use crate::workspace::ToolTab;
use gpui::{Div, SharedString, Stateful};

/// The left rail's width. Anything that works out the main area's width
/// from the window's takes this off too: the rail is always there.
pub(crate) const LEFT_RAIL_W: f32 = 56.0;

/// The tools rail's width. It is there whenever the tools area is (no page
/// covers the center), so the tools panel's and the diff dock's widths take
/// it off too.
pub(crate) const TOOL_RAIL_W: f32 = 48.0;

/// Which list the left rail's panel shows. Persisted as `rail_section` in
/// `prefs.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RailSection {
    #[default]
    Tasks,
    Factories,
    Projects,
    Archived,
}

impl RailSection {
    pub(crate) fn title(self) -> &'static str {
        match self {
            RailSection::Tasks => "Tasks",
            RailSection::Factories => "Factories",
            RailSection::Projects => "Projects",
            RailSection::Archived => "Archived",
        }
    }

    /// Reads `prefs.json`'s value leniently: a section this build doesn't
    /// know (a newer build's) is Tasks, rather than failing the whole prefs
    /// file.
    pub(crate) fn deserialize_lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::Deserialize as _;
        Ok(serde_json::Value::deserialize(d)
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default())
    }
}

/// What a click on a rail icon does: the same section while its panel is open
/// folds the panel; anything else shows the clicked section with the panel
/// open. Returns the new section and whether the panel is open.
pub(crate) fn rail_click(current: RailSection, open: bool, clicked: RailSection) -> (RailSection, bool) {
    if open && current == clicked {
        (current, false)
    } else {
        (clicked, true)
    }
}

/// The section that owns the center pages (the Factory view and the
/// Workflows page): opening either moves the rail to it.
pub(crate) const CENTER_PAGE_SECTION: RailSection = RailSection::Factories;

/// Whether the list panel shows the Factory view's and the Workflows page's
/// own lists, so the pages leave theirs out: while it is open on Factories.
pub(crate) fn factory_list_in_panel(sidebar_open: bool, section: RailSection) -> bool {
    sidebar_open && section == RailSection::Factories
}

/// Whether going from section `from` to `to` closes the center page: leaving
/// Factories for another section does.
pub(crate) fn leaves_center_page(from: RailSection, to: RailSection) -> bool {
    from == RailSection::Factories && to != RailSection::Factories
}

/// Whether a rail click opens the Factory view: it leaves the panel open on
/// Factories (`section_after`, `open_after`) and no center page is open
/// (`page_open`). Folding the panel never opens a page.
pub(crate) fn opens_factory_page(section_after: RailSection, open_after: bool, page_open: bool) -> bool {
    open_after && section_after == RailSection::Factories && !page_open
}

/// Where the rail goes once a center page has closed by any way but a rail
/// click (selecting a task, ⌘W, a tab shortcut, a run bar's **Open in
/// Factory**): Factories with no page would show an empty panel, so it
/// becomes Tasks; any other section stays. Also applied at launch, when no
/// page is open. A rail click sets its own section before closing the page,
/// so this never overrides it.
pub(crate) fn section_after_page_close(section: RailSection) -> RailSection {
    if section == RailSection::Factories {
        RailSection::Tasks
    } else {
        section
    }
}

/// What a rail badge's colour says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BadgeTone {
    NeedsYou,
    Working,
}

/// The Tasks badge: tasks needing you outrank tasks working; none when both
/// are zero.
pub(crate) fn tasks_badge(working: usize, needs_you: usize) -> Option<(usize, BadgeTone)> {
    if needs_you > 0 {
        Some((needs_you, BadgeTone::NeedsYou))
    } else if working > 0 {
        Some((working, BadgeTone::Working))
    } else {
        None
    }
}

/// `(working, needs_you)` from each task's [`BadgeTone`].
pub(crate) fn activity_counts(tones: impl IntoIterator<Item = Option<BadgeTone>>) -> (usize, usize) {
    tones.into_iter().fold((0, 0), |(working, needs_you), tone| match tone {
        Some(BadgeTone::NeedsYou) => (working, needs_you + 1),
        Some(BadgeTone::Working) => (working + 1, needs_you),
        None => (working, needs_you),
    })
}

/// A folded project card's badge text, in the rail tooltip's words: needs
/// you wins, so only one phrase shows; `None` when all its tasks are idle.
pub(crate) fn fold_badge_text(working: usize, needs_you: usize) -> Option<String> {
    match tasks_badge(working, needs_you)? {
        (1, BadgeTone::NeedsYou) => Some("1 needs you".to_string()),
        (n, BadgeTone::NeedsYou) => Some(format!("{n} need you")),
        (n, BadgeTone::Working) => Some(format!("{n} working")),
    }
}

/// A folded card's or collapsed project's badge: [`fold_badge_text`] in a
/// small outline chip, amber when something needs you, else accent. `None`
/// when all is idle.
pub(crate) fn fold_badge_chip(hx: &HarnessTheme, working: usize, needs_you: usize) -> Option<Div> {
    let tone = tasks_badge(working, needs_you)?.1;
    let text = fold_badge_text(working, needs_you)?;
    let color = if tone == BadgeTone::NeedsYou { hx.amber } else { hx.accent };
    Some(
        div()
            .flex_none()
            .px_1()
            .rounded_sm()
            .border_1()
            .border_color(color)
            .text_size(px(10.0))
            .text_color(color)
            .whitespace_nowrap()
            .child(text),
    )
}

/// One agent's part in a badge: needs you, working, or nothing.
pub(crate) fn look_tone(look: crate::conductor::Look) -> Option<BadgeTone> {
    if look.needs_you() {
        Some(BadgeTone::NeedsYou)
    } else if matches!(look, crate::conductor::Look::Working(_)) {
        Some(BadgeTone::Working)
    } else {
        None
    }
}

/// The folders whose agents a project's Projects badge counts: its main
/// checkout and its plain worktrees, the rows the Projects list shows. A
/// task's worktree is listed and counted under Tasks, so it is left out.
pub(crate) fn project_checkouts(repo: &crate::data::RepoView) -> Vec<&std::path::Path> {
    std::iter::once(repo.repo_root.as_path())
        .chain(repo.worktrees.iter().filter(|w| w.task_id.is_none()).map(|w| w.path.as_path()))
        .collect()
}

/// A rail icon's tooltip and accessible name: its title with its counts.
pub(crate) fn rail_tip(title: &str, working: usize, needs_you: usize) -> String {
    let mut parts = Vec::new();
    if needs_you > 0 {
        parts.push(if needs_you == 1 {
            "1 needs you".to_string()
        } else {
            format!("{needs_you} need you")
        });
    }
    if working > 0 {
        parts.push(format!("{working} working"));
    }
    if parts.is_empty() {
        title.to_string()
    } else {
        format!("{title} \u{b7} {}", parts.join(", "))
    }
}

/// A rail button's size: the left rail's sections, or the tools rail's
/// tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RailButtonSize {
    /// 40 px with a 20 px icon.
    Section,
    /// 36 px with an 18 px icon.
    Tool,
}

/// One rail icon: `label` is its tooltip and accessible name. Selected, it
/// takes the selected row's wash and an accent icon. `badge` is a count in
/// its colour on the icon's top right corner. The caller adds the click.
/// Whether `section`'s rail icon carries the "on screen" marker: it holds
/// what the center shows (`showing`) and its list isn't the one in the panel
/// now. Picking a section only changes the list, so without this nothing
/// would say where the open task or checkout lives.
pub(crate) fn marks_showing(
    section: RailSection,
    showing: RailSection,
    sidebar_open: bool,
    rail_section: RailSection,
) -> bool {
    section == showing && !(sidebar_open && rail_section == showing)
}

/// A marked icon's name: its usual one (`tip`, counts included) and what it
/// holds that is on screen.
pub(crate) fn showing_tip(tip: &str, name: &str) -> String {
    format!("{tip} \u{b7} showing {name}")
}

pub(crate) fn rail_button(
    hx: &HarnessTheme,
    id: &'static str,
    icon: &'static str,
    label: SharedString,
    selected: bool,
    badge: Option<(usize, Rgba)>,
    size: RailButtonSize,
) -> Stateful<Div> {
    let (button, glyph) = match size {
        RailButtonSize::Section => (40.0, 20.0),
        RailButtonSize::Tool => (36.0, 18.0),
    };
    let hover_bg = row_hover_bg(hx, selected);
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .aria_selected(selected)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(button))
        .rounded_md()
        .when(selected, |d| d.bg(selected_row_bg(hx)))
        .cursor_pointer()
        .hover(move |d| d.bg(hover_bg))
        .tooltip(tip(label))
        .child(
            svg()
                .path(icon)
                .size(px(glyph))
                .flex_none()
                .text_color(if selected { hx.accent } else { hx.tx1 }),
        )
        .children(badge.map(|(count, color)| {
            div()
                .absolute()
                .top(px(2.0))
                .right(px(2.0))
                .min_w(px(16.0))
                .h(px(16.0))
                .px_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(color)
                .text_size(px(10.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.bg0)
                .child(if count > 99 { "99+".to_string() } else { count.to_string() })
        }))
}

impl RailSection {
    fn icon(self) -> &'static str {
        match self {
            RailSection::Tasks => "icons/list_todo.svg",
            RailSection::Factories => "icons/oo/factory.svg",
            RailSection::Projects => "icons/folder.svg",
            RailSection::Archived => "icons/archive.svg",
        }
    }

    fn rail_id(self) -> &'static str {
        match self {
            RailSection::Tasks => "rail-tasks",
            RailSection::Factories => "rail-factories",
            RailSection::Projects => "rail-projects",
            RailSection::Archived => "rail-archived",
        }
    }
}

impl HarnessWorkspace {
    /// `(working, needs_you)` over the live tasks: each task counts once,
    /// as needs-you if any of its members' or its coordinator's agents needs
    /// you, else working if any is working.
    fn task_activity(&self) -> (usize, usize) {
        activity_counts(self.data.tasks.iter().map(|t| self.task_activity_of(t)))
    }

    /// One task's part in the Tasks badge: needs you if any of its members'
    /// or (multi-project) its coordinator's agents needs you, else working
    /// if any is working, else `None`.
    pub(crate) fn task_activity_of(&self, task: &crate::data::TaskView) -> Option<BadgeTone> {
        let mut tones: Vec<Option<BadgeTone>> =
            task.members.iter().map(|m| look_tone(self.agent_look(&m.path))).collect();
        if task.members.len() >= 2
            && let Some(t) = self.task_store.get(&task.id)
        {
            let dir = worktrees::task_coordinator_dir(&self.data_dir.join("tasks"), &t.slug);
            tones.push(look_tone(self.agent_look(&dir)));
        }
        if tones.contains(&Some(BadgeTone::NeedsYou)) {
            Some(BadgeTone::NeedsYou)
        } else if tones.contains(&Some(BadgeTone::Working)) {
            Some(BadgeTone::Working)
        } else {
            None
        }
    }

    /// `(working, needs_you)` over every project's main checkout and plain
    /// worktrees ([`project_checkouts`]), each counted once by its agent.
    /// Archived projects are not in `data.repos`, so they never count.
    fn project_activity(&self) -> (usize, usize) {
        self.data.repos.iter().fold((0, 0), |(w, n), repo| {
            let (working, needs_you) = self.project_activity_of(repo);
            (w + working, n + needs_you)
        })
    }

    /// One project's `(working, needs_you)`: its main checkout and plain
    /// worktrees, each counted once by its agent's look.
    pub(crate) fn project_activity_of(&self, repo: &crate::data::RepoView) -> (usize, usize) {
        activity_counts(project_checkouts(repo).into_iter().map(|p| look_tone(self.agent_look(p))))
    }

    /// The left rail, always drawn: Tasks and Factories on top, Projects and
    /// Archived at the foot. An icon is selected while the list panel shows
    /// its section.
    /// The rail section holding what the center shows, and its name there:
    /// a run or workflow page belongs to Factories, a task to Tasks, a
    /// project's checkout or plain worktree to Projects. `None` with nothing
    /// open.
    pub(crate) fn rail_showing(&self) -> Option<(RailSection, String)> {
        if self.factory_view.is_some() {
            return Some((RailSection::Factories, "a factory run".into()));
        }
        if self.workflows_view.is_some() {
            return Some((RailSection::Factories, "the workflows".into()));
        }
        match &self.selection {
            Selection::Task { task_id, .. } => {
                self.task_store.get(task_id).map(|t| (RailSection::Tasks, t.name.clone()))
            }
            Selection::Main(repo) if !repo.is_empty() => Some((RailSection::Projects, repo.clone())),
            Selection::Main(_) => None,
            Selection::Worktree(id) => {
                self.manager.registry.get(id).map(|e| (RailSection::Projects, e.name.clone()))
            }
        }
    }

    pub(crate) fn render_left_rail(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let (working, task_need_you) = self.task_activity();
        let (project_working, project_need_you) = self.project_activity();
        let factories = self.factory_entry_summary();
        let tone_color = |tone: BadgeTone| if tone == BadgeTone::NeedsYou { hx.amber } else { hx.accent };
        let showing = self.rail_showing();
        let button = |section: RailSection| {
            let selected = self.prefs.sidebar_open && self.prefs.rail_section == section;
            let (tip, badge) = match section {
                RailSection::Tasks => (
                    rail_tip(section.title(), working, task_need_you),
                    tasks_badge(working, task_need_you).map(|(n, tone)| (n, tone_color(tone))),
                ),
                RailSection::Projects => (
                    rail_tip(section.title(), project_working, project_need_you),
                    tasks_badge(project_working, project_need_you).map(|(n, tone)| (n, tone_color(tone))),
                ),
                RailSection::Factories => (
                    rail_tip(section.title(), factories.running, factories.needs_you),
                    tasks_badge(factories.running, factories.needs_you).map(|(n, tone)| (n, tone_color(tone))),
                ),
                _ => (section.title().to_string(), None),
            };
            let marked = showing.as_ref().filter(|(owner, _)| {
                marks_showing(section, *owner, self.prefs.sidebar_open, self.prefs.rail_section)
            });
            let tip = match marked {
                Some((_, name)) => showing_tip(&tip, name),
                None => tip,
            };
            rail_button(
                hx,
                section.rail_id(),
                section.icon(),
                tip.into(),
                selected,
                badge,
                RailButtonSize::Section,
            )
            // A small accent dot at the icon's foot: what's on screen lives here.
            .when(marked.is_some(), |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(4.0))
                        .left(px(17.0))
                        .size(px(6.0))
                        .rounded_full()
                        .bg(hx.accent),
                )
            })
            .on_click(cx.listener(move |ws, _, window, cx| ws.pick_rail_section(section, window, cx)))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_1()
            .w(px(LEFT_RAIL_W))
            .h_full()
            .py_2()
            .bg(hx.bg1)
            .border_r_1()
            .border_color(hx.border)
            .child(button(RailSection::Tasks))
            .child(button(RailSection::Factories))
            .child(div().flex_1())
            .child(button(RailSection::Projects))
            .child(button(RailSection::Archived))
            .into_any_element()
    }
}

/// What a click on a tools rail icon does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolClick {
    Fold,
    Show(ToolTab),
}

/// The shown tool's icon folds the tools panel; any other icon shows its tool.
pub(crate) fn tool_click(open: bool, current: ToolTab, clicked: ToolTab) -> ToolClick {
    if open && current == clicked {
        ToolClick::Fold
    } else {
        ToolClick::Show(clicked)
    }
}

/// The tools on the rail, top to bottom.
const TOOLS: &[ToolTab] = &[
    ToolTab::Files,
    ToolTab::Git,
    ToolTab::Review,
    ToolTab::Ports,
    ToolTab::Environment,
    // iOS simulators exist only on macOS.
    #[cfg(target_os = "macos")]
    ToolTab::Device,
];

impl ToolTab {
    /// The tool's name, on its rail icon and in the tools panel's header.
    pub(crate) fn title(self) -> &'static str {
        match self {
            ToolTab::Files => "Files",
            ToolTab::Git => "Git",
            ToolTab::Review => "Review",
            ToolTab::Ports => "Ports",
            ToolTab::Device => "Devices",
            ToolTab::Environment => "Environment",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            ToolTab::Files => "icons/file_tree.svg",
            ToolTab::Git => "icons/git_branch.svg",
            ToolTab::Review => "icons/chat.svg",
            ToolTab::Ports => "icons/server.svg",
            ToolTab::Device => "icons/oo/devices.svg",
            ToolTab::Environment => "icons/oo/environment.svg",
        }
    }

    fn rail_id(self) -> &'static str {
        match self {
            ToolTab::Files => "tool-rail-files",
            ToolTab::Git => "tool-rail-git",
            ToolTab::Review => "tool-rail-review",
            ToolTab::Ports => "tool-rail-ports",
            ToolTab::Device => "tool-rail-devices",
            ToolTab::Environment => "tool-rail-environment",
        }
    }
}

/// The color of an environment mark (sidebar dot, rail badge).
pub(crate) fn mark_color(hx: &HarnessTheme, mark: Option<task_env::Mark>) -> gpui::Rgba {
    match mark {
        Some(task_env::Mark::Red) => hx.red,
        Some(task_env::Mark::Amber) => hx.amber,
        Some(task_env::Mark::Green) => hx.green,
        None => hx.tx2,
    }
}

/// A tools rail icon's tooltip and accessible name: the tool's name with its
/// count (changed files, review comments or listening ports), if any.
pub(crate) fn tool_tip(tab: ToolTab, count: usize) -> String {
    let title = tab.title();
    let detail = match tab {
        ToolTab::Git if count == 1 => "1 file changed".to_string(),
        ToolTab::Git if count > 1 => format!("{count} files changed"),
        ToolTab::Review if count == 1 => "1 comment".to_string(),
        ToolTab::Review if count > 1 => format!("{count} comments"),
        ToolTab::Ports if count > 0 => format!("{count} listening"),
        _ => return title.to_string(),
    };
    format!("{title} \u{b7} {detail}")
}

impl HarnessWorkspace {
    /// The tools rail at the window's right edge, drawn whenever no page
    /// covers the center. A tool's icon is selected while the tools panel
    /// is open on it; clicking it then folds the panel. Git, Review and
    /// Ports carry the selection's counts and Environment its environments,
    /// whichever tool is open.
    pub(crate) fn render_tool_rail(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let dirty = self.selection_dirty_count();
        let comments = self.resolve().map(|r| self.review.count(&r.key)).unwrap_or(0);
        // Sampled whenever this rail is drawn (`ports_needed`); none while
        // the sample is stale or nothing is selected.
        let ports = self.ports_task_count();
        // The selected task's open environments, plus any left running from
        // removed tasks, so that list is findable from any selection.
        let (envs, env_mark, env_tip) = self.env_badge();
        let mut rail = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_1()
            .w(px(TOOL_RAIL_W))
            .h_full()
            .py_2()
            .bg(hx.bg1)
            .border_l_1()
            .border_color(hx.border);
        for &tab in TOOLS {
            let (count, color) = match tab {
                ToolTab::Git => (dirty, hx.amber),
                ToolTab::Review => (comments, hx.accent),
                ToolTab::Ports => (ports, hx.green),
                ToolTab::Environment => (envs, mark_color(hx, env_mark)),
                ToolTab::Files | ToolTab::Device => (0, hx.accent),
            };
            let tip = if tab == ToolTab::Environment { env_tip.clone() } else { tool_tip(tab, count) };
            let selected = self.prefs.diff_open && self.prefs.tool_tab == tab;
            rail = rail.child(
                rail_button(
                    hx,
                    tab.rail_id(),
                    tab.icon(),
                    tip.into(),
                    selected,
                    (count > 0).then_some((count, color)),
                    RailButtonSize::Tool,
                )
                .on_click(cx.listener(move |ws, _, window, cx| {
                    match tool_click(ws.prefs.diff_open, ws.prefs.tool_tab, tab) {
                        ToolClick::Fold => ws.toggle_diff(window, cx),
                        ToolClick::Show(t) => ws.set_tool_tab(t, window, cx),
                    }
                })),
            );
        }
        rail.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_holding_what_is_on_screen_is_marked_unless_its_list_shows() {
        // A project's checkout on screen while the panel lists Tasks: Projects is marked.
        assert!(marks_showing(RailSection::Projects, RailSection::Projects, true, RailSection::Tasks));
        // Its own list showing: no marker, the selected icon already says it.
        assert!(!marks_showing(RailSection::Projects, RailSection::Projects, true, RailSection::Projects));
        // Panel folded: the marker shows where it lives.
        assert!(marks_showing(RailSection::Tasks, RailSection::Tasks, false, RailSection::Tasks));
        // Only the section that holds it.
        assert!(!marks_showing(RailSection::Tasks, RailSection::Projects, true, RailSection::Archived));
    }

    #[test]
    fn a_marked_icon_names_what_it_shows() {
        assert_eq!(showing_tip("Projects", "pretzelito-pr"), "Projects · showing pretzelito-pr");
        assert_eq!(showing_tip("Tasks · 2 working", "trail-difficulty"), "Tasks · 2 working · showing trail-difficulty");
    }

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
    fn needs_you_outranks_working_on_the_tasks_badge() {
        assert_eq!(tasks_badge(2, 1), Some((1, BadgeTone::NeedsYou)));
        assert_eq!(tasks_badge(2, 0), Some((2, BadgeTone::Working)));
        assert_eq!(tasks_badge(0, 0), None);
    }
    #[test]
    fn a_folded_card_says_who_needs_you_before_who_is_working() {
        assert_eq!(fold_badge_text(0, 0), None);
        assert_eq!(fold_badge_text(3, 0).as_deref(), Some("3 working"));
        assert_eq!(fold_badge_text(1, 0).as_deref(), Some("1 working"));
        assert_eq!(fold_badge_text(2, 1).as_deref(), Some("1 needs you"));
        assert_eq!(fold_badge_text(0, 2).as_deref(), Some("2 need you"));
    }
    #[test]
    fn activity_counts_count_each_task_once_by_its_tone() {
        let tones = [
            Some(BadgeTone::NeedsYou),
            None,
            Some(BadgeTone::Working),
            Some(BadgeTone::Working),
        ];
        assert_eq!(activity_counts(tones), (2, 1));
        assert_eq!(activity_counts([]), (0, 0));
    }
    #[test]
    fn the_rail_name_says_its_counts() {
        assert_eq!(rail_tip("Tasks", 0, 0), "Tasks");
        assert_eq!(rail_tip("Tasks", 2, 0), "Tasks \u{b7} 2 working");
        assert_eq!(rail_tip("Tasks", 0, 1), "Tasks \u{b7} 1 needs you");
        assert_eq!(rail_tip("Tasks", 2, 1), "Tasks \u{b7} 1 needs you, 2 working");
        assert_eq!(rail_tip("Tasks", 0, 3), "Tasks \u{b7} 3 need you");
        assert_eq!(rail_tip("Tasks", 1, 2), "Tasks \u{b7} 2 need you, 1 working");
        assert_eq!(rail_tip("Factories", 0, 1), "Factories \u{b7} 1 needs you");
        assert_eq!(rail_tip("Factories", 2, 0), "Factories \u{b7} 2 working");
        assert_eq!(rail_tip("Factories", 2, 1), "Factories \u{b7} 1 needs you, 2 working");
        assert_eq!(rail_tip("Projects", 0, 0), "Projects");
        assert_eq!(rail_tip("Projects", 1, 0), "Projects \u{b7} 1 working");
        assert_eq!(rail_tip("Projects", 2, 1), "Projects \u{b7} 1 needs you, 2 working");
    }
    #[test]
    fn an_agent_look_gives_its_badge_tone() {
        use crate::conductor::Look;
        assert_eq!(look_tone(Look::Rest), None);
        assert_eq!(look_tone(Look::Working(None)), Some(BadgeTone::Working));
        assert_eq!(look_tone(Look::Asking), Some(BadgeTone::NeedsYou));
    }
    #[test]
    fn a_project_counts_its_main_checkout_and_plain_worktrees_not_task_worktrees() {
        use crate::data::{RepoView, WorktreeView};
        use std::path::{Path, PathBuf};
        let wt = |id: &str, task_id: Option<&str>| WorktreeView {
            id: id.into(),
            name: id.into(),
            branch: id.into(),
            path: PathBuf::from(format!("/wt/{id}")),
            task_id: task_id.map(str::to_string),
            ahead: 0,
            behind: 0,
            dirty: 0,
        };
        let repo = RepoView {
            name: "app".into(),
            repo_root: PathBuf::from("/repo/app"),
            head_branch: "main".into(),
            compare_ref: "origin/main".into(),
            ahead: 0,
            behind: 0,
            dirty: 0,
            worktrees: vec![wt("plain", None), wt("member", Some("t1")), wt("spike", None)],
        };
        assert_eq!(
            project_checkouts(&repo),
            vec![Path::new("/repo/app"), Path::new("/wt/plain"), Path::new("/wt/spike")]
        );
    }
    #[test]
    fn clicking_the_shown_tool_folds_the_tools_panel() {
        assert_eq!(tool_click(true, ToolTab::Git, ToolTab::Git), ToolClick::Fold);
        assert_eq!(tool_click(false, ToolTab::Git, ToolTab::Git), ToolClick::Show(ToolTab::Git));
        assert_eq!(tool_click(true, ToolTab::Git, ToolTab::Ports), ToolClick::Show(ToolTab::Ports));
    }
    #[test]
    fn a_tool_name_says_its_count() {
        assert_eq!(tool_tip(ToolTab::Files, 0), "Files");
        assert_eq!(tool_tip(ToolTab::Git, 0), "Git");
        assert_eq!(tool_tip(ToolTab::Git, 1), "Git \u{b7} 1 file changed");
        assert_eq!(tool_tip(ToolTab::Git, 15), "Git \u{b7} 15 files changed");
        assert_eq!(tool_tip(ToolTab::Review, 0), "Review");
        assert_eq!(tool_tip(ToolTab::Review, 1), "Review \u{b7} 1 comment");
        assert_eq!(tool_tip(ToolTab::Review, 2), "Review \u{b7} 2 comments");
        assert_eq!(tool_tip(ToolTab::Ports, 0), "Ports");
        assert_eq!(tool_tip(ToolTab::Ports, 3), "Ports \u{b7} 3 listening");
        assert_eq!(tool_tip(ToolTab::Device, 0), "Devices");
        assert_eq!(tool_tip(ToolTab::Environment, 0), "Environment");
    }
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
    fn a_closed_page_leaves_factories_for_tasks() {
        assert_eq!(section_after_page_close(RailSection::Factories), RailSection::Tasks);
        // Any other section (a rail click already moved there) stays.
        assert_eq!(section_after_page_close(RailSection::Tasks), RailSection::Tasks);
        assert_eq!(section_after_page_close(RailSection::Projects), RailSection::Projects);
        assert_eq!(section_after_page_close(RailSection::Archived), RailSection::Archived);
    }
    #[test]
    fn only_opening_the_panel_onto_factories_opens_the_factory_page() {
        // Folding the panel on Factories never opens a page.
        assert!(!opens_factory_page(RailSection::Factories, false, false));
        assert!(opens_factory_page(RailSection::Factories, true, false));
        assert!(!opens_factory_page(RailSection::Factories, true, true));
        assert!(!opens_factory_page(RailSection::Tasks, true, false));
    }
}
