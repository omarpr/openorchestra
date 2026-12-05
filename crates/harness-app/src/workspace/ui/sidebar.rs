//! Split out of `workspace.rs` (see its module docs). Pure relocation:
//! `impl HarnessWorkspace` methods for this feature area.

use super::super::*;
use crate::workspace::remote::worktree_pane_key;

pub(crate) mod links;
mod projects;

/// The sidebar's three top-level sections, in render order.
///
/// They exist as one type so every header goes through
/// [`HarnessWorkspace::section_header`] — height, separators, disclosure and
/// collapse state cannot drift apart the way three hand-rolled headers did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SidebarSection {
    Stats,
    Tasks,
    Projects,
    Archived,
    /// The Ports tool tab's two lists. Not sidebar sections, but they use the
    /// same header so collapsing looks and persists the same everywhere.
    PortsTask,
    PortsOther,
}

impl SidebarSection {
    /// Also the persistence key in `Prefs::collapsed_sections`.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Stats => "STATS",
            Self::Tasks => "TASKS",
            Self::Projects => "PROJECTS",
            Self::Archived => "ARCHIVED",
            Self::PortsTask => "THIS TASK",
            Self::PortsOther => crate::platform::CURRENT.ports_elsewhere,
        }
    }

    /// What the header shows: the label, except where the label alone
    /// would be ambiguous. ARCHIVED lists removed projects, while the
    /// sidebar's "Archived tasks & worktrees" entry is a different list, so
    /// its header says which. The label stays the persistence key.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Archived => "ARCHIVED PROJECTS",
            other => other.label(),
        }
    }

    /// Whether the section starts collapsed. ARCHIVED does: it is a list you
    /// reach into now and then, and open by default it grows with every
    /// archive and eats the height PROJECTS scrolls in.
    pub(crate) fn collapsed_by_default(self) -> bool {
        matches!(self, Self::Archived | Self::PortsOther)
    }
}

/// The most of the sidebar's height TASKS takes before scrolling inside
/// itself, leaving PROJECTS room however many tasks there are.
const TASKS_MAX_SHARE: f32 = 0.3;

/// The Factories entry's accessible label: its name, how many runs need the
/// user, and the one-line summary, each only when there is something to say.
fn factory_entry_label(need_you: usize, line: &str) -> String {
    match (need_you, line.is_empty()) {
        (0, true) => "Factories".to_string(),
        (0, false) => format!("Factories, {line}"),
        (n, true) => format!("Factories, {n} need you"),
        (n, false) => format!("Factories, {n} need you, {line}"),
    }
}

/// The share of the sidebar TASKS is capped at, or `None` for no cap. With
/// PROJECTS collapsed there is nothing to leave room for, so TASKS may use
/// the free space (it still shrinks and scrolls to what is actually left).
fn tasks_max_share(projects_collapsed: bool) -> Option<f32> {
    (!projects_collapsed).then_some(TASKS_MAX_SHARE)
}

/// Archived rows shown before the section scrolls inside itself.
const ARCHIVED_VISIBLE_ROWS: f32 = 5.0;
const ARCHIVED_ROW_H: f32 = 30.0;

/// Every section header is this tall — the value TASKS was missing, which is
/// why it read as cramped next to STATS and PROJECTS.
const SECTION_HEADER_H: f32 = 34.0;

impl HarnessWorkspace {
    /// A section's trailing `+` button. Stops propagation so adding a task or
    /// project never also toggles the section it lives in.
    fn section_add_button(
        &self,
        hx: &HarnessTheme,
        id: &'static str,
        tip_text: &'static str,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .size(px(20.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_color(hx.tx1)
            .cursor_pointer()
            .tooltip(tip(tip_text))
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .child("+")
            .on_click(cx.listener(move |ws, _, window, cx| {
                cx.stop_propagation();
                on_click(ws, window, cx);
            }))
    }

    /// `collapsed_sections` records the sections the user has flipped away
    /// from their default, so for every section but ARCHIVED (default
    /// collapsed) membership still simply means "collapsed" — existing prefs
    /// files read exactly as before.
    pub(crate) fn section_collapsed(&self, section: SidebarSection) -> bool {
        self.prefs.collapsed_sections.contains(section.label()) != section.collapsed_by_default()
    }

    /// One sidebar section header: disclosure caret, label, optional trailing
    /// action. The whole strip is the click target.
    ///
    /// STATS is the only section without a top border: it sits directly under
    /// the window chrome, which already draws that edge. Every other section
    /// carries one so the sidebar reads as stacked bands.
    ///
    /// Only a collapsed header draws a bottom rule. An open section's content
    /// hangs straight off its header: a rule between them made PROJECTS read
    /// as an empty band with the projects in some unlabelled section below.
    pub(crate) fn section_header(
        &self,
        hx: &HarnessTheme,
        section: SidebarSection,
        action: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.section_collapsed(section);
        let label = section.label();
        div()
            .id(label)
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(SECTION_HEADER_H))
            .px_3()
            .when(section != SidebarSection::Stats, |d| d.border_t_1())
            .when(collapsed, |d| d.border_b_1())
            .border_color(hx.border)
            .cursor_pointer()
            .hover(|d| d.bg(hx.surface))
            .tooltip(tip(if collapsed {
                "Expand section"
            } else {
                "Collapse section"
            }))
            .on_click(cx.listener(move |ws, _, _, cx| {
                // Same set-not-map discipline as project collapse: going back
                // to the default removes the entry rather than persisting it.
                if !ws.prefs.collapsed_sections.remove(label) {
                    ws.prefs.collapsed_sections.insert(label.to_string());
                }
                ws.save_prefs(cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(hx.tx2)
                    .child(if collapsed { "▸" } else { "▾" }),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx2)
                    .child(section.title()),
            )
            .children(action)
    }

    /// The resource band atop the sidebar: openOrchestra's whole CPU/memory
    /// footprint as two labelled sparklines, with a per-worktree breakdown on
    /// hover. `base + Σ worktrees` by construction, so the hover rows add up to
    /// the totals shown here.
    pub(crate) fn render_resource_band(
        &self,
        hx: &HarnessTheme,
        _cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use crate::resource_monitor::{fmt_cores, fmt_cpu, fmt_mem};
        let snap = self.resource.as_ref();
        let cpu_label = snap
            .map(|s| fmt_cores(s.total.cpu_pct))
            .unwrap_or_else(|| "—".into());
        let mem_label = snap
            .map(|s| fmt_mem(s.total.rss_bytes))
            .unwrap_or_else(|| "—".into());
        let cpu_hist: Vec<f32> = self.resource_history.iter().map(|u| u.cpu_pct).collect();
        let mem_hist: Vec<f32> = self
            .resource_history
            .iter()
            .map(|u| u.rss_bytes as f32)
            .collect();

        // Hover breakdown: worktrees with any usage, most-CPU first, then the
        // shared base-app row (muted) so the rows sum to the total.
        let mut rows: Vec<ResourceRow> = Vec::new();
        if let Some(s) = snap {
            let mut wts: Vec<&crate::resource_monitor::WorktreeUsage> = s
                .per_worktree
                .iter()
                .filter(|w| w.usage.cpu_pct >= 0.5 || w.usage.rss_bytes > 0)
                .collect();
            wts.sort_by(|a, b| {
                b.usage
                    .cpu_pct
                    .partial_cmp(&a.usage.cpu_pct)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            rows.extend(wts.iter().map(|w| ResourceRow {
                label: w.label.clone(),
                cpu: fmt_cpu(w.usage.cpu_pct),
                mem: fmt_mem(w.usage.rss_bytes),
                muted: false,
            }));
            rows.push(ResourceRow {
                label: "App (base)".into(),
                cpu: fmt_cpu(s.base.cpu_pct),
                mem: fmt_mem(s.base.rss_bytes),
                muted: true,
            });
        }

        let series = |label: &'static str, value: String, hist: Vec<f32>, color: gpui::Rgba| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .h(px(15.0))
                .child(
                    div()
                        .w(px(30.0))
                        .flex_none()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(label),
                )
                .child(sparkline(&hist, color))
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(hx.tx0)
                        .child(value),
                )
        };

        div()
            .id("resource-band")
            .flex()
            .flex_col()
            .flex_none()
            .px_3()
            .pt_0p5()
            .pb_2()
            .gap_0p5()
            .tooltip(move |_window, cx| cx.new(|_| ResourceTooltip { rows: rows.clone() }).into())
            .child(series("CPU", cpu_label, cpu_hist, hx.accent))
            .child(series("MEM", mem_label, mem_hist, hx.green))
    }

    /// While STATS is collapsed, its totals ride on the header line
    /// ("0.3 cores · 618 MB") so collapsing it hides the sparklines, not the numbers.
    /// `None` while open (the band below shows them) or before the first sample.
    fn stats_summary(&self, hx: &HarnessTheme) -> Option<AnyElement> {
        use crate::resource_monitor::{fmt_cores, fmt_mem};
        if !self.section_collapsed(SidebarSection::Stats) {
            return None;
        }
        let total = self.resource.as_ref()?.total;
        Some(
            div()
                .flex_none()
                .text_xs()
                .text_color(hx.tx1)
                .child(format!(
                    "{} · {}",
                    fmt_cores(total.cpu_pct),
                    fmt_mem(total.rss_bytes)
                ))
                .into_any_element(),
        )
    }

    /// PROJECTS' trailing `+` — adds a git repository.
    fn projects_add_button(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let add = self
            .section_add_button(
                hx,
                "project-plus",
                "Add a git repository as a project",
                |ws, window, cx| ws.add_project(window, cx),
                cx,
            )
            .into_any_element();
        self.with_reorder_button(hx, ReorderList::Projects, self.data.repos.len(), add, cx)
    }

    /// `⇅` left of a section's `+`, opening that list's reorder panel — only
    /// once there is something to reorder (2+ rows).
    fn with_reorder_button(
        &self,
        hx: &HarnessTheme,
        list: ReorderList,
        rows: usize,
        add: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if rows < 2 {
            return add;
        }
        let (id, tip_text) = match list {
            ReorderList::Projects => ("project-reorder", "Reorder projects"),
            ReorderList::Tasks => ("task-reorder", "Reorder tasks"),
        };
        let reorder = div()
            .id(id)
            .size(px(20.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_xs()
            .text_color(hx.tx1)
            .cursor_pointer()
            .tooltip(tip(tip_text))
            .hover(|d| d.bg(hx.surface).text_color(hx.tx0))
            .child("⇅")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    ws.project_menu = None;
                    ws.reorder_panel =
                        Some((list, ev.position.x - px(200.0), ev.position.y + px(10.0)));
                    cx.notify();
                }),
            )
            // The header strip toggles collapse on click; keep that click here.
            .on_click(|_, _, cx| cx.stop_propagation());
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(reorder)
            .child(add)
            .into_any_element()
    }

