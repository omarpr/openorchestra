//! Moving projects' setup scripts out of their folders.
//!
//! Older versions kept a project's setup/teardown scripts in the repo
//! (`.openorchestra/`), where they could be committed. They now live in
//! `~/.openorchestra/hooks/<project>/`. Projects whose scripts are still in
//! their folder (and in use) get a quiet sidebar notice that opens the
//! **Move setup scripts** dialog, and the hooks editor shows a bar offering
//! the same move for its project. A project that already has scripts of its
//! own is listed too while its folder still holds copies git doesn't track
//! ([`worktrees::repo_hooks_need_move`]); moving keeps those for reference. The move is
//! [`worktrees::move_repo_hooks_home`]; what the dialog lists is
//! [`worktrees::scan_repo_hooks`], read the same way. Both run off the UI
//! thread, as does the check for which projects need it.

use super::super::*;
use super::dialogs::{Tone, dialog_button};
use gpui::{ElementId, SharedString};
use worktrees::{MoveOutcome, MoveReport, RepoHookFile};

/// The move bar's height, above the tab strip.
pub(crate) const LEGACY_BAR_H: f32 = 28.0;

/// The hooks editor's project and phase. `legacy`: the project's scripts are
/// still in its folder, so the editor shows the move bar instead of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HooksEdit {
    pub(crate) repo: String,
    pub(crate) phase: HookScriptPhase,
    pub(crate) legacy: bool,
}

/// What the hooks editor opens for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HooksOpen {
    /// Its scripts are still in its folder: the move bar, nothing written.
    MoveBar,
    /// Its script for the phase, in the app's folder (made if missing).
    Script(PathBuf),
}

/// What the hooks editor opens for project `repo`. A project whose scripts
/// are still in its folder gets the move bar and nothing is written: making
/// a script would give it a hooks file of its own, and its folder's scripts
/// would silently stop running.
pub(crate) fn hooks_editor_target(
    repo_root: &Path,
    data_dir: &Path,
    repo: &str,
    phase: HookScriptPhase,
) -> Result<HooksOpen, worktrees::HooksError> {
    if worktrees::legacy_repo_hooks(repo_root, data_dir, repo) {
        return Ok(HooksOpen::MoveBar);
    }
    ensure_hook_script(phase, data_dir, repo).map(HooksOpen::Script)
}

/// What the dialog knows about one project's folder before it is moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RowScan {
    Checking,
    /// The files a move takes. `has_home`: the project already has scripts
    /// of its own, so these are only kept for reference.
    Found { files: Vec<RepoHookFile>, has_home: bool },
    /// It can't be moved, for this reason.
    Refused(String),
}

/// One project in the dialog.
pub(crate) struct HooksMoveRow {
    name: String,
    root: PathBuf,
    scan: RowScan,
    result: Option<MoveReport>,
}

/// The open Move setup scripts dialog.
pub(crate) struct HooksMoveDialog {
    rows: Vec<HooksMoveRow>,
    /// Where the keyboard goes while it is open, for Esc.
    focus: FocusHandle,
}

/// The sidebar notice's sentence, before its **Move them** link.
pub(crate) fn legacy_notice_text(projects: usize) -> String {
    if projects == 1 {
        "Setup scripts found in 1 project folder.".into()
    } else {
        format!("Setup scripts found in {projects} project folders.")
    }
}

/// The line the dialog shows above a project's files when it already has
/// scripts of its own.
pub(crate) fn found_note(has_home: bool) -> Option<&'static str> {
    has_home.then_some("It already has scripts of its own, which stay. These are kept for reference only.")
}

/// What a move does with a file the dialog lists.
pub(crate) fn file_fate(tracked: bool) -> &'static str {
    if tracked {
        "committed: left in the repo, no longer used"
    } else {
        "will be removed from the project folder"
    }
}

