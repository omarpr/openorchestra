//! The left icon rail: its sections, its view and the click rules for both
//! rails.

use super::super::*;
use crate::workspace::ToolTab;
use gpui::{Div, SharedString, Stateful};

/// The left rail's width. Anything that works out the main area's width
/// from the window's takes this off too: the rail is always there.
pub(crate) const LEFT_RAIL_W: f32 = 56.0;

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

/// A rail button's size: the left rail's sections, or the tools rail's
/// tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RailButtonSize {
    /// 40 px with a 20 px icon.
    Section,
    /// 36 px with an 18 px icon.
    // Task 5 (the tools rail) uses it.
    #[allow(dead_code)]
    Tool,
}

/// One rail icon: `label` is its tooltip and accessible name. Selected, it
/// takes the selected row's wash and an accent icon. `badge` is a count in
/// its colour on the icon's top right corner. The caller adds the click.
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
    /// The left rail, always drawn: Tasks and Factories on top, Projects and
    /// Archived at the foot. An icon is selected while the list panel shows
    /// its section.
    pub(crate) fn render_left_rail(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let button = |section: RailSection| {
            let selected = self.prefs.sidebar_open && self.prefs.rail_section == section;
            rail_button(
                hx,
                section.rail_id(),
                section.icon(),
                section.title().into(),
                selected,
                None,
                RailButtonSize::Section,
            )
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
// Task 5 (the tools rail) calls this.
#[allow(dead_code)]
pub(crate) fn tool_click(open: bool, current: ToolTab, clicked: ToolTab) -> ToolClick {
    if open && current == clicked {
        ToolClick::Fold
    } else {
        ToolClick::Show(clicked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn only_opening_the_panel_onto_factories_opens_the_factory_page() {
        // Folding the panel on Factories never opens a page.
        assert!(!opens_factory_page(RailSection::Factories, false, false));
        assert!(opens_factory_page(RailSection::Factories, true, false));
        assert!(!opens_factory_page(RailSection::Factories, true, true));
        assert!(!opens_factory_page(RailSection::Tasks, true, false));
    }
}
