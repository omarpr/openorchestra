//! Editing a project's setup/teardown hook scripts in the hosted editor.

use super::*;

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
}
