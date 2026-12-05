//! How a tab looks: one icon and colour per kind, and the title-case name
//! tabs and the phone UI call each kind. Colours are fixed brand-style
//! values, the same in light and dark themes, so a tab is recognisable by
//! colour alone.

use super::*;

/// The tab kinds that have a look of their own. Agent tabs wear their own
/// brand mark (`agent_icon`); Review Overview keeps its list icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookKind {
    Shell,
    Editor,
    Diff,
    Browser,
}

/// What a kind draws: a text glyph or a bundled svg icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindMark {
    Glyph(&'static str),
    Icon(::ui::IconName),
}

pub(crate) struct KindLook {
    pub(crate) mark: KindMark,
    pub(crate) color: Rgba,
}

/// The icon and colour of each kind. Shell's `❯_` is cyan, clear of Codex
/// and OpenCode's greens and the diff's added-line green. The Editor (and
/// the file tabs it hosts) wear Zed's own mark in Zed blue. Diff's `⑂` is
/// pink. Browser is a globe; zed has no `Globe` icon at this rev, so
/// `ToolWeb` (a globe outline) stands in.
pub(crate) fn kind_look(kind: LookKind) -> KindLook {
    match kind {
        LookKind::Shell => KindLook {
            mark: KindMark::Glyph("❯_"),
            color: rgb(0x3ec7d6),
        },
        LookKind::Editor => KindLook {
            mark: KindMark::Icon(::ui::IconName::AiZed),
            color: rgb(0x3d8bfd),
        },
        LookKind::Diff => KindLook {
            mark: KindMark::Glyph("⑂"),
            color: rgb(0xe06c9f),
        },
        LookKind::Browser => KindLook {
            mark: KindMark::Icon(::ui::IconName::ToolWeb),
            color: rgb(0x61afef),
        },
    }
}

/// A kind's coloured mark, for a tab or a menu row. `size` is the svg's
/// edge; glyphs take their size from the text style.
pub(crate) fn kind_icon(hx: &HarnessTheme, kind: LookKind, size: f32) -> AnyElement {
    let look = kind_look(kind);
    match look.mark {
        KindMark::Icon(icon) => svg()
            .path(icon.path())
            .size(px(size))
            .text_color(look.color)
            .into_any_element(),
        KindMark::Glyph(glyph) => div()
            .text_xs()
            .not_italic()
            .font_family(hx.font_mono)
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(look.color)
            .child(glyph)
            .into_any_element(),
    }
}

/// An agent's short tab name: "Claude", not "Claude Code". Custom agents go
/// by their slug.
pub(crate) fn agent_short_name(kind: &AgentKind) -> String {
    match kind {
        AgentKind::Pi => "Pi".to_string(),
        AgentKind::ClaudeCode => "Claude".to_string(),
        AgentKind::Codex => "Codex".to_string(),
        AgentKind::Kimi => "Kimi".to_string(),
        AgentKind::OpenCode => "OpenCode".to_string(),
        AgentKind::Grok => "Grok".to_string(),
        AgentKind::Muse => "Muse".to_string(),
        AgentKind::Antigravity => "Antigravity".to_string(),
        AgentKind::Other(s) => s.clone(),
    }
}

/// The name of a terminal tab: its agent's short name, or "Shell" for a
/// plain shell (including an agent tab restored after its session died).
pub(crate) fn terminal_label(agent: Option<&AgentKind>) -> String {
    match agent {
        Some(kind) => agent_short_name(kind),
        None => "Shell".to_string(),
    }
}

/// The name a terminal tab shows: [`terminal_label`], or for a factory
/// stage's agent tab its stored stage title (`Claude · triage`), which the
/// factory keeps up to date. Any other stored title is the command the tab
/// started with and is not shown.
pub(crate) fn terminal_tab_label(agent: Option<&AgentKind>, title: &str) -> String {
    let label = terminal_label(agent);
    if agent.is_some() && super::factory_board::is_stage_tab_title(title, &label) {
        title.to_string()
    } else {
        label
    }
}

