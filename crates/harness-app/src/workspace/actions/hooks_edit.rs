//! Editing a project's setup/teardown hook scripts in the hosted editor.

use super::*;

/// A ready-made pair waiting on its "Replace…?" confirm: the project's start
/// or stop scripts hold something other than the blank templates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadyConfirm {
    pub(crate) repo: String,
    pub(crate) pair: &'static str,
}

/// The Ready-made confirm's title and text, for project `repo` and the
/// pair's `label`.
pub(crate) fn ready_confirm_text(repo: &str, label: &str) -> (String, String) {
    (
        format!("Replace {repo}'s start and stop scripts?"),
        format!("The {label} scripts take their place. Unsaved edits in the editor are lost."),
    )
}

/// What choosing a ready-made pair came to, off the UI thread.
enum ReadyOutcome {
    Written,
    /// The project's start or stop scripts were edited: ask first.
    Ask,
    /// Its scripts are still in its folder: nothing is written (as in
    /// [`super::super::ui::hooks_move::hooks_editor_target`]).
    Legacy,
}

impl HarnessWorkspace {
    /// Leave hooks-edit mode and restore a normal project editor on Main.
    ///
    /// Opening a script used to call `open_abs_path` on a path under
    /// `~/.openorchestra/hooks/…`, which poisons the hosted zed Project (empty
    /// file tree). Exiting always rebuilds the Main editor against the repo
    /// root so the project panel works again. The move bar (a project whose
    /// scripts are still in its folder) never replaced it, so it has nothing
    /// to rebuild.
    pub(crate) fn exit_hooks_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ready_menu = false;
        let Some(edit) = self.hooks_edit.take() else {
            return;
        };
        if !edit.legacy
            && matches!(&self.selection, Selection::Main(n) if n == &edit.repo)
            && let Some(repo_root) = self.repo_root_for_name(&edit.repo)
        {
            let _ = self.replace_editor_workspace(&repo_root, window, cx);
        }
        cx.notify();
    }

    /// Replace (or create) the service Workspace rooted at `root`.
    pub(crate) fn replace_editor_workspace(
        &mut self,
        root: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<::workspace::Workspace>> {
        let key = self.resolve()?.key;
        // Drop file tabs — they pointed at the previous Workspace's items.
        if let Some(pane) = self.panes.get_mut(&key) {
            // Editor tabs go too: they share the old workspace's project.
            pane.tabs
                .retain(|t| !matches!(t.content, TabContent::File { .. } | TabContent::Editor(_)));
            if pane.tabs.iter().all(|t| t.id != pane.active) {
                pane.active = pane.tabs.last().map(|t| t.id).unwrap_or(0);
            }
        }
        self.service_workspaces.remove(&key);
        self.ide_workspaces.remove(&key);
        match crate::workspace_host::workspace_for(root, window, cx) {
            Ok(ws) => {
                self.wire_service_workspace(&ws, window, cx);
                self.service_workspaces.insert(key, ws.clone());
                Some(ws)
            }
            Err(e) => {
                self.set_error_note(format!("could not open project: {e}"));
                cx.notify();
                None
            }
        }
    }

    /// Ensure a project's hooks script exists and open it in the editor.
    ///
    /// Scripts live in `~/.openorchestra/hooks/<repo>/`, never in the repo;
    /// the TOML beside them is generated. They open in a workspace rooted at
    /// that folder so the project panel is not pointed at an out-of-tree abs
    /// path.
    ///
    /// A project whose scripts are still in its folder gets the move bar
    /// instead, and nothing is written: making a script would give it a
    /// hooks file of its own, and its folder's scripts would silently stop
    /// running.
    pub(crate) fn open_project_hooks(
        &mut self,
        repo: &str,
        phase: HookScriptPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::super::ui::hooks_move::{HooksEdit, HooksOpen, hooks_editor_target};
        self.ready_menu = false;
        let Some(repo_root) = self.repo_root_for_name(repo) else {
            self.set_note(format!("project ‘{repo}’ not found"));
            cx.notify();
            return;
        };
        let target = match hooks_editor_target(&repo_root, &self.data_dir, repo, phase) {
            Ok(t) => t,
            Err(e) => {
                self.set_error_note(format!("hooks: {e}"));
                cx.notify();
                return;
            }
        };
        let legacy = target == HooksOpen::MoveBar;
        self.note_legacy_hooks(repo, legacy);
        let edit = HooksEdit {
            repo: repo.to_string(),
            phase,
            legacy,
        };
        let HooksOpen::Script(script) = target else {
            if !matches!(&self.selection, Selection::Main(n) if n == repo) {
                self.select(Selection::Main(repo.to_string()), window, cx);
            }
            self.hooks_edit = Some(edit);
            cx.notify();
            return;
        };
        self.hooks_edit = Some(edit.clone());
        if !matches!(&self.selection, Selection::Main(n) if n == repo) {
            // select() clears hooks_edit — restore after.
            self.select(Selection::Main(repo.to_string()), window, cx);
            self.hooks_edit = Some(edit);
        }
        let editor_root = local_hooks_base(&self.data_dir, repo);
        let rel = script
            .strip_prefix(&editor_root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| format!("scripts/{}", phase.file_name()));
        let Some(hosted) = self.replace_editor_workspace(&editor_root, window, cx) else {
            return;
        };
        crate::workspace_host::open_file_at(&hosted, &editor_root, &rel, None, false, window, cx);
        self.set_note(format!("editing {} script ({})", phase.label(), script.display()));
        cx.notify();
    }

    /// The bar's **Use sbx scripts**: write `pair` as `repo`'s start and stop
    /// scripts. It asks first when that replaces scripts the user edited
    /// (or drops other listed ones), and writes nothing while the editor
    /// holds unsaved edits to either. The files are read and written off the
    /// UI thread, one choice at a time.
    pub(crate) fn use_script_pair(
        &mut self,
        repo: &str,
        pair: &'static worktrees::ScriptPair,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.script_pair_busy || self.note_unsaved_pair_script(repo, cx) {
            return;
        }
        self.script_pair_busy = true;
        let data_dir = self.data_dir.clone();
        let repo = repo.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn({
                    let repo = repo.clone();
                    async move {
                        if !worktrees::pair_needs_confirm(&data_dir, &repo, pair)? {
                            return Ok(None);
                        }
                        let drops = worktrees::pair_drops_listed_scripts(&data_dir, &repo)
                            .unwrap_or(false);
                        Ok::<_, worktrees::HooksError>(Some(drops))
                    }
                })
                .await;
            this.update_in(cx, |ws, window, cx| {
                ws.script_pair_busy = false;
                match checked {
                    Ok(Some(drops_listed)) => {
                        ws.confirm_script_pair = Some(super::super::ScriptPairConfirm {
                            repo,
                            pair,
                            drops_listed,
                        });
                        cx.notify();
                    }
                    Ok(None) => ws.write_script_pair(&repo, pair, window, cx),
                    Err(e) => {
                        ws.set_error_note(format!("{} scripts: {e}", pair.label));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Write `pair` (after its confirm, if it needed one) off the UI thread,
    /// then show the new start script.
    pub(crate) fn write_script_pair(
        &mut self,
        repo: &str,
        pair: &'static worktrees::ScriptPair,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.script_pair_busy || self.note_unsaved_pair_script(repo, cx) {
            return;
        }
        self.script_pair_busy = true;
        let data_dir = self.data_dir.clone();
        let repo = repo.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let written = cx
                .background_spawn({
                    let repo = repo.clone();
                    async move { worktrees::write_script_pair(&data_dir, &repo, pair) }
                })
                .await;
            this.update_in(cx, |ws, window, cx| {
                ws.script_pair_busy = false;
                match written {
                    Ok(()) => {
                        ws.open_project_hooks(&repo, HookScriptPhase::Start, window, cx);
                        ws.set_note(format!(
                            "{} scripts written. Set RUN_CMD and APP_PORT at the top of start.sh",
                            pair.label
                        ));
                    }
                    Err(e) => ws.set_error_note(format!("{} scripts: {e}", pair.label)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether the open editor holds unsaved edits to `repo`'s start or stop
    /// script; if so, the note says which.
    fn note_unsaved_pair_script(&mut self, repo: &str, cx: &mut Context<Self>) -> bool {
        let Some(ws) = self.editor_workspace() else {
            return false;
        };
        let canonical = |p: std::path::PathBuf| p.canonicalize().unwrap_or(p);
        let unsaved = {
            let ws = ws.read(cx);
            let project = ws.project().read(cx);
            [HookScriptPhase::Start, HookScriptPhase::Stop]
                .into_iter()
                .find(|&phase| {
                    let script = canonical(worktrees::hook_script_path(phase, &self.data_dir, repo));
                    ws.items(cx).any(|item| {
                        item.is_dirty(cx)
                            && item
                                .project_path(cx)
                                .and_then(|path| project.absolute_path(&path, cx))
                                .is_some_and(|abs| canonical(abs) == script)
                    })
                })
        };
        let Some(phase) = unsaved else {
            return false;
        };
        self.set_note(format!("save or discard your edits to {} first", phase.file_name()));
        cx.notify();
        true
    }

    /// Stop running any scripts for `repo` (after its confirm): its hooks
    /// file is left empty (so scripts still in its folder stay unused) and
    /// its scripts go, off the UI thread.
    pub(crate) fn clear_project_hooks(
        &mut self,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let data_dir = self.data_dir.clone();
        let repo = repo.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn({
                    let repo = repo.clone();
                    async move { clear_hooks(&data_dir, &repo) }
                })
                .await;
            this.update_in(cx, |ws, window, cx| match result {
                Ok(()) => {
                    ws.note_legacy_hooks(&repo, false);
                    ws.set_note(format!("cleared setup scripts for ‘{repo}’"));
                    if ws.hooks_edit.as_ref().is_some_and(|e| e.repo == repo) {
                        ws.exit_hooks_edit(window, cx);
                    }
                    ws.check_legacy_hooks(cx);
                    cx.notify();
                }
                Err(e) => {
                    ws.set_error_note(format!("clear setup scripts: {e}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Write ready-made `pair_id` as `repo`'s start and stop scripts, then
    /// open its start script. Unless `replace` (its confirm said so), a
    /// project whose start or stop scripts are not the blank templates is
    /// asked first, and nothing is written.
    pub(crate) fn choose_ready_pair(
        &mut self,
        repo: &str,
        pair_id: &'static str,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ready_menu = false;
        self.ready_confirm = None;
        let Some(pair) = worktrees::ready_pair(pair_id) else {
            return;
        };
        let Some(repo_root) = self.repo_root_for_name(repo) else {
            self.set_note(format!("project ‘{repo}’ not found"));
            cx.notify();
            return;
        };
        let data_dir = self.data_dir.clone();
        let repo = repo.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn({
                    let repo = repo.clone();
                    async move {
                        if worktrees::legacy_repo_hooks(&repo_root, &data_dir, &repo) {
                            return Ok(ReadyOutcome::Legacy);
                        }
                        if !replace && !worktrees::env_phases_untouched(&data_dir, &repo)? {
                            return Ok(ReadyOutcome::Ask);
                        }
                        worktrees::write_ready_pair(&data_dir, &repo, pair)
                            .map(|()| ReadyOutcome::Written)
                    }
                })
                .await;
            this.update_in(cx, |ws, window, cx| {
                match result {
                    Ok(ReadyOutcome::Written) => {
                        ws.open_project_hooks(&repo, HookScriptPhase::Start, window, cx);
                        ws.set_note(format!(
                            "{} scripts added for {repo}; edit the variables at the top",
                            pair.label
                        ));
                    }
                    Ok(ReadyOutcome::Ask) => {
                        ws.ready_confirm = Some(ReadyConfirm { repo: repo.clone(), pair: pair.id });
                    }
                    Ok(ReadyOutcome::Legacy) => {
                        ws.set_note(format!(
                            "move {repo}'s scripts out of its folder first"
                        ));
                    }
                    Err(e) => ws.set_error_note(format!("ready-made scripts: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ready_made_confirm_names_the_project_and_the_pair() {
        assert_eq!(
            ready_confirm_text("web", "Fly"),
            (
                "Replace web's start and stop scripts?".to_string(),
                "The Fly scripts take their place. Unsaved edits in the editor are lost."
                    .to_string()
            )
        );
    }
}