    /// TASKS' trailing `+` — opens the inline new-task editor, expanding the
    /// section first so the editor it reveals is actually on screen.
    fn tasks_add_button(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let add = self
            .section_add_button(
                hx,
                "task-plus",
                "New task",
                |ws, window, cx| {
                    if ws
                        .prefs
                        .collapsed_sections
                        .remove(SidebarSection::Tasks.label())
                    {
                        ws.save_prefs(cx);
                    }
                    ws.open_new_task(window, cx);
                },
                cx,
            )
            .into_any_element();
        self.with_reorder_button(hx, ReorderList::Tasks, self.data.tasks.len(), add, cx)
    }

    /// The sidebar's Factories entry: opens the Factory view, and is drawn
    /// selected while it is open. An amber "N need you" pill when any run
    /// waits on you, and a second line such as "1 running · 4 done today".
    /// The Workflows entry sits directly under it.
    fn render_factory_entry(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.factory_view.is_some();
        let (need_you, line) = self.factory_entry_summary();
        let label = factory_entry_label(need_you, &line);
        let workflows = self.render_workflows_entry(hx, cx);
        div().flex_none().border_t_1().border_color(hx.border).py_1().child(
            div()
                .id("sidebar-factory")
                .role(gpui::Role::Button)
                .aria_label(label)
                .flex()
                .flex_col()
                .gap_0p5()
                .mx_1()
                .px_2()
                .py_1()
                .rounded_md()
                // An accent edge marks the open view; the padding gives back
                // its 2 px so the text does not move.
                .when(selected, |d| {
                    d.bg(selected_row_bg(hx))
                        .border_l_2()
                        .border_color(hx.accent)
                        .pl(px(6.0))
                })
                .cursor_pointer()
                .hover({
                    let bg = row_hover_bg(hx, selected);
                    move |d| d.bg(bg)
                })
                .on_click(
                    cx.listener(|ws, _, window, cx| ws.open_factory_view(None, false, window, cx)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            svg()
                                .path("icons/oo/factory.svg")
                                .size(px(14.0))
                                .flex_none()
                                .text_color(if selected { hx.accent } else { hx.tx1 }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child("Factories"),
                        )
                        .when(need_you > 0, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(tint(hx.amber, 0.16))
                                    .text_xs()
                                    .text_color(hx.amber)
                                    .child(div().size(px(7.0)).rounded_full().bg(hx.amber))
                                    .child(format!("{need_you} need you")),
                            )
                        }),
                )
                .when(!line.is_empty(), |d| {
                    // 14 px icon + the row's gap_2 (8 px): lines up under the text.
                    d.child(
                        div()
                            .pl(px(22.0))
                            .text_xs()
                            .text_color(hx.tx2)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(line),
                    )
                }),
        )
        .child(workflows)
    }

    /// The sidebar's Workflows entry, in the Factories entry's row style
    /// with no count: opens the Workflows page, and is drawn selected while
    /// it is open.
    fn render_workflows_entry(&self, hx: &HarnessTheme, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.workflows_view.is_some();
        div()
            .id("sidebar-workflows")
            .role(gpui::Role::Button)
            .aria_label("Workflows")
            .aria_selected(selected)
            .flex()
            .items_center()
            .gap_2()
            .mx_1()
            .px_2()
            .py_1()
            .rounded_md()
            // An accent edge marks the open page; the padding gives back its
            // 2 px so the text does not move.
            .when(selected, |d| {
                d.bg(selected_row_bg(hx))
                    .border_l_2()
                    .border_color(hx.accent)
                    .pl(px(6.0))
            })
            .cursor_pointer()
            .hover({
                let bg = row_hover_bg(hx, selected);
                move |d| d.bg(bg)
            })
            .on_click(cx.listener(|ws, _, window, cx| ws.open_workflows_view(window, cx)))
            .child(
                svg()
                    .path("icons/list_tree.svg")
                    .size(px(14.0))
                    .flex_none()
                    .text_color(if selected { hx.accent } else { hx.tx1 }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(hx.tx0)
                    .child("Workflows"),
            )
            .into_any_element()
    }

    /// The sidebar's **Archived tasks & worktrees (N)** entry, at its foot in the Workflows
    /// entry's row style: opens the Archived list. N counts archived tasks
    /// and projects' plain worktrees; `None` when there are none.
    fn render_archived_tasks_entry(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let n = self.archived_count();
        if n == 0 {
            return None;
        }
        let selected = self.archived_tasks.is_some();
        let label = archived_entry_label(n);
        Some(
            div()
                .flex_none()
                .border_t_1()
                .border_color(hx.border)
                .py_1()
                .child(
                    div()
                        .id("sidebar-archived-tasks")
                        .role(gpui::Role::Button)
                        .aria_label(label.clone())
                        .flex()
                        .items_center()
                        .gap_2()
                        .mx_1()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .when(selected, |d| {
                            d.bg(selected_row_bg(hx))
                                .border_l_2()
                                .border_color(hx.accent)
                                .pl(px(6.0))
                        })
                        .cursor_pointer()
                        .hover({
                            let bg = row_hover_bg(hx, selected);
                            move |d| d.bg(bg)
                        })
                        .on_click(
                            cx.listener(|ws, _, window, cx| ws.open_archived_tasks(window, cx)),
                        )
                        .child(
                            svg()
                                .path("icons/archive.svg")
                                .size(px(14.0))
                                .flex_none()
                                .text_color(if selected { hx.accent } else { hx.tx1 }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(hx.tx0)
                                .child(label),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn render_sidebar(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut column = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.prefs.sidebar_width))
            .h_full()
            .bg(hx.bg1)
            .border_r_1()
            .border_color(hx.border)
            .overflow_hidden();
        column = self.with_stats_head(column, hx, cx);

        if self.data.repos.is_empty() {
            let action = self.projects_add_button(hx, cx);
            column =
                column.child(self.section_header(hx, SidebarSection::Projects, Some(action), cx));
            if !self.section_collapsed(SidebarSection::Projects) {
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .mt(px(40.0))
                        .px_3()
                        .child(div().text_sm().text_color(hx.tx1).child("No projects yet"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(hx.tx2)
                                .child("Open a git repository to begin."),
                        ),
                );
            }
            column = column
                .child(div().flex_1())
                .children(self.render_archived_tasks_entry(hx, cx))
                .when(!self.archived_repos.is_empty(), |d| {
                    d.child(self.render_archived(hx, cx))
                });
            return column;
        }

        column = column.child(self.render_factory_entry(hx, cx));

        // Every section header stays put; each body scrolls inside its own
        // section. TASKS takes what it needs up to a share of the sidebar, so
        // a long task list can't push PROJECTS out of view; PROJECTS takes
        // the rest, and being `flex_1` even when short keeps ARCHIVED at the
        // bottom.
        let tasks_action = self.tasks_add_button(hx, cx);
        let projects_collapsed = self.section_collapsed(SidebarSection::Projects);
        let tasks_share = tasks_max_share(projects_collapsed);
        let mut tasks_col = div()
            .flex()
            .flex_col()
            // Uncapped, TASKS must be able to shrink below its content so the
            // PROJECTS header below it is never pushed out of view.
            .when(tasks_share.is_some(), |d| d.flex_none())
            .when(tasks_share.is_none(), |d| d.flex_initial().min_h_0())
            .when_some(tasks_share, |d, share| d.max_h(gpui::relative(share)))
            .child(self.section_header(hx, SidebarSection::Tasks, Some(tasks_action), cx));
        if !self.section_collapsed(SidebarSection::Tasks) {
            // Body gets its own top padding now that the header owns the rule.
            let mut body = div()
                .id("tasks-scroll")
                .flex()
                .flex_col()
                .flex_initial()
                .min_h_0()
                .overflow_y_scroll()
                .pt(px(4.0));
            // Rows keep their height (`flex_none`): as flex items they would
            // otherwise squash to fit before the body ever scrolled.
            for task in crate::workspace::sidebar_sort::sorted_by_name(
                &self.data.tasks,
                self.prefs.tasks_sort,
                |t| &t.name,
            ) {
                body = body.child(div().flex_none().child(self.render_task_row(hx, task, cx)));
            }
            // An open TASKS with nothing in it read as a stray header; one
            // muted line says what the section is for and how to fill it.
            if self.data.tasks.is_empty() {
                body = body.child(
                    div()
                        .flex_none()
                        .px_3()
                        .pb_2()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child("No tasks — + to start one"),
                );
            }
            tasks_col = tasks_col.child(body);
        }

        let projects_action = self.projects_add_button(hx, cx);
        let mut projects = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            // Collapsed, PROJECTS is just its header: keep that much even
            // when a tall TASKS list wants the whole column.
            .when(projects_collapsed, |d| d.min_h(px(SECTION_HEADER_H)))
            .child(self.section_header(hx, SidebarSection::Projects, Some(projects_action), cx));
        if !projects_collapsed {
            let mut body = div()
                .id("projects-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pt(px(4.0));
            for repo in self.repos_shown() {
                body = body.child(
                    div()
                        .flex_none()
                        .child(self.render_repo_group(hx, repo, cx)),
                );
            }
            projects = projects.child(body);
        }

        column = column
            .child(tasks_col)
            .child(projects)
            .children(self.render_legacy_hooks_notice(hx, cx))
            .children(self.render_archived_tasks_entry(hx, cx))
            .when(!self.archived_repos.is_empty(), |d| {
                d.child(self.render_archived(hx, cx))
            });
        column
    }

    /// STATS opens the column, above Factories: its header and, while open,
    /// the resource band.
    fn with_stats_head(
        &self,
        mut column: gpui::Div,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        column = column.child(self.section_header(
            hx,
            SidebarSection::Stats,
            self.stats_summary(hx),
            cx,
        ));
        if !self.section_collapsed(SidebarSection::Stats) {
            column = column.child(self.render_resource_band(hx, cx));
        }
        column
    }

    /// The small accent dot on a sidebar row whose worktree (pane `key`) has
    /// at least one tab marked for remote control.
    pub(crate) fn remote_dot(
        &self,
        hx: &HarnessTheme,
        id: String,
        key: &str,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        crate::workspace::remote::worktree_has_marks(&self.remote.file, key).then(|| {
            div()
                .id(gpui::SharedString::from(id))
                .flex_none()
                .size(px(6.0))
                .rounded_full()
                .bg(hx.accent)
                .opacity(self.remote_dot_opacity())
                .tooltip(tip("Remote control on"))
        })
    }

    fn render_task_row(
        &self,
        hx: &HarnessTheme,
        task: &crate::data::TaskView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let task_id = task.id.clone();
        let selected = matches!(
            &self.selection,
            Selection::Task { task_id: tid, .. } if tid == &task.id
        ) && !self.center_covered();
        let renaming = matches!(self.edit_kind(), Some(EditKind::Rename(rid)) if rid == &task.id);
        let avatar_open = matches!(self.edit_kind(), Some(EditKind::Avatar(aid)) if aid == &task.id);
        let task_ending = self.ending.get(&task.id).copied();
        let color = SWATCHES[(task.color as usize) % SWATCHES.len()];
        let tid_click = task_id.clone();
        let menu_id = task_id.clone();
        // A multi-project task's tile is its coordinator agent; the repo rows
        // under it are the specialists it delegates to.
        let multi = task.members.len() >= 2;
        let task_pr = task
            .members
            .first()
            .filter(|_| !multi)
            .and_then(|member| self.worktree_pull_request(&member.worktree_id, &member.branch));
        let menu_pr = pr_menu_target(task_pr);
        let menu_merge = task.members.first().filter(|_| !multi).and_then(|member| {
            super::merge_dialog::merge_target(
                &task.id,
                &member.worktree_id,
                task_pr,
                self.factory_run_owns_member(&task.id, &member.path),
            )
        });
        let coord_focused = multi
            && !self.center_covered()
            && self.focused_coordinator_task().as_deref() == Some(task.id.as_str());
        let coord_missing = multi && self.agent_missing(&task.id, None);
        let coord_fresh = self.restart_is_fresh(&task.id, None);
        let tid_restart = task.id.clone();
        let coord_state = if multi {
            self.task_store
                .get(&task.id)
                .map(|t| worktrees::task_coordinator_dir(&self.data_dir.join("tasks"), &t.slug))
                .map(|dir| self.agent_look(&dir))
                .unwrap_or(crate::conductor::Look::Rest)
        } else {
            crate::conductor::Look::Rest
        };
        let a2a_rows = if multi {
            self.oo_link_rows_for(&task.id)
        } else {
            Vec::new()
        };
        let in_flight = |tenant: Option<&str>| {
            a2a_rows
                .iter()
                .filter(|(_, t, s)| {
                    tenant.is_none_or(|x| x == t) && links::is_in_flight_delegation(t, s)
                })
                .count()
        };
        let a2a_active = in_flight(None);
        let now = self.anim_secs();
        // A factory run belongs to a single-member task.
        let progress = if multi {
            None
        } else {
            crate::workspace::factory_board::chip_progress(&self.factory_task_chips(&task.id))
                .map(|p| (p, self.factory_task_item(&task.id), self.factory_task_limited(&task.id)))
        };

        // A single-repo task is one block: its repo, PR, counts and agent
        // pill go on the task row's second line, not on a repo row of their
        // own under it (which repeated what the task row already said).
        let single = task.members.first().filter(|_| !multi);
        // A stopped agent says STOPPED in full only while its factory run is
        // meant to be working; otherwise a quiet ring.
        let loud_stop = progress.as_ref().is_some_and(|(p, _, _)| {
            matches!(
                p.current,
                Some((_, crate::workspace::factory_board::CurrentTone::Running))
            )
        });
        let single_selected =
            single.is_some_and(|m| selected && self.resolve().is_some_and(|r| r.path == m.path));
        let single_line = single.map(|m| {
            let branch = Some(m.branch.as_str()).filter(|b| !branch_repeats_name(b, &task.name));
            div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .mt(px(2.0))
                // The repo keeps its name and a branch beside it gives way,
                // down to an ellipsis; a very long repo name still stops at
                // two thirds of the line.
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(gpui::relative(0.66))
                        .text_xs()
                        .text_color(hx.tx1)
                        .truncate()
                        .child(m.repo.clone()),
                )
                .when_some(branch, |d, branch| {
                    d.child(
                        div()
                            .min_w_0()
                            .text_size(px(10.0))
                            .font_family(hx.font_mono)
                            .text_color(hx.tx2)
                            .truncate()
                            .child(branch.to_string()),
                    )
                })
                .child(div().flex_1())
                .children(self.member_badges(hx, task, m, loud_stop, cx))
        });

        let name_el: AnyElement =
            if let Some(editor) = renaming.then(|| self.edit_editor()).flatten() {
                self.render_input(hx, editor, cx).into_any_element()
            } else {
                div()
                    .w_full()
                    .min_w_0()
                    .text_sm()
                    .text_color(hx.tx0)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(task.name.clone())
                    .into_any_element()
            };

        let block = div()
            // Unique per task: `("task-row", task.id.len())` gave every task
            // whose id happened to be the same length one shared element
            // identity, and hover state is tracked per identity.
            .id(gpui::SharedString::from(format!("task-block-{}", task.id)))
            .flex()
            .flex_col()
            .mx_1()
            .mb_1()
            .rounded_md()
            // Rows paint their own hover background; without clipping they
            // square off the corners this block just rounded.
            .overflow_hidden()
            // A single-repo task is one row from top to bottom, its factory
            // bar included: the block itself takes the selection and the
            // hover. A coordinator's block is a card of rows that each take
            // their own.
            .when(selected && multi, |d| d.bg(hx.surface))
            .when(single_selected, |d| d.bg(selected_row_bg(hx)))
            .when(task_ending.is_some(), |d| d.opacity(0.55))
            // A task and its repos are one card, so hovering anywhere lifts the
            // whole block one step on the surface ramp. The row under the cursor
            // then takes a second step, which keeps it clear what a click hits —
            // the repo rows are individually selectable.
            .hover({
                let hover_bg = if multi { hx.surface } else { row_hover_bg(hx, single_selected) };
                move |d| d.bg(hover_bg)
            })
            // Rename/Archive/Delete all act on the task, so the menu opens from
            // anywhere in the block, including the repo rows — which previously
            // had no right-click of their own and so looked inert.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let pos = ev.position;
                    ws.menu = Some(CardMenu {
                        id: Some(menu_id.clone()),
                        pr: menu_pr.clone(),
                        merge: menu_merge.clone(),
                        x: pos.x,
                        y: pos.y,
                    });
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id(gpui::SharedString::from(format!("task-row-{}", task.id)))
                    .flex()
                    // A coordinator's avatar and trailing strip sit with the
                    // name (its repo connectors run from there). A single-repo
                    // task's avatar centres on its two lines, name and repo,
                    // with the factory's bar under both.
                    .when(multi, |d| d.items_start())
                    .when(!multi, |d| d.items_center())
                    .gap_2()
                    .px(ui_px(links::ROW_PAD_X))
                    .py_1()
                    .when(progress.is_some(), |d| d.pb_0())
                    .cursor_pointer()
                    .when(coord_focused, |d| d.bg(selected_row_bg(hx)))
                    .when(multi, |d| {
                        let hover_bg = row_hover_bg(hx, coord_focused);
                        d.hover(move |d| d.bg(hover_bg))
                    })
                    .when(multi, |d| {
                        d.tooltip(tip(
                            "Coordinator: plans the task and delegates to each repo's agent",
                        ))
                    })
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.select(
                            Selection::Task {
                                task_id: tid_click.clone(),
                                member_id: None,
                            },
                            window,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .id(gpui::SharedString::from(format!("task-avatar-{}", task.id)))
                            .relative()
                            .role(gpui::Role::Button)
                            .aria_label("Change avatar")
                            .cursor_pointer()
                            .tooltip(tip("Change avatar"))
                            .on_click({
                                let task_id = task.id.clone();
                                let initials = task.initials.clone();
                                cx.listener(move |ws, _, window, cx| {
                                    cx.stop_propagation();
                                    ws.begin_edit(EditKind::Avatar(task_id.clone()), &initials, "AB", window, cx);
                                })
                            })
                            .size(ui_px(links::AVATAR))
                            // Without flex_none the 22px box is a shrinkable
                            // flex item: a long task name squeezed it narrower
                            // than its height, so the initials sat left of
                            // centre in a box that was no longer square.
                            .flex_none()
                            .rounded_md()
                            .bg(rgb(color))
                            .flex()
                            .items_center()
                            .justify_center()
                            // Collapse the line box onto the glyphs. A default
                            // line height pads asymmetrically around the
                            // baseline (ascent > cap height, descent unused by
                            // all-caps initials), which reads as the text
                            // riding high inside the swatch.
                            .line_height(ui_px(links::AVATAR))
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .child(task.initials.clone())
                            .when(avatar_open, |d| {
                                d.child(
                                    // Beside the tile, not under it: near the
                                    // window's bottom the popover slides up to
                                    // fit, and below the tile it then covered it.
                                    div().absolute().top_0().left_full().ml_2().child(gpui::deferred(
                                        gpui::anchored()
                                            .anchor(gpui::Anchor::TopLeft)
                                            .snap_to_window()
                                            .child(self.render_avatar_popover(hx, task, cx)),
                                    )),
                                )
                            }),
                    )
                    // Name over branch in one column, so the branch starts at
                    // the name's first letter without hand-tuned padding that
                    // would drift if the avatar ever resized.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(match &progress {
                                Some((p, item, limited)) => div()
                                    .flex()
                                    .items_baseline()
                                    .gap_1p5()
                                    .child(div().flex_1().min_w_0().child(name_el))
                                    .child(stage_count(hx, &task.id, p, *item, *limited))
                                    .into_any_element(),
                                None => name_el,
                            })
                            .when_some(
                                task_branch(task)
                                    .filter(|_| multi)
                                    .filter(|branch| !branch_repeats_name(branch, &task.name)),
                                |d, branch| {
                                    d.child(
                                        div()
                                            .text_size(px(10.0))
                                            .font_family(hx.font_mono)
                                            .text_color(hx.tx2)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(branch.to_string()),
                                    )
                                },
                            )
                            .children(single_line),
                    )
                    .children({
                        let coord_key = a2a_broker::coordinator_pane_key(&task.id);
                        multi
                            .then(|| {
                                self.remote_dot(
                                    hx,
                                    format!("remote-dot-coord-{}", task.id),
                                    &coord_key,
                                )
                            })
                            .flatten()
                    })
                    // Trailing items in one strip the avatar's height, so they
                    // centre on the name line (the row is top-aligned for the
                    // two-line name/branch). Same 10px mono and the same order
                    // as a repo row — counts, then the pill — so `~N` here
                    // lines up over the repos' `~N` below. Only a coordinator
                    // has any: an empty strip still cost the name a gap.
                    .when(multi, |d| d.child(
                        div()
                            .flex_none()
                            .h(ui_px(links::AVATAR))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(10.0))
                            .font_family(hx.font_mono)
                            .when(multi && task_ending.is_none() && a2a_active > 0, |d| {
                                d.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(hx.amber)
                                        .text_color(hx.amber)
                                        .child(format!("{a2a_active} asking")),
                                )
                            })
                            .when(multi, |d| d.children(git_counts(hx, 0, 0, task.dirty)))
                            .when(multi && task_ending.is_none(), |d| {
                                if coord_missing {
                                    d.child(restart_pill(
                                        hx,
                                        coord_fresh,
                                        false,
                                        tid_restart.clone(),
                                        None,
                                        cx,
                                    ))
                                } else {
                                    d.children(agent_pill_opt(hx, coord_state, now))
                                }
                            }),
                    )),
            );
        // Multi-project tasks draw live connectors in the gutter (see
        // `links`); a single-member task keeps the plain rule. Either way the
        // line runs down the avatar's centre, and the rows span the tile so a
        // highlight meets both of its edges, as the task row's own does.
        // Under the name and repo lines, from where their text starts.
        let block = block.children(progress.as_ref().map(|(p, _, _)| {
            div()
                .pl(ui_px(links::ROW_PAD_X + links::AVATAR + 8.0))
                .pr(ui_px(links::ROW_PAD_X))
                .pb_1()
                .child(stage_bar(hx, p))
        }));
        if !multi {
            return block;
        }
        let mut members = div().relative().flex().flex_col();
        let mut visuals: Vec<links::LinkVisual> = Vec::new();
        for m in task.members.iter() {
            let tid = task.id.clone();
            let mid = m.worktree_id.clone();
            // The task row is the coordinator; a repo row lights only when
            // it is the one picked.
            let mem_selected = !self.center_covered()
                && matches!(
                    &self.selection,
                    Selection::Task { task_id: t, member_id: Some(id) }
                        if t == &task.id && id == &m.worktree_id
                );
            visuals.push(links::link_visual(
                in_flight(Some(&m.worktree_id)) > 0,
                &self.a2a_links.events_for(&task.id, &m.worktree_id),
                now,
            ));
            let label = m.repo.clone();
            let pr = self.worktree_pull_request(&m.worktree_id, &m.branch);
            let pr_for_menu = pr_menu_target(pr);
            let merge_for_menu = super::merge_dialog::merge_target(
                &task.id,
                &m.worktree_id,
                pr,
                self.factory_run_owns_member(&task.id, &m.path),
            );
            let member_menu_id = tid.clone();
            members = members.child(
                div()
                    .id(gpui::SharedString::from(format!(
                        "task-mem-{}-{}",
                        task.id, m.worktree_id
                    )))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(ui_px(links::ROW_PAD_X))
                    // Fixed height with connectors, so their geometry is known
                    // without measuring the layout. Otherwise the task row's
                    // own `py_1`: the tile's text then has the same air above
                    // the avatar as below the last row, and the branch line
                    // isn't crowded onto the row under it.
                    .py_0p5()
                    .h(ui_px(links::ROW_H))
                    .rounded_md()
                    // The whole block is already `surface` while its task is
                    // selected, so a `surface` fill here was invisible. The
                    // accent wash every selected sidebar row uses shows on it.
                    .when(mem_selected, |d| d.bg(selected_row_bg(hx)))
                    .cursor_pointer()
                    // The second step of the hover: the block is already lifted
                    // to `surface`, so this marks which row a click would take.
                    .hover({
                        let hover_bg = row_hover_bg(hx, mem_selected);
                        move |d| d.bg(hover_bg)
                    })
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.select(
                            Selection::Task {
                                task_id: tid.clone(),
                                member_id: Some(mid.clone()),
                            },
                            window,
                            cx,
                        );
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |ws, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            ws.menu = Some(CardMenu {
                                id: Some(member_menu_id.clone()),
                                pr: pr_for_menu.clone(),
                                merge: merge_for_menu.clone(),
                                x: ev.position.x,
                                y: ev.position.y,
                            });
                            cx.notify();
                        }),
                    )
                    // The avatar's column, where the guide line runs: the label
                    // after it starts where the task title does.
                    .child(div().flex_none().w(ui_px(links::AVATAR)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(hx.tx1)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(label),
                    )
                    // Only a repo that has drifted off the task's branch shows
                    // one: the branch is a task-level fact, printed once under
                    // the task name, and repeating it on every row is what left
                    // no room for the pill.
                    .when_some(member_branch(task, m), |d, branch| {
                        d.child(
                            div()
                                .min_w_0()
                                .text_size(px(10.0))
                                .font_family(hx.font_mono)
                                .text_color(hx.tx2)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(branch.to_string()),
                        )
                    })
                    .children(self.member_badges(hx, task, m, false, cx)),
            );
        }
        // After the rows, so a row's highlight doesn't paint over its line.
        members = members.children(link_connectors(hx, &visuals));
        block.child(members)
    }

    /// What a task repo's row ends with, on a multi-repo task's repo row or
    /// a single-repo task's own second line: the remote dot, the PR and its
    /// risk, the git counts, and the agent's pill (STOPPED in full when
    /// `loud_stop`, else a quiet ring that restarts it the same).
    fn member_badges(
        &self,
        hx: &HarnessTheme,
        task: &crate::data::TaskView,
        m: &crate::data::TaskMemberView,
        loud_stop: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let now = self.anim_secs();
        let pr = self.worktree_pull_request(&m.worktree_id, &m.branch);
        let agent = self.agent_look(&m.path);
        let mut out: Vec<AnyElement> = Vec::new();
        out.extend(
            self.remote_dot(
                hx,
                format!("remote-dot-member-{}-{}", task.id, m.worktree_id),
                &worktree_pane_key(Some(&task.id), &m.worktree_id),
            )
            .map(IntoElement::into_any_element),
        );
        out.extend(pr.map(|pr| pr_badge(hx, pr).into_any_element()));
        // What is new on the PR: reviews, failed CI, a conflict.
        out.extend(self.pr_news_chip(hx, &task.id, &m.worktree_id, cx));
        // An agent asks for a helper here (`oo spawn`): the approval card.
        out.extend(self.spawn_request_chip(hx, &task.id, &m.worktree_id, cx));
        // The factory rated the PR's change high: said beside it.
        out.extend(
            pr.and_then(|pr| self.factory_tile_risk(&task.id, pr.number))
                .map(|word| sidebar_chip(hx, hx.amber).child(word).into_any_element()),
        );
        out.extend(git_counts(hx, m.ahead, m.behind, m.dirty).map(IntoElement::into_any_element));
        // No pill at rest adds no child: an empty one still took a gap, which
        // left the badges a gap short of the tile's right padding.
        out.extend(match self.ending.get(&task.id).copied() {
            Some(kind) => Some(busy_pill(hx, kind.doing_label(), now).into_any_element()),
            None if self.agent_missing(&task.id, Some(&m.worktree_id)) => Some(
                restart_pill(
                    hx,
                    self.restart_is_fresh(&task.id, Some(&m.worktree_id)),
                    loud_stop,
                    task.id.clone(),
                    Some(m.worktree_id.clone()),
                    cx,
                )
                .into_any_element(),
            ),
            None => agent_pill_opt(hx, agent, now),
        });
        out
    }

    /// The task avatar's editor, under its tile: the initials (Enter keeps
    /// them, escape leaves them), the palette (a pick applies at once), and
    /// Reset, back to the ones the task's name gives. A press outside keeps
    /// what was typed and closes it.
    fn render_avatar_popover(
        &self,
        hx: &HarnessTheme,
        task: &crate::data::TaskView,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(hx.tx2)
                .child(text)
        };
        let mut swatches = div().flex().gap_1();
        for ix in 0..SWATCHES.len() as u8 {
            let task_id = task.id.clone();
            let current = ix == task.color % SWATCHES.len() as u8;
            let edge = hx.tx0;
            swatches = swatches.child(
                div()
                    .id(gpui::SharedString::from(format!("avatar-swatch-{ix}")))
                    .role(gpui::Role::Button)
                    .aria_label(format!("Colour {}", ix + 1))
                    .aria_selected(current)
                    .size(px(20.0))
                    .flex_none()
                    .rounded_md()
                    .bg(rgb(SWATCHES[ix as usize]))
                    .border_2()
                    .border_color(if current { edge } else { gpui::transparent_black().into() })
                    .cursor_pointer()
                    .hover(move |d| d.border_color(edge))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.set_task_avatar(&task_id, |a| a.color = ix);
                        ws.refresh(window, cx);
                    })),
            );
        }
        let reset_id = task.id.clone();
        let reset = div()
            .id("avatar-reset")
            .role(gpui::Role::Button)
            .aria_label("Reset avatar")
            .text_xs()
            .text_color(hx.tx1)
            .cursor_pointer()
            .hover(|d| d.text_color(hx.tx0))
            .tooltip(tip("Back to the initials and colour the task's name gives"))
            .on_click(cx.listener(move |ws, _, window, cx| {
                cx.stop_propagation();
                ws.reset_task_avatar(&reset_id);
                ws.edit = None;
                ws.refresh(window, cx);
            }))
            .child("Reset");
        div()
            .id("avatar-popover")
            .w(px(204.0))
            .p_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|ws, _, window, cx| {
                if matches!(ws.edit_kind(), Some(EditKind::Avatar(_))) {
                    ws.commit_edit(window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(label("Initials"))
                    .child(reset),
            )
            .children(self.edit_editor().map(|editor| self.render_input(hx, editor, cx)))
            .child(label("Colour"))
            .child(swatches)
    }

    /// Change task `task_id`'s avatar with `change`, on every repo it has
    /// (the task shows its repos' avatar), and keep it.
    pub(crate) fn set_task_avatar(&mut self, task_id: &str, change: impl Fn(&mut worktrees::Avatar)) {
        let Some(task) = self.task_store.get(task_id) else {
            return;
        };
        for m in &task.members {
            if let Some(mut avatar) = self.manager.registry.get(&m.worktree_id).map(|e| e.avatar.clone()) {
                change(&mut avatar);
                let _ = self.manager.registry.set_avatar(&m.worktree_id, avatar);
            }
        }
        let _ = self.manager.registry.save();
    }

    /// Task `task_id`'s avatar back to the one its repos were made with.
    fn reset_task_avatar(&mut self, task_id: &str) {
        let Some(task) = self.task_store.get(task_id) else {
            return;
        };
        for m in &task.members {
            if let Some(slug) = self.manager.registry.get(&m.worktree_id).map(|e| e.task_slug.clone()) {
                let _ = self.manager.registry.set_avatar(&m.worktree_id, worktrees::Avatar::from_slug(&slug));
            }
        }
        let _ = self.manager.registry.save();
    }

    /// The chrome around an inline edit's `Editor`. The wrapper carries the
    /// `HarnessInput` key context (so escape→`menu::Cancel` outranks the
    /// editor's clear-selection escape) and the confirm/cancel action handlers;
    /// the editor itself owns caret, selection, and clipboard.
    pub(crate) fn render_input(
        &self,
        hx: &HarnessTheme,
        editor: Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .key_context("HarnessInput")
            .on_action(cx.listener(Self::confirm_edit))
            .on_action(cx.listener(Self::cancel_edit))
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .h(px(22.0))
            .px_1p5()
            .rounded_md()
            .bg(hx.bg0)
            .border_1()
            .border_color(hx.accent)
            .text_sm()
            .text_color(hx.tx0)
            .child(editor)
    }

    pub(crate) fn render_context_menu(
        &self,
        hx: &HarnessTheme,
        menu: &CardMenu,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A multi-project task opened from one of its PROJECTS rows still
        // archives/deletes as a whole; say so rather than imply one worktree.
        let whole_task = menu
            .id
            .as_deref()
            .and_then(|id| self.task_store.get(id))
            .is_some_and(|t| t.members.len() > 1);
        let (archive_label, delete_label) = if whole_task {
            ("Archive task", "Delete task…")
        } else {
            ("Archive", "Delete…")
        };

        div()
            .absolute()
            .left(menu.x)
            .top(menu.y)
            .min_w(px(190.0))
            .p(px(4.0))
            .rounded_md()
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .flex()
            .flex_col()
            .gap_1()
            // Swallow mouse-DOWN inside the menu. The dismiss backdrop listens
            // on mouse-down, and a click is down-then-up: without this the
            // backdrop closed the menu on the way down and the item's on_click
            // never fired on the way up. That is why ＋ → Editor did nothing.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
            )
            .when_some(menu.pr.clone(), |d, (number, url)| {
                d.child(self.menu_item(
                    hx,
                    &format!("Open pull request #{number}"),
                    false,
                    cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.menu = None;
                        cx.open_url(&url);
                        cx.notify();
                    }),
                ))
            })
            // Under Open: a task's open or draft PR only (`merge_target`).
            .when_some(menu.merge.clone(), |d, target| {
                let number = target.number;
                d.child(self.menu_item(
                    hx,
                    &format!("Merge pull request #{number}…"),
                    false,
                    cx.listener(move |ws, _, _, cx| {
                        cx.stop_propagation();
                        ws.menu = None;
                        ws.open_merge_dialog(target.clone(), cx);
                    }),
                ))
            })
            // What the task's (or a plain worktree's) agents said to each
            // other (`oo`), by the scope they act for.
            .when_some(
                menu.id.as_deref().and_then(|id| {
                    if self.task_store.get(id).is_some() {
                        Some(id.to_string())
                    } else {
                        self.plain_worktree(id)
                            .map(|e| crate::workspace::plain_scope::worktree_scope_id(&e.id))
                    }
                }),
                |d, task_id| {
                    d.child(self.menu_item(
                        hx,
                        "Agent activity",
                        false,
                        cx.listener(move |ws, _, _, cx| {
                            cx.stop_propagation();
                            ws.menu = None;
                            ws.open_agent_activity(&task_id, cx);
                        }),
                    ))
                },
            )
            .when_some(menu.id.clone(), |d, rename_id| {
                let archive_id = rename_id.clone();
                let del_id = rename_id.clone();
                d.child(self.menu_item(
                    hx,
                    "Rename",
                    false,
                    cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        let name = ws
                            .task_store
                            .get(&rename_id)
                            .map(|t| t.name.clone())
                            .or_else(|| ws.manager.registry.get(&rename_id).map(|e| e.name.clone()))
                            .unwrap_or_default();
                        if ws.task_store.get(&rename_id).is_some() {
                            ws.select(
                                Selection::Task {
                                    task_id: rename_id.clone(),
                                    member_id: None,
                                },
                                window,
                                cx,
                            );
                        } else {
                            ws.select(Selection::Worktree(rename_id.clone()), window, cx);
                        }
                        ws.begin_edit(
                            EditKind::Rename(rename_id.clone()),
                            &name,
                            "name…",
                            window,
                            cx,
                        );
                    }),
                ))
                .child(self.menu_item(
                    hx,
                    archive_label,
                    false,
                    cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.request_end(
                            archive_id.clone(),
                            crate::workspace::lifecycle::EndKind::Archive,
                            window,
                            cx,
                        );
                    }),
                ))
                .child(self.menu_item(
                    hx,
                    delete_label,
                    true,
                    cx.listener(move |ws, _, window, cx| {
                        cx.stop_propagation();
                        ws.request_end(
                            del_id.clone(),
                            crate::workspace::lifecycle::EndKind::Delete,
                            window,
                            cx,
                        );
                    }),
                ))
            })
    }

    pub(crate) fn worktree_pull_request(
        &self,
        worktree_id: &str,
        branch: &str,
    ) -> Option<&forge::PrInfo> {
        let worktree = self.manager.registry.get(worktree_id)?;
        self.branch_status(&worktree.repo_root, branch)?.pr.as_ref()
    }

    pub(crate) fn menu_item(
        &self,
        hx: &HarnessTheme,
        label: &str,
        danger: bool,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            // Key on the label itself, not its length — "Rename" and "Delete"
            // are both 6 chars, and GPUI needs unique sibling ElementIds for
            // click hit-testing. With a collision, Delete's on_click never fires.
            .id(gpui::SharedString::from(format!("menu-item-{label}")))
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .whitespace_nowrap()
            .text_color(if danger { hx.red } else { hx.tx1 })
            .cursor_pointer()
            .hover(|d| {
                d.bg(hx.surface_hover)
                    .text_color(if danger { hx.red } else { hx.tx0 })
            })
            .on_click(handler)
            .child(label.to_string())
    }
}

