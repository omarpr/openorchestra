//! Split out of `workspace.rs` (see its module docs). Pure relocation:
//! `impl HarnessWorkspace` methods for this feature area.

use super::super::*;
use super::sidebar::{resource_rows, render_resource_rows, sparkline};

/// The top bar's height. The traffic lights' y offset in `main.rs` (12px)
/// centres their 14px row on it.
const TOP_BAR_H: f32 = 38.0;

/// Room left of the top bar's content for the macOS traffic lights: the
/// buttons plus the window's 1px border, matching zed's `TRAFFIC_LIGHT_PADDING`
/// for current SDKs.
const TRAFFIC_LIGHT_PADDING: f32 = 80.0;

/// Which title-bar parts this OS provides and which the bar draws itself.
const BAR: &crate::platform::TitleBar = &crate::platform::CURRENT.title_bar;

/// Width of each sparkline in the top-bar chip.
const CHIP_SPARK_W: f32 = 56.0;
/// Height of the chip's sparklines: its bars are drawn to this.
/// The tallest the popover's per-worktree rows get before they scroll.
const STATS_ROWS_MAX_H: f32 = 360.0;

const CHIP_SPARK_H: f32 = 12.0;
/// Bars that fit it (the sparkline draws 2px bars with a 1px gap).
const CHIP_BARS: usize = 18;

/// What the chip shows for CPU and memory: the totals in the resource band's
/// format, or a placeholder before the first sample so the bar never shifts.
fn chip_values(total: Option<crate::resource_monitor::Usage>) -> (String, String) {
    use crate::resource_monitor::{fmt_cores, fmt_mem};
    match total {
        Some(t) => (fmt_cores(t.cpu_pct), fmt_mem(t.rss_bytes)),
        None => ("\u{2026}".into(), "\u{2026}".into()),
    }
}

/// The chip's accessible name: what it is, then its values once sampled.
fn chip_label(total: Option<crate::resource_monitor::Usage>) -> String {
    match total {
        Some(_) => {
            let (cpu, mem) = chip_values(total);
            format!("CPU and memory \u{b7} {cpu}, {mem}")
        }
        None => "CPU and memory".to_string(),
    }
}

/// One of the bar's own caption buttons (Windows): minimize, maximize and
/// close are this wide each.
const CAPTION_BUTTON_W: f32 = 46.0;
/// How many caption buttons the bar draws.
const CAPTION_BUTTONS: f32 = 3.0;
/// The gap between the chip and the caption buttons.
const CAPTION_GAP: f32 = 8.0;
/// The bar's right padding when the OS draws no caption buttons in it.
const BAR_END_PAD: f32 = 12.0;

/// How far the chip's right edge sits from the window's: past the caption
/// buttons and their gap when the bar draws them (`caption_buttons`), else
/// the bar's right padding. The stats popover lines its right edge up with
/// it, so it opens under the chip.
fn stats_chip_right(caption_buttons: bool) -> f32 {
    if caption_buttons {
        CAPTION_BUTTONS * CAPTION_BUTTON_W + CAPTION_GAP
    } else {
        BAR_END_PAD
    }
}

/// The newest samples that fit the chip's sparkline.
fn chip_tail(hist: &[f32]) -> &[f32] {
    &hist[hist.len().saturating_sub(CHIP_BARS)..]
}

