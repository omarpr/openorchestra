//! The new-task dialog, creating a task's worktrees, and running their
//! setup hooks visibly in a shell tab.

use super::*;

impl HarnessWorkspace {
    /// Include or exclude a project in the pending new-task membership.
    /// Keeps at least one member; demoting home promotes the first remaining.
    pub(crate) fn toggle_new_task_repo(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self.new_task_repos.iter().position(|n| n == name) {
            if self.new_task_repos.len() <= 1 {
                // Cannot drop the last included project.
                return;
            }
            self.new_task_repos.remove(pos);
            if self.new_task_home == name {
                self.new_task_home = self.new_task_repos[0].clone();
            }
        } else {
            self.new_task_repos.push(name.to_string());
            if self.new_task_repos.len() == 1 {
                self.new_task_home = name.to_string();
            }
        }
        // Two or more: no Home radio is shown (the coordinator leads), so
        // record the first checked repo rather than a stale pick.
        if self.new_task_repos.len() >= 2 {
            self.new_task_home = self.new_task_repos[0].clone();
        }
        self.new_target_repo = self.new_task_home.clone();
        cx.notify();
    }

    /// Mark an included project as home for the pending new task.
    pub(crate) fn set_new_task_home(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.new_task_repos.iter().any(|n| n == name) {
            return;
        }
        self.new_task_home = name.to_string();
        self.new_target_repo = self.new_task_home.clone();
        cx.notify();
    }