/// The sidebar entry that opens the archived tasks and plain worktrees,
/// named so it can't be mistaken for the ARCHIVED PROJECTS section.
fn archived_entry_label(n: usize) -> String {
    format!("Archived tasks & worktrees ({n})")
}

fn pr_menu_target(pr: Option<&forge::PrInfo>) -> Option<(u64, String)> {
    let pr = pr?;
    Some((pr.number, pr.url.clone()?))
}

fn pr_badge(hx: &HarnessTheme, pr: &forge::PrInfo) -> impl IntoElement {
    use forge::PrState;
    let (state, color) = match pr.state {
        PrState::Open => ("Open", hx.accent),
        PrState::Draft => ("Draft", hx.tx1),
        PrState::Merged => ("Merged", hx.green),
        PrState::Closed => ("Closed", hx.tx1),
    };
    let label = format!("#{number}", number = pr.number);
    linked_sidebar_chip(
        hx,
        color,
        "sidebar-pr",
        format!("{state} PR {label} · {}", pr.title),
        pr.url.clone(),
    )
    .gap(px(4.0))
    .child(
        svg()
            .path("icons/github.svg")
            .size(px(11.0))
            .flex_none()
            .text_color(color),
    )
    .child(label)
}

fn ci_badge(hx: &HarnessTheme, status: &BranchStatus, t: f32) -> Option<impl IntoElement> {
    let summary = ci_summary(&status.checks)?;
    let (color, label, state) = match summary {
        CheckStatus::Running => (hx.amber, "CI Running", "Checks in progress"),
        CheckStatus::Pass => (hx.green, "CI", "Checks passed"),
        CheckStatus::Fail => (hx.red, "CI", "Checks failed"),
        CheckStatus::Skipped => return None,
    };
    let url = status
        .pr
        .as_ref()
        .and_then(|pr| pr.url.as_deref())
        .map(|url| format!("{}/checks", url.trim_end_matches('/')));
    let tooltip = if url.is_some() {
        format!("{state} · Open checks")
    } else {
        state.to_owned()
    };
    Some(
        linked_sidebar_chip(hx, color, "sidebar-ci", tooltip, url)
            .gap(px(4.0))
            .child(
                div()
                    .flex_none()
                    .size(px(5.0))
                    .rounded_full()
                    .bg(color)
                    .when(summary == CheckStatus::Running, |dot| {
                        dot.opacity(dot_blink_opacity(t))
                    }),
            )
            .child(label),
    )
}