fn files(n: usize) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// What the dialog says under a project once its move is done: each line,
/// and whether it is a warning.
pub(crate) fn move_result_lines(report: &MoveReport) -> Vec<(String, bool)> {
    let mut lines = vec![match &report.outcome {
        MoveOutcome::Moved => ("Moved to openOrchestra.".to_string(), false),
        MoveOutcome::KeptForReference(dir) => (
            format!(
                "It already had scripts of its own, which stay; these were kept for reference in {}.",
                dir.display()
            ),
            false,
        ),
        MoveOutcome::NothingToMove => ("Nothing left to move.".to_string(), false),
        MoveOutcome::Refused(why) => (format!("Not moved: {why}"), true),
    }];
    if !report.left_in_repo.is_empty() {
        lines.push((
            format!(
                "{} committed, left in the repo and no longer used.",
                files(report.left_in_repo.len())
            ),
            false,
        ));
    }
    if !report.removed.is_empty() {
        lines.push((
            format!("{} removed from the project folder.", files(report.removed.len())),
            false,
        ));
    }
    lines
}

/// The one-line toast for a move of project `name`.
pub(crate) fn move_note(name: &str, report: &MoveReport) -> String {
    match &report.outcome {
        MoveOutcome::Moved => format!("moved ‘{name}’ setup scripts to openOrchestra"),
        MoveOutcome::KeptForReference(dir) => format!(
            "‘{name}’ already had its own setup scripts; its folder's were kept in {}",
            dir.display()
        ),
        MoveOutcome::NothingToMove => format!("‘{name}’: no setup scripts left to move"),
        MoveOutcome::Refused(why) => format!("couldn't move ‘{name}’ setup scripts: {why}"),
    }
}

/// A row's small button; a disabled one neither hovers nor clicks.
fn row_button(
    hx: &HarnessTheme,
    id: ElementId,
    label: impl Into<SharedString>,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .flex()
        .items_center()
        .h(px(26.0))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(hx.border2)
        .bg(hx.surface)
        .text_xs()
        .text_color(hx.tx0)
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|d| d.border_color(hx.accent).text_color(hx.accent))
        })
        .when(!enabled, |d| d.opacity(0.45))
        .child(label)
}