/// A browser tab's name: "Browser · <page title>", else the host, else
/// plain "Browser".
pub(crate) fn browser_label(page_title: Option<&str>, host: Option<&str>) -> String {
    fn nonempty(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    match nonempty(page_title).or_else(|| nonempty(host)) {
        Some(detail) => format!("Browser · {detail}"),
        None => "Browser".to_string(),
    }
}

/// The name a tab shows. Stored titles ("claude", "❯_ shell") are kept as
/// is in saved panes, but never shown for kinds that have a name of their
/// own (paired phones get these names too, `remote.rs`); File and Review Overview show their stored
/// title (the file's name, the review's heading). A Browser tab's title is
/// kept equal to its page's label (`BrowserPane::label`) by the workspace.
pub(crate) fn tab_label(tab: &Tab) -> String {
    match (&tab.content, &tab.agent) {
        (TabContent::Terminal(_), agent) => terminal_tab_label(agent.as_ref(), &tab.title),
        (TabContent::Editor(_), _) => "Editor".to_string(),
        (TabContent::Diff, _) => "Diff".to_string(),
        (TabContent::Chat(_), _) => "pi chat".to_string(),
        (TabContent::Factory, _) => "Factory".to_string(),
        (TabContent::File { .. }, _)
        | (TabContent::ReviewOverview(_), _)
        | (TabContent::Browser(_), _) => tab.title.clone(),
    }
}

/// Whether a tab wears the running spinner: its agent is working, or it is a
/// Review Overview whose review is generating.
pub(crate) fn tab_running(agent_running: bool, overview_running: bool) -> bool {
    agent_running || overview_running
}

/// A Review Overview tab whose review is generating.
pub(crate) fn overview_running(tab: &Tab) -> bool {
    matches!(&tab.content, TabContent::ReviewOverview(o) if matches!(o.status, OverviewStatus::Running(_)))
}

/// The running spinner a tab shows after its icon, shared by agent tabs and
/// the Review Overview so the two cannot drift: the glyph of what its agent is
/// doing, named in the tooltip ("Editing main.rs"), or the plain arc.
pub(crate) fn tab_running_spinner(
    hx: &HarnessTheme,
    tab_id: u64,
    look: crate::conductor::Look,
    caption: Option<String>,
    t: f32,
) -> impl IntoElement {
    div()
        .id(("tab-running", tab_id as usize))
        .flex_none()
        .tooltip(tip(caption.unwrap_or_else(|| "Running".to_string())))
        .children(super::glyphs::activity_spinner(hx, look, 10.0, t))
}

/// One row (or heading) of the ＋ menu, in display order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuEntry {
    Kind(TabKind),
    /// A non-clickable section heading.
    Separator(&'static str),
    Agent(AgentKind),
    PiChat,
}

/// What the ＋ menu lists: Shell and Editor, then Diff (tab mode only) and
/// Browser, then the enabled agents in Settings order under their heading,
/// then pi chat. `pi_chat` is the caller's gate: a worktree is selected and
/// pi is enabled.
pub(crate) fn tab_menu_entries(prefs: &Prefs, diff_in_tab: bool, pi_chat: bool) -> Vec<MenuEntry> {
    let mut out = vec![MenuEntry::Kind(TabKind::Shell), MenuEntry::Kind(TabKind::Editor)];
    if diff_in_tab {
        out.push(MenuEntry::Kind(TabKind::Diff));
    }
    out.push(MenuEntry::Kind(TabKind::Browser));
    let agents = enabled_agents(prefs);
    if !agents.is_empty() {
        out.push(MenuEntry::Separator("Agents"));
        out.extend(agents.into_iter().map(MenuEntry::Agent));
    }
    if pi_chat {
        out.push(MenuEntry::PiChat);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_spinner_shows_for_agent_or_overview() {
        assert!(!tab_running(false, false));
        assert!(tab_running(true, false));
        assert!(tab_running(false, true));
        assert!(tab_running(true, true));
    }

    #[test]
    fn agent_tabs_use_short_title_case_names() {
        assert_eq!(agent_short_name(&AgentKind::ClaudeCode), "Claude");
        assert_eq!(agent_short_name(&AgentKind::Pi), "Pi");
        assert_eq!(agent_short_name(&AgentKind::OpenCode), "OpenCode");
        assert_eq!(
            agent_short_name(&AgentKind::Other("cursor-agent".into())),
            "cursor-agent"
        );
    }

    #[test]
    fn a_factory_stage_tab_shows_its_stage_title() {
        let claude = AgentKind::ClaudeCode;
        assert_eq!(terminal_tab_label(Some(&claude), "Claude · triage"), "Claude · triage");
        assert_eq!(terminal_tab_label(Some(&claude), "✓ Claude · spec"), "✓ Claude · spec");
        // An ordinary agent tab's stored title is its command: not shown.
        assert_eq!(terminal_tab_label(Some(&claude), "claude"), "Claude");
        // A stage tab whose agent died is a shell now.
        assert_eq!(terminal_tab_label(None, "Claude · triage"), "Shell");
    }

    #[test]
    fn plain_terminals_are_shells() {
        assert_eq!(terminal_label(None), "Shell");
        assert_eq!(terminal_label(Some(&AgentKind::Codex)), "Codex");
    }

    #[test]
    fn browser_label_prefers_title_then_host() {
        assert_eq!(
            browser_label(Some("Vite App"), Some("localhost")),
            "Browser · Vite App"
        );
        assert_eq!(
            browser_label(Some("  "), Some("localhost")),
            "Browser · localhost"
        );
        assert_eq!(browser_label(None, None), "Browser");
    }

    #[test]
    fn kind_colors_match_spec() {
        assert_eq!(kind_look(LookKind::Shell).color, rgb(0x3ec7d6));
        assert_eq!(kind_look(LookKind::Editor).color, rgb(0x3d8bfd));
        assert_eq!(kind_look(LookKind::Diff).color, rgb(0xe06c9f));
        assert_eq!(kind_look(LookKind::Browser).color, rgb(0x61afef));
    }

    #[test]
    fn factory_tab_not_in_menu() {
        // Every gate open: the ＋ menu opens no Factory tab (it is pinned
        // and derived from the task's run; `TabKind` has no Factory).
        let e = tab_menu_entries(&Prefs::default(), true, true);
        assert!(!e.is_empty());
        assert!(e.iter().all(|m| !format!("{m:?}").contains("Factory")), "{e:?}");
        let factory = Tab {
            agent: None,
            id: 1,
            title: String::new(),
            content: TabContent::Factory,
        };
        assert_eq!(tab_label(&factory), "Factory");
    }

    #[test]
    fn menu_puts_kinds_then_agents_in_settings_order_then_pi_chat() {
        let mut prefs = Prefs {
            agent_order: vec!["claude-code".into(), "codex".into()],
            ..Default::default()
        };
        for k in ["pi", "opencode", "kimi"] {
            prefs.agents.entry(k.into()).or_default().disabled = true;
        }
        let e = tab_menu_entries(&prefs, true, true);
        assert_eq!(
            e,
            vec![
                MenuEntry::Kind(TabKind::Shell),
                MenuEntry::Kind(TabKind::Editor),
                MenuEntry::Kind(TabKind::Diff),
                MenuEntry::Kind(TabKind::Browser),
                MenuEntry::Separator("Agents"),
                MenuEntry::Agent(AgentKind::ClaudeCode),
                MenuEntry::Agent(AgentKind::Codex),
                MenuEntry::Agent(AgentKind::Antigravity),
                MenuEntry::Agent(AgentKind::Grok),
                MenuEntry::Agent(AgentKind::Muse),
                MenuEntry::PiChat,
            ]
        );
        let e = tab_menu_entries(&prefs, false, false);
        assert!(!e.contains(&MenuEntry::Kind(TabKind::Diff)) && !e.contains(&MenuEntry::PiChat));
        assert!(e.contains(&MenuEntry::Kind(TabKind::Browser)));
    }
}