fn linked_sidebar_chip(
    hx: &HarnessTheme,
    color: Rgba,
    id: &'static str,
    tooltip: String,
    url: Option<String>,
) -> gpui::Stateful<gpui::Div> {
    sidebar_chip(hx, color)
        .id(id)
        .tooltip(tip(tooltip))
        .when_some(url, |d, url| {
            d.cursor_pointer()
                .hover(move |d| d.bg(tint(color, 0.25)))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
        })
}

/// The colour of a factory run's place: its current stage's state
/// (accent running, amber waiting, red failed), else the visited green.
fn progress_color(hx: &HarnessTheme, p: &crate::workspace::factory_board::ChipProgress) -> gpui::Rgba {
    use crate::workspace::factory_board::CurrentTone;
    match p.current.as_ref().map(|(_, tone)| tone) {
        Some(CurrentTone::Running) => hx.accent,
        Some(CurrentTone::Waiting) => hx.amber,
        Some(CurrentTone::Failed) => hx.red,
        None => hx.green,
    }
}

/// A factory run's place on its task row's name line: `5/13` (`2/4 · 6/13`
/// on an item of a split idea), in its state's colour; the stage and its
/// state on hover.
fn stage_count(
    hx: &HarnessTheme,
    task_id: &str,
    p: &crate::workspace::factory_board::ChipProgress,
    item: Option<(u32, u32)>,
    limited: bool,
) -> gpui::Stateful<gpui::Div> {
    let count = match item {
        Some((k, of)) => format!("{k}/{of} · {}/{}", p.at, p.of),
        None => format!("{}/{}", p.at, p.of),
    };
    let about = stage_count_about(p, item, limited);
    div()
        .id(gpui::SharedString::from(format!("task-stage-count-{task_id}")))
        .flex_none()
        .text_size(px(10.0))
        .font_family(hx.font_mono)
        .text_color(progress_color(hx, p))
        .tooltip(tip(about))
        .child(count)
}