impl HarnessWorkspace {
    /// The top bar, which is also the window's title bar (the native one is
    /// transparent — see `main.rs`): it leaves room for the traffic lights,
    /// drags the window, and zooms it on double-click, as a native bar would.
    pub(crate) fn render_top_bar(
        &self,
        hx: &HarnessTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Fullscreen hides the traffic lights, so their padding goes too.
        // Off macOS there are no traffic lights to leave room for.
        let traffic_light_room = if window.is_fullscreen() || !BAR.traffic_lights {
            12.0
        } else {
            TRAFFIC_LIGHT_PADDING
        };
        let r = self.resolve();
        let branch = r.as_ref().map(|r| r.branch.clone()).unwrap_or_default();
        let (project, task) = self.location_names();
        // The coordinator has no repo or branch of its own: the bar names
        // the task and says who you are talking to.
        let coordinator_of = self
            .focused_coordinator_task()
            .and_then(|tid| self.task_store.get(&tid).map(|t| t.name.clone()));
        div()
            .id("top-bar")
            .window_control_area(gpui::WindowControlArea::Drag)
            .flex()
            .flex_none()
            .items_center()
            .h(px(TOP_BAR_H))
            .pl(px(traffic_light_room))
            .when(!BAR.caption_buttons, |d| d.pr(px(BAR_END_PAD)))
            .bg(hx.bg0)
            .border_b_1()
            .border_color(hx.border)
            // Zed's title bar does the same: arm on press, move on the first
            // drag motion, disarm on release. Starting the move on press would
            // swallow clicks meant for the chip.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, _: &MouseDownEvent, _, _| {
                    ws.titlebar_should_move = true;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|ws, _: &MouseUpEvent, _, _| {
                    ws.titlebar_should_move = false;
                }),
            )
            .on_mouse_down_out(cx.listener(|ws, _: &MouseDownEvent, _, _| {
                ws.titlebar_should_move = false;
            }))
            .on_mouse_move(cx.listener(|ws, _: &MouseMoveEvent, window, _| {
                if ws.titlebar_should_move {
                    ws.titlebar_should_move = false;
                    window.start_window_move();
                }
            }))
            .on_click(|ev, window, _| {
                if ev.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            // Left: app menu. Center: title. Right: CPU and memory.
            .children(app_menu_button())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .min_w_0()
                    // Where you are, most specific last: project › task, then
                    // the branch. The app's own name was here before, and
                    // the window title already says that.
                    .when_some(coordinator_of.clone(), |d, name| {
                        d.child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(name),
                        )
                        .child(div().flex_none().text_xs().text_color(hx.tx2).child("·"))
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(hx.accent)
                                .child("coordinator"),
                        )
                    })
                    .when(coordinator_of.is_none(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(project),
                        )
                    })
                    .when_some(task.filter(|_| coordinator_of.is_none()), |d, task| {
                        d.child(div().flex_none().text_sm().text_color(hx.tx2).child("›"))
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_sm()
                                    .text_color(hx.tx0)
                                    .child(task),
                            )
                    })
                    .when(coordinator_of.is_none(), |d| {
                        d.child(div().flex_none().text_xs().text_color(hx.tx2).child("·"))
                            .child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_xs()
                                    .font_family(hx.font_mono)
                                    .text_color(hx.tx1)
                                    .child(branch),
                            )
                    })
                    .children(self.render_a2a_delegation_chip(hx))
                    .children(self.render_remote_chip(hx, cx)),
            )
            .child(self.render_stats_chip(hx, cx))
            .children(caption_buttons(hx, window))
    }

    /// CPU and memory at the right end of the bar, on every screen: a label,
    /// a short sparkline and the value for each. A click opens the full
    /// resource band and each worktree's share under it
    /// ([`Self::render_stats_popover`]).
    pub(crate) fn render_stats_chip(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let total = self.resource.as_ref().map(|s| s.total);
        let (cpu, mem) = chip_values(total);
        let cpu_hist: Vec<f32> = self.resource_history.iter().map(|u| u.cpu_pct).collect();
        let mem_hist: Vec<f32> = self.resource_history.iter().map(|u| u.rss_bytes as f32).collect();
        let part = |label: &'static str, hist: &[f32], value: String, color: gpui::Rgba| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .child(div().text_xs().text_color(hx.tx2).child(label))
                .child(
                    div()
                        .w(px(CHIP_SPARK_W))
                        .h(px(CHIP_SPARK_H))
                        .flex_none()
                        .flex()
                        .items_end()
                        .overflow_hidden()
                        .child(sparkline(chip_tail(hist), color, CHIP_SPARK_H)),
                )
                .child(div().text_xs().text_color(hx.tx1).child(value))
        };
        div()
            .id("stats-chip")
            .role(gpui::Role::Button)
            .aria_label(chip_label(total))
            // Windows: the bar is the window's drag area, which takes the
            // click unless this blocks it, as the caption buttons do.
            .when(BAR.drag_area_takes_clicks, |d| d.occlude())
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_2()
            .py_0p5()
            .rounded_md()
            .cursor_pointer()
            .hover(|d| d.bg(hx.surface))
            .tooltip(tip("CPU and memory, with each worktree's share"))
            .child(part("CPU", &cpu_hist, cpu, hx.accent))
            .child(part("MEM", &mem_hist, mem, hx.green))
            // Stop the press here, as the remote chip does: reaching the bar
            // it would arm the window drag, and moving before release would
            // move the window instead of clicking the chip.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            // And the click, so a double-click on the chip doesn't also zoom
            // the window through the bar's title-bar handler.
            .on_click(cx.listener(|ws, _, window, cx| {
                cx.stop_propagation();
                ws.toggle_stats_popover(window, cx);
            }))
            .into_any_element()
    }

    /// The chip's popover: the resource band in a card under the chip, its
    /// right edge on the chip's, with each worktree's share listed under
    /// the band. A press outside closes it (the backdrop in `render`), and
    /// so does escape.
    pub(crate) fn render_stats_popover(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let rows = resource_rows(self.resource.as_ref());
        div()
            .id("stats-popover")
            .absolute()
            .top(px(TOP_BAR_H))
            .right(px(stats_chip_right(BAR.caption_buttons)))
            .w(px(260.0))
            .pt_2()
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .key_context("HarnessModal")
            .track_focus(&self.stats_focus)
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| {
                ws.close_stats_popover(window, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.render_resource_band(hx, cx))
            .child(
                div()
                    .px_3()
                    .pt_1p5()
                    .pb_2()
                    .border_t_1()
                    .border_color(hx.border)
                    .child(
                        // Many busy worktrees would run the list past the
                        // window's bottom: it scrolls inside the card.
                        div()
                            .id("stats-popover-rows")
                            .max_h(px(STATS_ROWS_MAX_H))
                            .overflow_y_scroll()
                            .child(render_resource_rows(hx, &rows)),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn toggle_stats_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stats_popover {
            self.close_stats_popover(window, cx);
        } else {
            self.stats_popover = true;
            window.focus(&self.stats_focus, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_stats_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stats_popover {
            self.stats_popover = false;
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    /// Remote control for the current tab: a chip that shows whether paired
    /// phones can reach it and toggles that. Terminal tabs only.
    fn render_remote_chip(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::workspace::remote::{
            ChipClick, RemoteChip, RemoteServe, chip_click, mark_note, remote_chip,
        };
        let key = self.resolve()?.key;
        let tab = self.panes.get(&key)?.active_tab()?;
        let tab_id = tab.id;
        let is_shell = matches!(Self::remote_tab_kind(tab), Some(TabKind::Shell));
        let marked = self.remote_is_marked(&key, tab_id);
        let state = remote_chip(
            Self::remote_tab_kind(tab).is_some(),
            marked,
            self.remote_live(),
        )?;
        let (fg, bg, border, tooltip) = match state {
            RemoteChip::Off if !self.remote.file.enabled => (
                hx.tx2,
                None,
                hx.border,
                "Remote control is off \u{2014} click to turn it on in Settings",
            ),
            RemoteChip::Off => (
                hx.tx2,
                None,
                hx.border,
                "Let paired devices see and type into this tab",
            ),
            RemoteChip::OnLive => (
                hx.accent,
                Some(tint(hx.accent, 0.16)),
                tint(hx.accent, 0.16),
                "Paired devices can see and type into this tab \u{2014} click to stop",
            ),
            RemoteChip::OnUnreachable => (
                hx.amber,
                Some(tint(hx.amber, 0.16)),
                tint(hx.amber, 0.16),
                "Remote control is off \u{2014} click to turn it on in Settings",
            ),
        };
        // A device typing into this tab right now: say who, on the chip.
        let typing = (state == RemoteChip::OnLive)
            .then(|| self.remote_typing(&crate::tmux::session_name(&key, tab_id)))
            .flatten();
        let label = match (state, &typing) {
            (RemoteChip::OnLive, Some(device)) => format!("{device} typing\u{2026}"),
            (RemoteChip::Off, _) => "Remote off".to_string(),
            (RemoteChip::OnLive, None) => "Remote on".to_string(),
            (RemoteChip::OnUnreachable, _) => "Remote paused".to_string(),
        };
        let dot_alpha = self.remote_dot_opacity();
        Some(
            div()
                .id("top-remote-chip")
                // Windows: the bar is the window's drag area (HTCAPTION), which takes
                // the click unless this blocks it, as the caption buttons do.
                .when(BAR.drag_area_takes_clicks, |d| d.occlude())
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .h(px(20.0))
                .px_1p5()
                .rounded_md()
                .border_1()
                .border_color(border)
                .when_some(bg, |d, bg| d.bg(bg))
                .text_xs()
                .text_color(fg)
                .cursor_pointer()
                .tooltip(tip(tooltip))
                .hover(|d| d.bg(hx.surface_hover))
                .when(state == RemoteChip::OnLive, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(hx.accent)
                            .opacity(dot_alpha),
                    )
                })
                .when(state == RemoteChip::Off, |d| {
                    d.child(
                        gpui::svg()
                            .size(px(12.0))
                            .flex_none()
                            .path("icons/oo/devices.svg")
                            .text_color(fg),
                    )
                })
                .child(label)
                // Stop here so the title bar's drag / double-click zoom
                // doesn't fire from the chip.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
                )
                .on_click(cx.listener(move |ws, _, window, cx| {
                    cx.stop_propagation();
                    let key = ws.resolve().map(|r| r.key).unwrap_or_default();
                    let marked = ws.remote_is_marked(&key, tab_id);
                    if let ChipClick::OpenSettings { mark } =
                        chip_click(ws.remote.file.enabled, marked)
                    {
                        if mark {
                            ws.remote_toggle_mark(&key, tab_id, cx);
                        }
                        ws.open_settings(SettingsSection::Remote, window, cx);
                        ws.set_note(
                            "Turn on Remote control to reach this tab from your devices"
                                .to_string(),
                        );
                        cx.notify();
                        return;
                    }
                    ws.remote_toggle_mark(&key, tab_id, cx);
                    let now = ws.remote_is_marked(&key, tab_id);
                    let other = ws.remote.serve == RemoteServe::OtherBuild;
                    if let Some(n) = mark_note(ws.remote.file.enabled, other, now) {
                        ws.set_note(n.to_string());
                    } else if now && is_shell {
                        ws.set_note(
                            "Remote on \u{2014} paired devices can use this shell".to_string(),
                        );
                    }
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The task whose coordinator agent is focused, if any: the same test
    /// `ensure_pane` uses (the resolved pane is the coordinator's), so a stale
    /// member id that fell back to the coordinator counts too.
    pub(crate) fn focused_coordinator_task(&self) -> Option<String> {
        let r = self.resolve()?;
        let tid = r.task_id?;
        (r.key == a2a_broker::coordinator_pane_key(&tid)).then_some(tid)
    }

    /// Compact status of the selected task's `oo` requests between its
    /// agents; nothing while there are none.
    fn render_a2a_delegation_chip(&self, hx: &HarnessTheme) -> Option<AnyElement> {
        let rows = self.oo_link_summary();
        if rows.is_empty() {
            return None;
        }
        let working = rows
            .iter()
            .filter(|(_, _, s)| *s == "working" || *s == "submitted")
            .count();
        let done = rows.iter().filter(|(_, _, s)| *s == "completed").count();
        let label = format!("oo {working} active · {done} done");
        Some(
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .bg(hx.surface)
                .text_xs()
                .font_family(hx.font_mono)
                .text_color(if working > 0 { hx.amber } else { hx.tx2 })
                .child(label)
                .into_any_element(),
        )
    }

    /// The selected project's name and, for a task, the task's name (with the
    /// focused member's project when the task spans several).
    pub(crate) fn location_names(&self) -> (String, Option<String>) {
        match &self.selection {
            Selection::Main(repo) if !repo.is_empty() => (repo.clone(), None),
            Selection::Main(_) => ("No project".into(), None),
            Selection::Task { task_id, member_id } => {
                let Some(task) = self.task_store.get(task_id) else {
                    return ("No project".into(), None);
                };
                let member = member_id
                    .as_deref()
                    .and_then(|id| task.members.iter().find(|m| m.worktree_id == id))
                    .or_else(|| task.home_member());
                let project = member.map(|m| m.repo.clone()).unwrap_or_default();
                (project, Some(task.name.clone()))
            }
            Selection::Worktree(id) => match self.manager.registry.get(id) {
                Some(e) => (e.repo.clone(), Some(e.name.clone())),
                None => ("No project".into(), None),
            },
        }
    }
}

thread_local! {
    static APP_MENU: ::ui::PopoverMenuHandle<::ui::ContextMenu> = Default::default();
}

/// The ☰ menu is open: an overlay a browser page must not cover
/// (`HarnessWorkspace::overlay_open`).
pub(crate) fn app_menu_open() -> bool {
    APP_MENU.with(|h| h.is_deployed())
}

/// The app's menus behind a ☰ button at the bar's left, off macOS: gpui
/// draws no menu bar there, so About, Check for updates, Settings, First-time
/// Checks, Quit and the Go / View items (`main.rs`'s `app_menus`, the same
/// list the macOS menu bar shows) would otherwise be reachable only by
/// shortcut. Each entry shows its binding. The Edit menu is left out: its
/// verbs are the standard keys and act where the focus is, which a click on
/// this menu would move.
fn app_menu_button() -> Option<gpui::AnyElement> {
    if !BAR.app_menu_button {
        return None;
    }
    let menu = ::ui::PopoverMenu::new("app-menu")
        .with_handle(APP_MENU.with(|h| h.clone()))
        // The tooltip only while the menu is closed: open, it drew over the
        // menu's first item ("About openOrchestra").
        .trigger_with_tooltip(
            ::ui::IconButton::new("app-menu-button", ::ui::IconName::Menu)
                .icon_size(::ui::IconSize::Small),
            ::ui::Tooltip::text("Menu"),
        )
        .anchor(gpui::Anchor::TopLeft)
        .menu(|window, cx| {
            Some(::ui::ContextMenu::build(window, cx, |mut menu, _, _| {
                let menus = crate::app_menus().into_iter().filter(|m| m.name != "Edit");
                for (i, m) in menus.enumerate() {
                    if i > 0 {
                        menu = menu.separator();
                    }
                    if m.name != "openOrchestra" {
                        menu = menu.header(m.name.clone());
                    }
                    for item in m.items {
                        menu = match item {
                            gpui::MenuItem::Separator => menu.separator(),
                            gpui::MenuItem::Action { name, action, .. } => menu.action(name, action),
                            _ => menu,
                        };
                    }
                }
                menu
            }))
        });
    Some(div().flex_none().pl_1().occlude().child(menu).into_any_element())
}

/// Windows port (exploratory): the native title bar is hidden (transparent
/// titlebar, as on macOS) but Windows draws no traffic lights, so the bar
/// carries its own minimize / maximize / close. Hit-testing is native: each
/// button is a `WindowControlArea`, which gpui answers WM_NCHITTEST with.
fn caption_buttons(hx: &HarnessTheme, window: &Window) -> Option<gpui::AnyElement> {
    if !BAR.caption_buttons {
        return None;
    }
    let button = |id: &'static str, glyph: &'static str, area: gpui::WindowControlArea| {
        let close = matches!(area, gpui::WindowControlArea::Close);
        let hover_bg = if close { gpui::rgb(0xe81120) } else { hx.surface };
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .w(px(CAPTION_BUTTON_W))
            .h_full()
            .text_size(px(10.0))
            .text_color(hx.tx1)
            .hover(move |d| d.bg(hover_bg).text_color(if close { gpui::rgb(0xffffff) } else { hx.tx0 }))
            .window_control_area(area)
            .child(glyph)
    };
    Some(
        div()
            .id("windows-caption-buttons")
            .font_family("Segoe Fluent Icons")
            .flex()
            .flex_none()
            .h_full()
            .ml(px(CAPTION_GAP))
            .child(button("caption-min", "\u{e921}", gpui::WindowControlArea::Min))
            .child(if window.is_maximized() {
                button("caption-max", "\u{e923}", gpui::WindowControlArea::Max)
            } else {
                button("caption-max", "\u{e922}", gpui::WindowControlArea::Max)
            })
            .child(button("caption-close", "\u{e8bb}", gpui::WindowControlArea::Close))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_monitor::Usage;

    #[test]
    fn chip_shows_a_placeholder_before_the_first_sample() {
        assert_eq!(chip_values(None), ("\u{2026}".to_string(), "\u{2026}".to_string()));
    }

    #[test]
    fn chip_formats_like_the_resource_band() {
        let u = Usage { cpu_pct: 30.0, rss_bytes: 512 * (1 << 20) };
        assert_eq!(chip_values(Some(u)), ("0.3 cores".to_string(), "512 MB".to_string()));
    }

    #[test]
    fn chip_names_its_values() {
        assert_eq!(chip_label(None), "CPU and memory");
        let u = Usage { cpu_pct: 30.0, rss_bytes: 512 * (1 << 20) };
        assert_eq!(chip_label(Some(u)), "CPU and memory \u{b7} 0.3 cores, 512 MB");
    }

    #[test]
    fn the_popover_opens_under_the_chip() {
        // macOS and Linux: the bar's right padding only.
        assert_eq!(stats_chip_right(false), BAR_END_PAD);
        // Windows: past the three caption buttons and their gap.
        assert_eq!(stats_chip_right(true), 3.0 * 46.0 + 8.0);
    }

    #[test]
    fn chip_sparkline_keeps_the_newest_samples() {
        let h: Vec<f32> = (0..40).map(|i| i as f32).collect();
        let t = chip_tail(&h);
        assert_eq!(t.len(), CHIP_BARS);
        assert_eq!(*t.last().unwrap(), 39.0);
        assert_eq!(chip_tail(&h[..3]).len(), 3);
        assert!(chip_tail(&[]).is_empty());
    }
}