impl HarnessWorkspace {
    /// Ask, off the UI thread, which projects still keep setup scripts in
    /// their folder; the sidebar notice follows the answer.
    pub(crate) fn check_legacy_hooks(&mut self, cx: &mut Context<Self>) {
        self.legacy_hooks_check += 1;
        let check = self.legacy_hooks_check;
        let projects: Vec<(String, PathBuf)> = self
            .data
            .repos
            .iter()
            .map(|r| (r.name.clone(), r.repo_root.clone()))
            .collect();
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    projects
                        .into_iter()
                        .filter(|(name, root)| {
                            worktrees::repo_hooks_need_move(root, &data_dir, name, &SystemRunner)
                        })
                        .map(|(name, _)| name)
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |ws, cx| {
                if ws.legacy_hooks_check == check && ws.legacy_hooks != found {
                    ws.legacy_hooks = found;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Record what was just learned about one project (`legacy`: its
    /// scripts are still in its folder), without waiting for a full check.
    pub(crate) fn note_legacy_hooks(&mut self, repo: &str, legacy: bool) {
        let listed = self.legacy_hooks.iter().any(|n| n == repo);
        if legacy && !listed {
            self.legacy_hooks.push(repo.to_string());
        } else if !legacy && listed {
            self.legacy_hooks.retain(|n| n != repo);
        }
    }

    /// Open the dialog on the projects whose scripts are still in their
    /// folder, and read what each holds.
    pub(crate) fn open_hooks_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<HooksMoveRow> = self
            .legacy_hooks
            .iter()
            .filter_map(|name| {
                Some(HooksMoveRow {
                    name: name.clone(),
                    root: self.repo_root_for_name(name)?,
                    scan: RowScan::Checking,
                    result: None,
                })
            })
            .collect();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let targets: Vec<(String, PathBuf)> =
            rows.iter().map(|r| (r.name.clone(), r.root.clone())).collect();
        self.hooks_move = Some(HooksMoveDialog { rows, focus });
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let scans = cx
                .background_spawn(async move {
                    targets
                        .into_iter()
                        .map(|(name, root)| {
                            let scan = match worktrees::scan_repo_hooks(&root, &SystemRunner) {
                                Ok(files) => RowScan::Found {
                                    files,
                                    has_home: worktrees::has_home_hooks(&data_dir, &name),
                                },
                                Err(why) => RowScan::Refused(why),
                            };
                            (name, scan)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |ws, cx| {
                if let Some(dialog) = ws.hooks_move.as_mut() {
                    for (name, scan) in scans {
                        if let Some(row) = dialog.rows.iter_mut().find(|r| r.name == name) {
                            row.scan = scan;
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Close the dialog; the keyboard goes back to what it covered.
    /// `hide_notice`: **Not now**, so the sidebar notice goes for this launch.
    fn close_hooks_move(&mut self, hide_notice: bool, window: &mut Window, cx: &mut Context<Self>) {
        if hide_notice {
            self.legacy_notice_hidden = true;
        }
        if self.hooks_move.take().is_some() {
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    /// While the dialog is open, the keyboard stays in it. `false` when it
    /// is closed.
    pub(crate) fn focus_hooks_move(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(dialog) = &self.hooks_move else {
            return false;
        };
        if !dialog.focus.contains_focused(window, cx) {
            window.focus(&dialog.focus, cx);
        }
        true
    }

    /// Move project `name`'s scripts home, off the UI thread. `reopen`: the
    /// move came from the editor's bar, which then opens the moved setup
    /// script.
    pub(crate) fn move_project_hooks(
        &mut self,
        name: &str,
        reopen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repo_root_for_name(name) else {
            return;
        };
        if !self.hooks_moving.insert(name.to_string()) {
            return;
        }
        let data_dir = self.data_dir.clone();
        let repo = name.to_string();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let report = cx
                .background_spawn({
                    let repo = repo.clone();
                    async move { worktrees::move_repo_hooks_home(&root, &data_dir, &repo, &SystemRunner) }
                })
                .await;
            this.update_in(cx, |ws, window, cx| ws.finish_hooks_move(&repo, report, reopen, window, cx))
                .ok();
        })
        .detach();
    }

    fn finish_hooks_move(
        &mut self,
        name: &str,
        report: MoveReport,
        reopen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hooks_moving.remove(name);
        let refused = matches!(report.outcome, MoveOutcome::Refused(_));
        let note = move_note(name, &report);
        if refused {
            self.set_error_note(note);
        } else {
            self.set_note(note);
            self.note_legacy_hooks(name, false);
        }
        if let Some(row) = self
            .hooks_move
            .as_mut()
            .and_then(|d| d.rows.iter_mut().find(|r| r.name == name))
        {
            row.result = Some(report);
        }
        // The editor's move bar for this project is done with.
        let editing = self
            .hooks_edit
            .as_ref()
            .filter(|e| e.legacy && e.repo == name)
            .map(|e| e.phase);
        if let (false, Some(phase)) = (refused, editing) {
            if reopen && self.hooks_move.is_none() {
                self.open_project_hooks(name, phase, window, cx);
            } else {
                self.hooks_edit = None;
            }
        }
        self.check_legacy_hooks(cx);
        cx.notify();
    }

    /// **Move all**: every listed project that can move and hasn't yet.
    fn move_all_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = self
            .hooks_move
            .iter()
            .flat_map(|d| &d.rows)
            .filter(|r| matches!(r.scan, RowScan::Found { .. }) && r.result.is_none())
            .map(|r| r.name.clone())
            .collect();
        for name in names {
            self.move_project_hooks(&name, false, window, cx);
        }
    }

    /// Whether the editor's move bar shows (above the tab strip).
    pub(crate) fn hooks_legacy_bar_shown(&self) -> bool {
        self.hooks_edit.as_ref().is_some_and(|e| e.legacy)
    }

    /// The editor's bar for a project whose scripts are still in its folder.
    pub(crate) fn render_hooks_legacy_bar(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let edit = self.hooks_edit.as_ref().filter(|e| e.legacy)?;
        let moving = self.hooks_moving.contains(&edit.repo);
        let repo = edit.repo.clone();
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .flex_none()
                .px_1p5()
                .py_0p5()
                .rounded_md()
                .text_xs()
                .border_1()
                .border_color(if primary { hx.accent } else { hx.border })
                .when(primary, |d| d.bg(tint(hx.accent, 0.16)))
                .text_color(if primary { hx.accent } else { hx.tx1 })
                .cursor_pointer()
                .hover(|h| h.bg(hx.surface_hover))
                .child(label)
        };
        let move_button = if moving {
            button("hooks-legacy-move", "Moving…", true).opacity(0.6)
        } else {
            button("hooks-legacy-move", "Move them to openOrchestra", true)
                .tooltip(tip(
                    "Copies them to ~/.openorchestra/hooks/. Committed copies stay in the repo, unused; others are removed.",
                ))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.move_project_hooks(&repo, true, window, cx)
                }))
        };
        Some(
            div()
                .id("hooks-legacy-bar")
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .h(px(LEGACY_BAR_H))
                .px_3()
                .bg(hx.bg1)
                .border_b_1()
                .border_color(hx.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(hx.tx1)
                        .child(format!("{} · This project's scripts are in its folder.", edit.repo)),
                )
                .child(move_button)
                .child(
                    button("hooks-legacy-done", "Done", false)
                        .on_click(cx.listener(|ws, _, window, cx| ws.exit_hooks_edit(window, cx))),
                )
                .into_any_element(),
        )
    }

    /// The sidebar's quiet notice while projects keep scripts in their
    /// folder: **Move them** opens the dialog, **Not now** hides it until
    /// the next launch.
    pub(crate) fn render_legacy_hooks_notice(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.legacy_hooks.is_empty() || self.legacy_notice_hidden {
            return None;
        }
        let link = |id: &'static str, label: &'static str, color| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .flex_none()
                .text_xs()
                .text_color(color)
                .cursor_pointer()
                .hover(|d| d.underline())
                .child(label)
        };
        Some(
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .border_t_1()
                .border_color(hx.border)
                .px_3()
                .py_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(hx.tx2)
                        .child(legacy_notice_text(self.legacy_hooks.len())),
                )
                .child(
                    link("legacy-hooks-move", "Move them", hx.accent)
                        .on_click(cx.listener(|ws, _, window, cx| ws.open_hooks_move(window, cx))),
                )
                .child(link("legacy-hooks-later", "Not now", hx.tx2).on_click(cx.listener(
                    |ws, _, _, cx| {
                        ws.legacy_notice_hidden = true;
                        cx.notify();
                    },
                )))
                .into_any_element(),
        )
    }

    /// The Move setup scripts dialog, when it is open.
    pub(crate) fn render_hooks_move(
        &self,
        hx: &HarnessTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.hooks_move.as_ref()?;
        let mut list = div()
            .id("hooks-move-list")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(360.0))
            .overflow_y_scroll();
        if dialog.rows.is_empty() {
            list = list.child(
                div()
                    .py_2()
                    .text_sm()
                    .text_color(hx.tx2)
                    .child("No project keeps setup scripts in its folder."),
            );
        }
        let line = |text: String, color| {
            div()
                .pl_3()
                .text_xs()
                .text_color(color)
                .child(text)
        };
        for (ix, row) in dialog.rows.iter().enumerate() {
            let moving = self.hooks_moving.contains(&row.name);
            let can_move =
                matches!(row.scan, RowScan::Found { .. }) && row.result.is_none() && !moving;
            let mut body = div().flex_1().min_w_0().flex().flex_col().gap_0p5().child(
                div()
                    .text_sm()
                    .font_family(hx.font_mono)
                    .text_color(hx.tx0)
                    .truncate()
                    .child(row.name.clone()),
            );
            if let Some(report) = &row.result {
                for (text, warn) in move_result_lines(report) {
                    body = body.child(line(text, if warn { hx.amber } else { hx.tx1 }));
                }
            } else {
                match &row.scan {
                    RowScan::Checking => body = body.child(line("Checking…".into(), hx.tx2)),
                    RowScan::Refused(why) => {
                        body = body.child(line(format!("Can't move: {why}"), hx.amber))
                    }
                    RowScan::Found { files, has_home } => {
                        if let Some(note) = found_note(*has_home) {
                            body = body.child(line(note.into(), hx.tx1));
                        }
                        for f in files {
                            body = body.child(
                                div()
                                    .pl_3()
                                    .text_xs()
                                    .text_color(hx.tx1)
                                    .child(
                                        div()
                                            .font_family(hx.font_mono)
                                            .child(f.path.to_string_lossy().into_owned()),
                                    )
                                    .child(
                                        div()
                                            .pl_3()
                                            .text_color(hx.tx2)
                                            .child(file_fate(f.tracked)),
                                    ),
                            );
                        }
                    }
                }
            }
            let name = row.name.clone();
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .hover(|d| d.bg(hx.surface))
                    .child(body)
                    .when(row.result.is_none(), |d| {
                        d.child(
                            row_button(
                                hx,
                                ("hooks-move-row", ix).into(),
                                if moving { "Moving…" } else { "Move" },
                                can_move,
                            )
                            .when(can_move, |b| {
                                b.on_click(cx.listener(move |ws, _, window, cx| {
                                    ws.move_project_hooks(&name, false, window, cx)
                                }))
                            }),
                        )
                    }),
            );
        }

        let any_movable = dialog
            .rows
            .iter()
            .any(|r| matches!(r.scan, RowScan::Found { .. }) && r.result.is_none());
        let any_done = dialog.rows.iter().any(|r| r.result.is_some());
        let close_tone = if any_movable { Tone::Neutral } else { Tone::Primary };
        let close = if any_done {
            dialog_button(hx, "hooks-move-close", "Done", close_tone)
                .on_click(cx.listener(|ws, _, window, cx| ws.close_hooks_move(false, window, cx)))
        } else {
            dialog_button(hx, "hooks-move-later", "Not now", Tone::Neutral)
                .on_click(cx.listener(|ws, _, window, cx| ws.close_hooks_move(true, window, cx)))
        };
        let card = self
            .dialog_card(hx, "Move setup scripts", cx)
            .w(px(560.0))
            .key_context("HarnessModal")
            .track_focus(&dialog.focus)
            .on_action(cx.listener(|ws, _: &menu::Cancel, window, cx| {
                ws.close_hooks_move(false, window, cx)
            }))
            .child(div().text_sm().text_color(hx.tx1).child(
                "openOrchestra now keeps each project's setup and teardown scripts in \
                 ~/.openorchestra/hooks/, so they never end up in a commit. Moving copies them there. \
                 Copies git tracks stay in the repo, no longer used; the others are removed from the project folder.",
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .mt_1()
                    .child(close)
                    .when(any_movable, |d| {
                        d.child(
                            dialog_button(hx, "hooks-move-all", "Move all", Tone::Primary).on_click(
                                cx.listener(|ws, _, window, cx| ws.move_all_hooks(window, cx)),
                            ),
                        )
                    }),
            );
        Some(self.dialog_backdrop(
            "hooks-move-backdrop",
            card,
            |ws, window, cx| ws.close_hooks_move(false, window, cx),
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(outcome: MoveOutcome) -> MoveReport {
        MoveReport {
            outcome,
            left_in_repo: Vec::new(),
            removed: Vec::new(),
        }
    }

    /// The editor on a project whose scripts are still in its folder shows
    /// the move bar and writes nothing: a hooks file of its own would
    /// silently stop the folder's scripts. Otherwise it opens the project's
    /// script, made in the app's folder.
    #[test]
    fn the_editor_never_gives_a_legacy_project_a_hooks_file() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let data = tmp.path().join("data");
        std::fs::create_dir_all(repo.join(".openorchestra/scripts")).unwrap();
        std::fs::write(repo.join(".openorchestra/hooks.toml"), "[setup]\nscripts = [\"scripts/setup.sh\"]\n").unwrap();
        std::fs::write(repo.join(".openorchestra/scripts/setup.sh"), "echo\n").unwrap();

        let open = hooks_editor_target(&repo, &data, "repo", HookScriptPhase::Setup).unwrap();
        assert_eq!(open, HooksOpen::MoveBar);
        assert!(!worktrees::local_hooks_path(&data, "repo").exists());
        assert!(!data.exists(), "nothing written");

        let (_tmp2, fresh, data2) = {
            let t = tempfile::tempdir().unwrap();
            let r = t.path().join("fresh");
            let d = t.path().join("data");
            std::fs::create_dir_all(&r).unwrap();
            (t, r, d)
        };
        let open = hooks_editor_target(&fresh, &data2, "fresh", HookScriptPhase::Teardown).unwrap();
        let script = worktrees::local_hooks_base(&data2, "fresh").join("scripts/teardown.sh");
        assert_eq!(open, HooksOpen::Script(script.clone()));
        assert!(script.is_file());
        assert_eq!(std::fs::read_dir(&fresh).unwrap().count(), 0, "nothing in the repo");
    }

    #[test]
    fn the_notice_counts_project_folders() {
        assert_eq!(legacy_notice_text(1), "Setup scripts found in 1 project folder.");
        assert_eq!(legacy_notice_text(3), "Setup scripts found in 3 project folders.");
    }

    #[test]
    fn each_file_says_what_the_move_does_with_it() {
        assert_eq!(file_fate(true), "committed: left in the repo, no longer used");
        assert_eq!(file_fate(false), "will be removed from the project folder");
    }

    #[test]
    fn a_moved_project_says_what_stayed_and_what_went() {
        let mut r = report(MoveOutcome::Moved);
        r.left_in_repo = vec![".openorchestra/hooks.toml".into()];
        r.removed = vec!["a".into(), "b".into()];
        assert_eq!(
            move_result_lines(&r),
            vec![
                ("Moved to openOrchestra.".to_string(), false),
                ("1 file committed, left in the repo and no longer used.".to_string(), false),
                ("2 files removed from the project folder.".to_string(), false),
            ]
        );
        assert_eq!(move_note("p", &r), "moved ‘p’ setup scripts to openOrchestra");
    }

    /// A project that already has scripts of its own is listed for the
    /// untracked copies left in its folder; the dialog says they're only
    /// kept for reference.
    #[test]
    fn a_project_with_its_own_scripts_says_the_copies_are_for_reference() {
        assert_eq!(found_note(false), None);
        assert_eq!(
            found_note(true),
            Some("It already has scripts of its own, which stay. These are kept for reference only.")
        );
    }

    #[test]
    fn a_refused_or_reference_move_says_why() {
        let r = report(MoveOutcome::Refused("its .openorchestra folder is a symlink".into()));
        assert_eq!(
            move_result_lines(&r),
            vec![("Not moved: its .openorchestra folder is a symlink".to_string(), true)]
        );
        assert_eq!(
            move_note("p", &r),
            "couldn't move ‘p’ setup scripts: its .openorchestra folder is a symlink"
        );
        let kept = report(MoveOutcome::KeptForReference("/d/hooks/p/from-repo".into()));
        let lines = move_result_lines(&kept);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].0.contains("kept for reference in /d/hooks/p/from-repo"), "{lines:?}");
        assert_eq!(
            move_result_lines(&report(MoveOutcome::NothingToMove)),
            vec![("Nothing left to move.".to_string(), false)]
        );
    }
}