/// The count's tooltip: the current stage and its state, where it is, and
/// the item of a split idea. A run waiting out its agent's usage limit
/// (`limited`) waits on no one.
fn stage_count_about(
    p: &crate::workspace::factory_board::ChipProgress,
    item: Option<(u32, u32)>,
    limited: bool,
) -> String {
    use crate::workspace::factory_board::CurrentTone;
    let mut about = match &p.current {
        Some((stage, CurrentTone::Running)) => format!("{stage}: running"),
        Some((stage, CurrentTone::Waiting)) if limited => {
            format!("{stage}: waiting for the agent's usage limit to reset")
        }
        Some((stage, CurrentTone::Waiting)) => format!("{stage}: waiting for you"),
        Some((stage, CurrentTone::Failed)) => format!("{stage}: failed"),
        None => "Between stages".to_string(),
    };
    about.push_str(&format!(" (stage {} of {})", p.at, p.of));
    if let Some((k, of)) = item {
        about.push_str(&format!(", item {k} of {of}"));
    }
    about
}

/// A factory run's progress as a thin bar under its task row's branch, in
/// its state's colour, filled to the current stage.
fn stage_bar(hx: &HarnessTheme, p: &crate::workspace::factory_board::ChipProgress) -> impl IntoElement {
    let filled = if p.of == 0 { 0.0 } else { p.at as f32 / p.of as f32 };
    div()
        .mt(px(3.0))
        .h(px(3.0))
        .w_full()
        .rounded(px(2.0))
        .bg(hx.border2)
        .overflow_hidden()
        .child(div().h_full().w(gpui::relative(filled)).bg(progress_color(hx, p)))
}

