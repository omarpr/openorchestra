//! The left icon rail's sections and the click rules for both rails.

use crate::workspace::ToolTab;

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
    // Task 2 (the rail view) uses the title.
    #[allow(dead_code)]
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
// Task 2 (the rail view) calls this.
#[allow(dead_code)]
pub(crate) fn rail_click(current: RailSection, open: bool, clicked: RailSection) -> (RailSection, bool) {
    if open && current == clicked {
        (current, false)
    } else {
        (clicked, true)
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
}