    /// Open the new-task dialog with only `repo` included and as home — the
    /// PROJECTS row's `+`. A one-member task is how a plain worktree is made:
    /// same branch, agent and setup-hook path as any task.
    pub(crate) fn open_new_task_for_repo(
        &mut self,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.data.repos.iter().any(|r| r.name == repo) {
            return;
        }
        self.open_new_task(window, cx);
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.worktree_for = Some(repo.to_string());
            dialog.name.update(cx, |e, cx| {
                e.set_placeholder_text("worktree name…", window, cx)
            });
            dialog.brief.update(cx, |e, cx| {
                e.set_placeholder_text("What should the agent work on?", window, cx)
            });
        }
    }

    /// Open the centered new-task dialog (TASKS `+`).
    pub(crate) fn open_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.data.repos.is_empty() {
            self.set_note("add a project first".to_string());
            cx.notify();
            return;
        }
        if self.new_task_repos.is_empty()
            && let Some(r) = self.data.repos.first()
        {
            self.new_task_repos = vec![r.name.clone()];
            self.new_task_home = r.name.clone();
            self.new_target_repo = r.name.clone();
        }
        let name = cx.new(|cx| {
            let mut e = Editor::single_line(window, cx);
            e.set_placeholder_text("Task name…", window, cx);
            e
        });
        // Re-render when the name changes so the branch placeholder
        // (feat/{slug}) stays in sync.
        let name_sub = cx.subscribe(&name, |ws, editor, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                if let Some(dialog) = ws.new_task.as_mut()
                    && dialog.name == editor
                    && !editor.read(cx).text(cx).trim().is_empty()
                {
                    dialog.name_required = false;
                }
                cx.notify();
            }
        });
        let brief = cx.new(|cx| {
            // Five lines even empty: the brief is the request.
            let mut e = Editor::auto_height(5, 12, window, cx);
            e.set_placeholder_text("What should the agents work on?", window, cx);
            e
        });
        let auto = "feat/task".to_string();
        let branch = cx.new(|cx| {
            let mut e = Editor::single_line(window, cx);
            e.set_placeholder_text(auto.as_str(), window, cx);
            e
        });
        let [brief_sub, branch_sub] = [&brief, &branch].map(|field| {
            cx.subscribe(field, |ws, editor, event, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    if let Some(dialog) = ws.new_task.as_mut()
                        && dialog.brief == editor
                        && !editor.read(cx).text(cx).trim().is_empty()
                    {
                        dialog.factory_brief_required = false;
                    }
                    cx.notify();
                }
            })
        });
        let ticket_query = cx.new(|cx| {
            let mut e = Editor::single_line(window, cx);
            e.set_placeholder_text("Search tickets, or ENG-123", window, cx);
            e
        });
        let ticket_sub = cx.subscribe(&ticket_query, |ws, _, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                ws.linear_search(cx);
            }
        });
        window.focus(&name.focus_handle(cx), cx);
        let listed: Vec<&str> = self
            .factory
            .workflows
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        let workflow = crate::workspace::factory::initial_workflow(
            self.prefs.factory_workflow.as_deref(),
            &listed,
        );
        self.new_task = Some(NewTaskDialog {
            focus: ui::ModalFocus::new(cx),
            name,
            name_required: false,
            brief,
            branch,
            auto_branch_shown: auto,
            _field_subs: [name_sub, brief_sub, branch_sub],
            worktree_for: None,
            factory: false,
            factory_brief_required: false,
            workflow,
            factory_refusal: None,
            approvals: std::collections::BTreeMap::new(),
            review_agent: None,
            step: Default::default(),
            brief_images: Vec::new(),
            brief_image_notes: Vec::new(),
            pasted_images: 0,
            ticket_query,
            _ticket_sub: ticket_sub,
            picked: None,
        });
        self.edit = None;
        self.menu = None;
        // The tickets with the factory label, listed as the dialog opens.
        self.linear.results.clear();
        self.linear_search(cx);
        cx.notify();
    }

    pub(crate) fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Whether the open New Task dialog offers "Run as factory": exactly one
    /// project (the worktree form's, or one ticked in the picker) and a
    /// default agent the factory can drive — the kind `create_named` uses.
    pub(crate) fn new_task_factory_offered(&self) -> bool {
        let Some(dialog) = self.new_task.as_ref() else {
            return false;
        };
        let projects = if dialog.worktree_for.is_some() {
            1
        } else {
            self.new_task_repos.len()
        };
        let kind = default_enabled_agent(&self.prefs);
        let overridden = kind.as_ref().is_some_and(|k| self.has_command_override(k));
        crate::workspace::factory::factory_offered(projects, kind.as_ref(), overridden)
    }

    /// Tick or untick "Run as factory".
    pub(crate) fn toggle_new_task_factory(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        dialog.factory = !dialog.factory;
        dialog.factory_brief_required = false;
        dialog.factory_refusal = None;
        dialog.step = crate::workspace::factory::new_task_step_back(dialog.step);
        self.preset_new_task_approvals();
        cx.notify();
    }

    /// The workflow the open New Task dialog's factory run would follow.
    pub(crate) fn new_task_workflow(&self) -> Option<&::factory::Blueprint> {
        let dialog = self.new_task.as_ref()?;
        Some(crate::workspace::factory::workflow_named(
            &self.factory.workflows,
            &dialog.workflow,
        ))
    }

    /// Pick the workflow the dialog's factory run follows; its approval
    /// ticks start over from that workflow's marks.
    /// Pick who reviews the dialog's factory run ([`review_agent_options`]).
    ///
    /// [`review_agent_options`]: crate::workspace::factory::review_agent_options
    pub(crate) fn pick_new_task_review_agent(&mut self, choice: Option<String>, cx: &mut Context<Self>) {
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.review_agent = choice;
            dialog.factory_refusal = None;
            cx.notify();
        }
    }

    pub(crate) fn pick_new_task_workflow(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        if dialog.workflow == name {
            return;
        }
        dialog.workflow = name.to_string();
        dialog.factory_refusal = None;
        self.preset_new_task_approvals();
        cx.notify();
    }

    /// Why the open dialog's factory run of `workflow` could not start on a
    /// task of the kind `create_named` would use: checked before the task
    /// is created, with the closures [`Self::start_factory_run`] uses.
    fn new_task_factory_refusal(&self, workflow: &str) -> Option<String> {
        let kind = default_enabled_agent(&self.prefs)?;
        let review = self.new_task.as_ref().and_then(|d| d.review_agent.clone());
        crate::workspace::factory::factory_start_refusal(
            &self.factory.workflows,
            workflow,
            &kind,
            review.as_deref(),
            &crate::workspace::factory::agent_on_path,
            &|k| self.has_command_override(k),
        )
    }

    /// Fill the dialog's approval ticks from the chosen workflow while
    /// "Run as factory" is on (a fresh preset each time it is ticked or
    /// another workflow is picked); clear them while it is off.
    pub(crate) fn preset_new_task_approvals(&mut self) {
        let rows = self
            .new_task_workflow()
            .map(crate::workspace::factory::approval_rows)
            .unwrap_or_default();
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.approvals = if dialog.factory {
                rows.into_iter().collect()
            } else {
                std::collections::BTreeMap::new()
            };
        }
    }

    /// Flip one stage's "Ask me before moving on" for the run being started.
    /// A split stage's is locked on, so it never flips.
    pub(crate) fn toggle_new_task_approval(&mut self, stage: &str, cx: &mut Context<Self>) {
        if self
            .new_task_workflow()
            .is_some_and(|bp| crate::workspace::factory::approval_locked(bp, stage))
        {
            return;
        }
        if let Some(mark) = self
            .new_task
            .as_mut()
            .and_then(|dialog| dialog.approvals.get_mut(stage))
        {
            *mark = !*mark;
            cx.notify();
        }
    }

    /// The dialog's primary button, or Enter: **Next** on a factory run's
    /// first step, **Create** otherwise.
    pub(crate) fn submit_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::workspace::factory::{NewTaskPrimary, new_task_primary};
        let factory = self.new_task_factory_offered() && self.new_task.as_ref().is_some_and(|d| d.factory);
        let Some(step) = self.new_task.as_ref().map(|d| d.step) else {
            return;
        };
        match new_task_primary(step, factory) {
            NewTaskPrimary::Next => self.new_task_next(window, cx),
            NewTaskPrimary::Create => self.create_new_task(window, cx),
        }
    }

    /// **Back** on the workflow step: the first step again, everything
    /// typed kept.
    pub(crate) fn new_task_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        dialog.step = crate::workspace::factory::new_task_step_back(dialog.step);
        window.focus(&dialog.name.focus_handle(cx), cx);
        cx.notify();
    }

    /// **Next** on a factory run's first step: on to the workflow step,
    /// unless the name or the brief is missing or the chosen workflow could
    /// not start (its note shown, the first step kept).
    fn new_task_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A refusal the review-agent choice on the next step can clear does
        // not stop Next; Create checks the choice made.
        let refusal = self.new_task.as_ref().and_then(|dialog| {
            let kind = default_enabled_agent(&self.prefs)?;
            crate::workspace::factory::factory_next_refusal(
                &self.factory.workflows,
                &dialog.workflow,
                &kind,
                dialog.review_agent.as_deref(),
                &crate::workspace::factory::agent_on_path,
                &|k| self.has_command_override(k),
            )
        });
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        let name_missing = dialog.name.read(cx).text(cx).trim().is_empty();
        let brief_missing = dialog.brief.read(cx).text(cx).trim().is_empty();
        if name_missing {
            dialog.name_required = true;
            window.focus(&dialog.name.focus_handle(cx), cx);
        } else if brief_missing {
            dialog.factory_brief_required = true;
            window.focus(&dialog.brief.focus_handle(cx), cx);
        }
        dialog.factory_refusal = refusal;
        let stopped = name_missing || brief_missing || dialog.factory_refusal.is_some();
        dialog.step = crate::workspace::factory::new_task_step_after_next(dialog.step, stopped);
        if !stopped {
            // The card itself, so Enter reaches its Create.
            dialog.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// **Create**: the task, and its factory run when one is on.
    fn create_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A box ticked and then hidden (a second project added) does not count.
        let offered = self.new_task_factory_offered();
        // A factory run that could not start refuses the submit, so nothing
        // is created for it.
        let refusal = self
            .new_task
            .as_ref()
            .filter(|dialog| dialog.factory && offered)
            .and_then(|dialog| self.new_task_factory_refusal(&dialog.workflow));
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        let name = dialog.name.read(cx).text(cx);
        let name = name.trim().to_string();
        let worktree_for = dialog.worktree_for.clone();
        if name.is_empty() {
            dialog.name_required = true;
            dialog.step = crate::workspace::factory::new_task_step_back(dialog.step);
            window.focus(&dialog.name.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let brief = dialog.brief.read(cx).text(cx);
        let brief = brief.trim().to_string();
        if let Some(refusal) = refusal {
            dialog.factory_refusal = Some(refusal);
            cx.notify();
            return;
        }
        let factory = dialog.factory && offered;
        let workflow = dialog.workflow.clone();
        let review_agent = dialog.review_agent.clone();
        let Some(approvals) = crate::workspace::factory::take_submit_approvals(
            factory,
            &brief,
            &mut dialog.approvals,
        ) else {
            dialog.factory_brief_required = true;
            dialog.step = crate::workspace::factory::new_task_step_back(dialog.step);
            window.focus(&dialog.brief.focus_handle(cx), cx);
            cx.notify();
            return;
        };
        let branch_raw = dialog.branch.read(cx).text(cx);
        let branch = {
            let t = branch_raw.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        let mut images: Vec<worktrees::Attachment> = std::mem::take(&mut dialog.brief_images)
            .into_iter()
            .map(|image| image.attachment)
            .collect();
        // A picked Linear ticket's text goes with the task like an image.
        let ticket = dialog.picked.take().map(|p| p.ticket);
        if let Some(t) = &ticket {
            images.push(crate::workspace::linear::ticket_attachment(t));
        }
        self.new_task = None;
        let task_id = match worktree_for {
            // A project's worktree is exactly that one project. Swapped in for
            // the create only, so the TASKS dialog's own project selection is
            // still there the next time it opens.
            Some(repo) => {
                let saved = (
                    std::mem::replace(&mut self.new_task_repos, vec![repo.clone()]),
                    std::mem::replace(&mut self.new_task_home, repo.clone()),
                    std::mem::replace(&mut self.new_target_repo, repo),
                );
                let task_id =
                    self.create_named(&name, &brief, &images, branch.as_deref(), window, cx);
                (
                    self.new_task_repos,
                    self.new_task_home,
                    self.new_target_repo,
                ) = saved;
                task_id
            }
            None => self.create_named(&name, &brief, &images, branch.as_deref(), window, cx),
        };
        // The task keeps its ticket (or none: a re-created task of the same
        // name does not inherit one) for the run's comments.
        let mut ticket_lost = None;
        if let Some(slug) = task_id.as_ref().and_then(|id| self.task_store.get(id)).map(|t| t.slug.clone()) {
            let kept = ticket.as_ref().map(crate::workspace::linear::ticket_ref);
            if let Err(e) = worktrees::write_task_linear(&self.data_dir.join("tasks"), &slug, kept.as_ref()) {
                log::warn!("could not keep the task's Linear ticket: {e}");
                // Said after the run starts, so its own note doesn't hide it.
                ticket_lost = ticket.as_ref().map(|t| {
                    format!(
                        "Created ‘{name}’, but couldn't keep its Linear ticket ({e}): {} won't get the run's comments.",
                        t.identifier
                    )
                });
            }
        }
        if factory && let Some(task_id) = task_id {
            self.start_factory_run(&task_id, &brief, &workflow, approvals, review_agent.as_deref(), window, cx);
        }
        if let Some(note) = ticket_lost {
            self.set_error_note(note);
            cx.notify();
        }
    }

    /// Create a task from a name, optional brief (and its attached `images`),
    /// and optional branch override. An empty branch uses `feat/{name_slug}`.
    /// Returns the new task's id, or `None` when nothing was created.
    pub(crate) fn create_named(
        &mut self,
        name: &str,
        brief: &str,
        images: &[worktrees::Attachment],
        branch: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.data.repos.is_empty() {
            self.set_note("add a project first".to_string());
            cx.notify();
            return None;
        }
        // Members: prefer explicit multi-select; fall back to new_target_repo.
        let mut member_names = self.new_task_repos.clone();
        if member_names.is_empty() {
            member_names.push(self.new_target_repo.clone());
        }
        member_names.retain(|n| self.data.repos.iter().any(|r| &r.name == n));
        if member_names.is_empty()
            && let Some(r) = self.data.repos.first()
        {
            member_names.push(r.name.clone());
        }
        let mut home = self.new_task_home.clone();
        if !member_names.iter().any(|n| n == &home) {
            home = member_names[0].clone();
        }

        let name_slug = task_name_slug(name);
        let branch = branch
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| b.to_string())
            .unwrap_or_else(|| format!("feat/{name_slug}"));
        let created_at = now_stamp();

        let members: Vec<CreateTaskMember> = member_names
            .iter()
            .filter_map(|n| {
                let repo = self.data.repos.iter().find(|r| &r.name == n)?;
                Some(CreateTaskMember {
                    repo: repo.name.clone(),
                    repo_root: repo.repo_root.clone(),
                    branch: branch.clone(),
                    base_ref: Some(repo.compare_ref.clone()),
                })
            })
            .collect();

        // Prefer an enabled local agent; never invent OpenCode when it's off.
        let agent_kind = default_enabled_agent(&self.prefs).unwrap_or(AgentKind::OpenCode);

        let req = CreateTaskRequest {
            name: name.to_string(),
            slug: name_slug,
            home_repo: home.clone(),
            members,
            created_at,
            agent_kind,
        };

        match create_task(&mut self.manager, &mut self.task_store, req) {
            Ok(task_id) => {
                let tasks_root = self.data_dir.join("tasks");
                // Multi-member coordination (+ optional brief) lives under
                // harness state (not project AGENTS.md). Setup runs visibly
                // in the shell after select so the user can see script output.
                let task = self.task_store.get(&task_id);
                let mut images_failed = None;
                if let Some(task) = task {
                    // The images first, so the brief can list where they
                    // were saved. A deleted task's folder stays behind, so
                    // its images are cleared first, and none are saved into
                    // a folder that still has them.
                    let saved = match worktrees::replace_attachments(&tasks_root, &task.slug, images) {
                        Ok(saved) => saved,
                        Err(e) => {
                            log::warn!("could not save the brief's images: {e}");
                            images_failed = Some(e);
                            Vec::new()
                        }
                    };
                    // The brief names the images' copies in the worktree,
                    // where every agent reads them without a prompt.
                    let listed = worktrees::worktree_attachment_paths(&saved);
                    if let Err(e) = write_task_brief(&tasks_root, &task.slug, brief, &listed) {
                        log::warn!("could not write task brief: {e}");
                    }
                    if let Err(e) = write_task_agent_context(task, &tasks_root) {
                        log::warn!("could not write task agent context: {e}");
                    }
                }
                let multi = task.is_some_and(|t| t.members.len() >= 2);
                if multi {
                    self.ensure_task_broker(&task_id);
                }
                match images_failed {
                    Some(e) => self.set_error_note(format!(
                        "created task {name}, but could not save its images ({e})"
                    )),
                    None => self.set_note(format!("created task {name}")),
                }
                self.refresh(window, cx);
                self.select(
                    Selection::Task {
                        task_id: task_id.clone(),
                        member_id: None,
                    },
                    window,
                    cx,
                );
                self.run_visible_setup_hooks(window, cx);
                if multi {
                    self.open_start_specialists(task_id.clone(), cx);
                }
                Some(task_id)
            }
            Err(e) => {
                self.set_error_note(format!("create failed: {e}"));
                cx.notify();
                None
            }
        }
    }

    /// Run task + per-member setup hooks in the visible shell tab.
    ///
    /// Waits for the tmux session (the shell tab is created async by select)
    /// then sends each command so stdout/stderr appear in the terminal. Without
    /// tmux, falls back to a silent runner and surfaces the result in the note.
    pub(crate) fn run_visible_setup_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.resolve() else { return };
        let Some(task_id) = r.task_id.clone() else {
            return;
        };
        let Some(task) = self.task_store.get(&task_id).cloned() else {
            return;
        };

        let member_paths = task.member_paths();
        let mut members: Vec<(HookEnv, Vec<PathBuf>)> = Vec::new();
        let mut untrusted: Vec<super::HookApproval> = Vec::new();
        let task_hooks = match TaskHooks::load_trusted(&self.data_dir, &task.slug) {
            Ok(hooks) => hooks,
            Err(worktrees::HooksError::Untrusted { repo_root, scripts, key, print }) => {
                untrusted.push(super::HookApproval {
                    name: format!("task {}", task.slug),
                    root: repo_root,
                    scripts,
                    key,
                    print,
                });
                TaskHooks::default()
            }
            Err(e) => {
                self.set_error_note(format!("task hooks: {e}"));
                cx.notify();
                return;
            }
        };
        for m in &task.members {
            let Some(entry) = self.manager.registry.get(&m.worktree_id) else {
                continue;
            };
            let env = HookEnv {
                repo_root: entry.repo_root.clone(),
                worktree: m.path.clone(),
                branch: m.branch.clone(),
                task_slug: task.slug.clone(),
                task_id: Some(task_id.clone()),
                home_worktree: task.home_path().map(|p| p.to_path_buf()),
            };
            match HooksConfig::load_trusted(&entry.repo_root, &self.data_dir, &m.repo) {
                Ok(hooks) => {
                    if !hooks.setup.is_empty() {
                        members.push((env, hooks.setup));
                    }
                }
                Err(worktrees::HooksError::Untrusted { repo_root, scripts, key, print }) => {
                    untrusted.push(super::HookApproval {
                        name: m.repo.clone(),
                        root: repo_root,
                        scripts,
                        key,
                        print,
                    });
                }
                Err(e) => {
                    self.set_error_note(format!("hooks load {}: {e}", m.repo));
                    cx.notify();
                }
            }
        }
        // No hook runs unapproved (a repo's committed ones, its local
        // override, the task's own scripts): hold everything until the user
        // has seen what they are (`render_hook_trust`).
        if !untrusted.is_empty() {
            self.hook_trust = Some(super::HookTrustPrompt { repos: untrusted });
            self.set_note("setup is waiting for you to approve the project's hooks".into());
            cx.notify();
            return;
        }
        let has_task_setup = task_hooks.setup.is_some();
        if !has_task_setup && members.is_empty() {
            return;
        }
        // Prefer a plain shell tab so setup output isn't mixed into an agent.
        let pane_key = r.key.clone();
        // Opening that shell makes it the active tab; remembered so an agent
        // that was in front can be put back.
        let active_before = self.panes.get(&pane_key).map(|p| p.active);
        if self.panes.get(&pane_key).is_none_or(|p| {
            !p.tabs
                .iter()
                .any(|t| t.agent.is_none() && matches!(t.content, TabContent::Terminal(_)))
        }) {
            self.open_tab(TabKind::Shell, window, cx);
        }
        let Some(pane) = self.panes.get_mut(&pane_key) else {
            return;
        };
        let Some(tab) = pane
            .tabs
            .iter()
            .find(|t| t.agent.is_none() && matches!(t.content, TabContent::Terminal(_)))
            .map(|t| t.id)
        else {
            return;
        };
        // Keep the agent in front when the pane has one (a coordinator opens
        // on its agent): setup output is a tab away, and the note says so.
        // Only an agent-less pane switches to the setup shell.
        let agent_before =
            active_before.filter(|a| pane.tabs.iter().any(|t| t.id == *a && t.agent.is_some()));
        let front = match agent_before {
            Some(agent) => agent,
            None if pane.tabs.iter().any(|t| t.agent.is_some()) => pane
                .tabs
                .iter()
                .filter(|t| t.agent.is_some())
                .map(|t| t.id)
                .min()
                .unwrap_or(tab),
            None => tab,
        };
        pane.active = front;
        self.save_panes(cx);
        self.focus_active_pane(window, cx);

        if !self.has_tmux {
            // No visible session to drive — run once and report.
            let mut errors = Vec::new();
            let task_dir = self.data_dir.join("tasks").join(&task.slug);
            let _ = std::fs::create_dir_all(&task_dir);
            if let Err(e) =
                task_hooks.run_setup(self.manager.git().runner(), &task_dir, &member_paths)
            {
                errors.push(format!("task setup: {e}"));
            }
            for m in &task.members {
                let Some(entry) = self.manager.registry.get(&m.worktree_id) else {
                    continue;
                };
                let env = HookEnv {
                    repo_root: entry.repo_root.clone(),
                    worktree: m.path.clone(),
                    branch: m.branch.clone(),
                    task_slug: task.slug.clone(),
                    task_id: Some(task_id.clone()),
                    home_worktree: task.home_path().map(|p| p.to_path_buf()),
                };
                if let Ok(hooks) =
                    HooksConfig::load_trusted(&entry.repo_root, &self.data_dir, &m.repo)
                    && let Err(e) = hooks.run_setup(self.manager.git().runner(), &env)
                {
                    errors.push(format!("setup {}: {e}", m.repo));
                }
            }
            let failed = !errors.is_empty();
            self.set_note_as(
                if failed { errors.join("; ") } else { "setup finished".into() },
                failed,
            );
            cx.notify();
            return;
        }

        let runner_path = self
            .data_dir
            .join("tasks")
            .join(&task.slug)
            .join(".setup-run.sh");
        if let Err(e) = write_visible_setup_runner(
            &runner_path,
            task_hooks.setup.as_deref(),
            &member_paths,
            &members,
        ) {
            self.set_error_note(format!("write setup runner: {e}"));
            cx.notify();
            return;
        }
        let invoke = visible_setup_shell_line(&runner_path);

        let session = crate::tmux::session_name(&pane_key, tab);
        self.set_note("running setup… (see shell)".into());
        cx.notify();

        cx.spawn_in(window, async move |view, cx| {
            // The shell tab creates its tmux session asynchronously.
            let typed = cx
                .background_spawn(async move { crate::tmux::send_keys_when_live(&session, &invoke) })
                .await;

            let _ = view.update(cx, |ws, cx| {
                if typed {
                    ws.set_note("setup finished (see shell)".into());
                } else {
                    ws.set_error_note("setup didn't start: couldn't type into its shell tab".into());
                }
                cx.notify();
            });
        })
        .detach();
    }
}