const ID_TOGGLE: &str = "repo-toggle";
const ID_MORE: &str = "repo-more";
const ID_MAIN: &str = "main-entry";
const ID_NEW_WT: &str = "repo-new-worktree";

/// Every prefix a project row keys an element id under, named rather than
/// spelled inline at the call sites so the uniqueness test below covers the
/// same set `render_repo_group` and `render_main_entry` actually render.
#[cfg(test)]
const REPO_ID_PREFIXES: [&str; 4] = [ID_TOGGLE, ID_MORE, ID_MAIN, ID_NEW_WT];

/// A length given in px at the default 16px rem, scaled with the UI font
/// size (Settings ⌘± changes the rem), so the fixed-height rows and the
/// connectors drawn against them grow with the text they hold.
/// STOPPED pill for a task agent that should be running but is not; a click
/// restarts it (continuing its conversation first, fresh if that already
/// failed). Stops propagation so the row's own click does not also fire.
fn restart_pill(
    hx: &HarnessTheme,
    fresh: bool,
    loud: bool,
    task_id: String,
    member_id: Option<String>,
    cx: &mut Context<HarnessWorkspace>,
) -> gpui::Stateful<gpui::Div> {
    let tip_text = if fresh {
        "Agent not running and could not continue — click to start it fresh"
    } else {
        "Agent not running — click to restart it where it left off"
    };
    let hover_bg = tint(hx.accent, 0.16);
    let hover_fg = hx.accent;
    let pill = if loud {
        crate::workspace::render::stopped_pill(hx)
    } else {
        crate::workspace::render::stopped_ring(hx)
    };
    pill.id(gpui::SharedString::from(format!(
            "restart-{task_id}-{}",
            member_id.as_deref().unwrap_or("coordinator")
        )))
        .role(gpui::Role::Button)
        .aria_label(tip_text)
        .cursor_pointer()
        .hover(move |d| d.bg(hover_bg).text_color(hover_fg))
        .tooltip(tip(tip_text))
        .on_click(cx.listener(move |ws, _, window, cx| {
            cx.stop_propagation();
            ws.restart_task_agent(task_id.clone(), member_id.clone(), window, cx);
        }))
}

fn ui_px(v: f32) -> gpui::Rems {
    gpui::rems(v / 16.0)
}

/// The coordinator → repo connectors for one task block, as absolutely
/// positioned children of its (relative) members column: a grey spine and an
/// elbow per row, then a coloured overlay along the path to every row whose
/// link is doing something, and the travelling dot.
fn link_connectors(hx: &HarnessTheme, visuals: &[links::LinkVisual]) -> Vec<AnyElement> {
    use links::{ELBOW_END_X, LinkEventKind, LinkVisual, ROW_H, SPINE_X};
    let mid = |i: usize| i as f32 * ROW_H + ROW_H / 2.0;
    let spine = |to: f32, color: gpui::Rgba| {
        div()
            .absolute()
            .left(ui_px(SPINE_X))
            .top(px(0.0))
            .w(px(1.0))
            .h(ui_px(to))
            .bg(color)
            .into_any_element()
    };
    let elbow = |i: usize, color: gpui::Rgba| {
        div()
            .absolute()
            .left(ui_px(SPINE_X))
            .top(ui_px(mid(i)))
            .w(ui_px(ELBOW_END_X - SPINE_X))
            .h(px(1.0))
            .bg(color)
            .into_any_element()
    };
    let Some(last) = visuals.len().checked_sub(1) else {
        return Vec::new();
    };
    let mut out = vec![spine(mid(last) + 1.0, hx.border)];
    out.extend((0..visuals.len()).map(|i| elbow(i, hx.border)));
    let up_color = |ok: bool| if ok { hx.green } else { hx.red };
    for (i, v) in visuals.iter().enumerate() {
        let (color, alpha) = match *v {
            LinkVisual::Idle => continue,
            LinkVisual::Active { pulse } => (hx.amber, 0.35 + 0.5 * pulse),
            LinkVisual::Travel {
                kind: LinkEventKind::Down,
                ..
            } => (hx.amber, 0.7),
            LinkVisual::Travel {
                kind: LinkEventKind::Up { ok },
                ..
            } => (up_color(ok), 0.7),
            LinkVisual::Flash { ok, fade } => (up_color(ok), fade.clamp(0.0, 1.0)),
        };
        let c = tint(color, alpha);
        out.push(spine(mid(i) + 1.0, c));
        out.push(elbow(i, c));
        if let LinkVisual::Travel { kind, progress } = *v {
            let (x, y) = links::dot_position(i, progress, kind);
            let dot = match kind {
                LinkEventKind::Down => hx.amber,
                LinkEventKind::Up { ok } => up_color(ok),
            };
            out.push(
                div()
                    .absolute()
                    .left(ui_px(x + 0.5 - 2.5))
                    .top(ui_px(y + 0.5 - 2.5))
                    .size(ui_px(5.0))
                    .rounded_full()
                    .bg(dot)
                    .into_any_element(),
            );
        }
    }
    out
}

/// The element id for one control in a project's row, keyed on the project
/// name — never on its length.
///
/// GPUI tracks hover, press and click state per element id, so
/// `("repo-toggle", repo.name.len())` gave two projects whose names were the
/// same length one shared identity. Sharing an identity shares one
/// `pending_mouse_down`, and on mouse-up the *first* of the pair painted clears
/// it (its own hitbox isn't under the cursor) before the row you actually
/// clicked can fire — so the later project was simply dead. `task-block-`
/// documents the same trap for tasks, which is where it was fixed once already.
fn repo_element_id(prefix: &str, repo_name: &str) -> gpui::SharedString {
    gpui::SharedString::from(format!("{prefix}-{repo_name}"))
}

/// The branch shown under a task's name.
///
/// A task's members are all created on one `feat/<slug>` branch, so the branch
/// is a property of the task rather than of each repo in it. Printing it once,
/// under the name, says that — and it is what leaves the repo rows narrow
/// enough for their status pill to stay inside the sidebar. The home member is
/// the reference because it is the task's own checkout.
fn task_branch(task: &crate::data::TaskView) -> Option<&str> {
    task.members
        .iter()
        .find(|m| m.is_home)
        .or_else(|| task.members.first())
        .map(|m| m.branch.as_str())
}

/// The most characters a task avatar shows.
pub(crate) const AVATAR_CHARS: usize = 2;

/// The initials typed for an avatar as its tile shows them: trimmed, upper
/// case, at most two characters (an emoji is one). `None` for nothing typed,
/// which keeps the ones it had.
pub(crate) fn avatar_initials(text: &str) -> Option<String> {
    // Upper case first: it can make one character several (`ß` is `SS`).
    let initials: String = text
        .to_uppercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(AVATAR_CHARS)
        .collect();
    (!initials.is_empty()).then_some(initials)
}

/// Whether `branch` only repeats task `name`: it is the name, or its last
/// part is the name's slug, as a new task names its branch (`POS-3797` on
/// `feat/pos-3797`). A branch picked by hand still shows.
fn branch_repeats_name(branch: &str, name: &str) -> bool {
    let last = branch.rsplit('/').next().unwrap_or(branch);
    branch == name || last.eq_ignore_ascii_case(&worktrees::task_name_slug(name))
}

/// The branch to show on one repo row: `None` when it is the task's own.
///
/// A member can be moved to some other branch after the task is created, and
/// that divergence is worth seeing; agreeing with the task is not.
fn member_branch<'a>(
    task: &'a crate::data::TaskView,
    member: &'a crate::data::TaskMemberView,
) -> Option<&'a str> {
    let branch = member.branch.as_str();
    (task_branch(task) != Some(branch)).then_some(branch)
}

/// A bar sparkline for the resource band. Each sample is a thin vertical bar,
/// its height the value relative to the visible window's own peak — so the
/// shape reads even as the absolute scale (a few % vs. a whole core) shifts.
/// A floor of 1px keeps a baseline visible when everything is near zero.
fn sparkline(values: &[f32], color: gpui::Rgba) -> impl IntoElement {
    const H: f32 = 13.0;
    const BAR_W: f32 = 2.0;
    const MAX_BARS: usize = 48;

    let start = values.len().saturating_sub(MAX_BARS);
    let visible = &values[start..];
    let peak = visible
        .iter()
        .copied()
        .fold(0.0_f32, f32::max)
        .max(f32::EPSILON);

    let mut row = div()
        .flex()
        .flex_row()
        .items_end()
        .flex_none()
        .h(px(H))
        .gap(px(1.0));
    for &v in visible {
        let ratio = (v / peak).clamp(0.0, 1.0);
        let bar_h = (ratio * H).max(1.0);
        row = row.child(div().w(px(BAR_W)).h(px(bar_h)).rounded_sm().bg(color));
    }
    row
}

/// One row of the resource band's hover breakdown.
#[derive(Clone)]
struct ResourceRow {
    label: String,
    cpu: String,
    mem: String,
    /// The shared "App (base)" row is dimmed — it isn't a worktree.
    muted: bool,
}

/// The hover popover listing per-worktree usage plus the base-app row.
struct ResourceTooltip {
    rows: Vec<ResourceRow>,
}

impl Render for ResourceTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hx = theme(cx);
        let mut col = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .min_w(px(190.0))
            .bg(hx.surface2)
            .border_1()
            .border_color(hx.border2)
            .rounded_md()
            .shadow_lg();

        if self.rows.is_empty() {
            return col.child(div().text_xs().text_color(hx.tx2).child("Measuring usage…"));
        }

        for r in &self.rows {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(if r.muted { hx.tx2 } else { hx.tx0 })
                            .child(r.label.clone()),
                    )
                    .child(
                        div()
                            .w(px(40.0))
                            .flex_none()
                            .text_xs()
                            .text_color(hx.tx1)
                            .child(r.cpu.clone()),
                    )
                    .child(
                        div()
                            .w(px(56.0))
                            .flex_none()
                            .text_xs()
                            .text_color(hx.tx1)
                            .child(r.mem.clone()),
                    ),
            );
        }
        col
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_two_archived_lists_are_named_apart() {
        use super::{SidebarSection, archived_entry_label};
        assert_eq!(archived_entry_label(14), "Archived tasks & worktrees (14)");
        assert_eq!(SidebarSection::Archived.title(), "ARCHIVED PROJECTS");
        // The label stays the saved collapse key, so nobody's choice resets.
        assert_eq!(SidebarSection::Archived.label(), "ARCHIVED");
        assert_eq!(SidebarSection::Projects.title(), "PROJECTS");
    }

    #[test]
    fn a_usage_limit_wait_is_not_waiting_for_you() {
        use crate::workspace::factory_board::{ChipProgress, CurrentTone};
        let waiting = ChipProgress { at: 5, of: 13, current: Some(("implement".into(), CurrentTone::Waiting)) };
        assert_eq!(stage_count_about(&waiting, None, false), "implement: waiting for you (stage 5 of 13)");
        assert_eq!(
            stage_count_about(&waiting, Some((2, 4)), true),
            "implement: waiting for the agent's usage limit to reset (stage 5 of 13), item 2 of 4"
        );
        let running = ChipProgress { at: 2, of: 6, current: Some(("spec".into(), CurrentTone::Running)) };
        assert_eq!(stage_count_about(&running, None, true), "spec: running (stage 2 of 6)");
    }
    use super::*;

    #[test]
    fn factory_entry_label_names_the_entry_in_the_plural() {
        assert_eq!(factory_entry_label(0, ""), "Factories");
        assert_eq!(factory_entry_label(0, "1 running"), "Factories, 1 running");
        assert_eq!(factory_entry_label(2, ""), "Factories, 2 need you");
        assert_eq!(
            factory_entry_label(1, "1 running"),
            "Factories, 1 need you, 1 running"
        );
    }

    #[test]
    fn avatar_initials_are_two_characters_in_upper_case() {
        assert_eq!(avatar_initials(" pos "), Some("PO".into()));
        assert_eq!(avatar_initials("a b"), Some("AB".into()));
        assert_eq!(avatar_initials("🚀"), Some("🚀".into()));
        assert_eq!(avatar_initials("x"), Some("X".into()));
        assert_eq!(avatar_initials("   "), None);
        // Upper case that grows a character still gives two.
        assert_eq!(avatar_initials("ßa"), Some("SS".into()));
    }

    #[test]
    fn a_branch_named_after_its_task_is_not_shown_again() {
        // As a new task names its branch.
        assert!(branch_repeats_name("feat/pos-3797", "POS-3797"));
        assert!(branch_repeats_name("feat/editor-check", "editor-check"));
        assert!(branch_repeats_name("fix login", "fix login"));
        // Picked by hand, or moved since: still worth seeing.
        assert!(!branch_repeats_name("feat/pos-3797-retry", "POS-3797"));
        assert!(!branch_repeats_name("main", "POS-3797"));
        assert!(!branch_repeats_name("omar/other-work", "POS-3797"));
    }

    #[test]
    fn tasks_cap_only_applies_while_projects_is_open() {
        assert_eq!(tasks_max_share(false), Some(TASKS_MAX_SHARE));
        assert_eq!(tasks_max_share(true), None);
    }
    use crate::data::{TaskMemberView, TaskView};
    use std::path::PathBuf;

    fn member(repo: &str, branch: &str, is_home: bool) -> TaskMemberView {
        TaskMemberView {
            worktree_id: format!("{repo}-id"),
            repo: repo.to_string(),
            repo_root: Some(PathBuf::from(format!("/r/{repo}"))),
            branch: branch.to_string(),
            path: PathBuf::from(format!("/wt/{repo}")),
            ahead: 0,
            behind: 0,
            dirty: 0,
            is_home,
        }
    }

    fn task(members: Vec<TaskMemberView>) -> TaskView {
        TaskView {
            id: "t1".into(),
            name: "terminal-session".into(),
            initials: "TZ".into(),
            color: 0,
            members,
            dirty: 0,
        }
    }

    #[test]
    fn the_task_branch_comes_from_the_home_member() {
        // Not simply the first: member order is registry order, and the home
        // checkout is the one the task is named for.
        let t = task(vec![
            member("sample-project", "hotfix/x", false),
            member("openorchestra", "feat/terminal-session", true),
        ]);
        assert_eq!(task_branch(&t), Some("feat/terminal-session"));
    }

    #[test]
    fn a_task_with_no_home_member_falls_back_to_the_first() {
        let t = task(vec![member("sample-project", "feat/a", false)]);
        assert_eq!(task_branch(&t), Some("feat/a"));
        assert_eq!(
            task_branch(&task(vec![])),
            None,
            "no members, no branch line"
        );
    }

    #[test]
    fn a_repo_row_repeats_no_branch_it_shares_with_its_task() {
        // Repeating `feat/<slug>` on every row is what pushed the status pill
        // off the right edge of the sidebar.
        let t = task(vec![
            member("openorchestra", "feat/terminal-session", true),
            member("sample-project", "feat/terminal-session", false),
        ]);
        for m in &t.members {
            assert_eq!(member_branch(&t, m), None, "{} should stay bare", m.repo);
        }
    }

    #[test]
    fn two_projects_whose_names_are_the_same_length_get_different_element_ids() {
        // GPUI tracks hover, press and click state per element id, and the
        // *first* element painted under a shared id swallows the later one's
        // mouse-up. Seeding on `repo.name.len()` therefore left every project
        // after the first of a given name length unclickable.
        let names = ["alpha", "gamma", "openorchestra"]; // alpha/gamma collide
        let mut ids = Vec::new();
        for name in names {
            for prefix in REPO_ID_PREFIXES {
                ids.push(repo_element_id(prefix, name));
            }
        }
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "element ids collide: {ids:?}");
    }

    #[test]
    fn a_repo_that_has_drifted_off_the_task_branch_shows_its_own() {
        let t = task(vec![
            member("openorchestra", "feat/terminal-session", true),
            member("sample-project", "hotfix/urgent", false),
        ]);
        assert_eq!(member_branch(&t, &t.members[0]), None);
        assert_eq!(member_branch(&t, &t.members[1]), Some("hotfix/urgent"));
    }
}

