//! The new-task dialog, creating a task's worktrees, and running their
//! setup hooks visibly in a shell tab.

use super::*;

impl HarnessWorkspace {
    /// Include or exclude a project in the pending new-task membership.
    /// Keeps at least one member; demoting home promotes the first remaining.
    pub(crate) fn toggle_new_task_repo(&mut self, name: &str, cx: &mut Context<Self>) {
        let repos = crate::workspace::factory::repos_after_click(
            &self.new_task_repos,
            name,
            self.new_task_single_project(),
        );
        if repos == self.new_task_repos {
            return;
        }
        self.new_task_repos = repos;
        // Home is the first ticked project: the only one, or, with two or
        // more, the one recorded (the coordinator leads, so none is picked).
        self.new_task_home = self.new_task_repos[0].clone();
        self.new_target_repo = self.new_task_home.clone();
        // GitHub issues are the chosen projects'.
        self.github_search(cx);
        cx.notify();
    }

    /// Open New Task's dropdown `menu`, or (`None`) close the open one. A
    /// list opens with its highlight on its first chosen row.
    pub(crate) fn set_new_task_menu(&mut self, menu: Option<NewTaskMenu>, cx: &mut Context<Self>) {
        let first = menu.map_or(0, |m| self.new_task_menu_chosen(m));
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        if dialog.menu == menu {
            return;
        }
        dialog.menu = menu;
        dialog.menu_highlight = first;
        cx.notify();
    }

    /// The rows of New Task's dropdown `menu`, in order.
    pub(crate) fn new_task_menu_len(&self, menu: NewTaskMenu) -> usize {
        match menu {
            NewTaskMenu::Projects => self.data.repos.len(),
            NewTaskMenu::Workflow => self.factory.workflows.len(),
            NewTaskMenu::Agent => self.new_task_primary_choices().len(),
            NewTaskMenu::ReviewAgent => self.new_task_review_choices().len(),
        }
    }

    /// The first chosen row of `menu`, else its first.
    fn new_task_menu_chosen(&self, menu: NewTaskMenu) -> usize {
        let Some(dialog) = self.new_task.as_ref() else {
            return 0;
        };
        let at = match menu {
            NewTaskMenu::Projects => self.data.repos.iter().position(|r| self.new_task_repos.contains(&r.name)),
            NewTaskMenu::Workflow => self.factory.workflows.iter().position(|w| w.name == dialog.workflow),
            NewTaskMenu::Agent => {
                let agent = self.new_task_run_agent();
                self.new_task_primary_choices().iter().position(|k| Some(k) == agent.as_ref())
            }
            NewTaskMenu::ReviewAgent => self
                .new_task_review_choices()
                .iter()
                .position(|(choice, _)| *choice == dialog.review_agent),
        };
        at.unwrap_or(0)
    }

    /// The Review agent dropdown's choices: who reviews, and its label.
    /// Every agent turned on in Settings, custom ones too.
    pub(crate) fn new_task_review_choices(&self) -> Vec<(Option<String>, String)> {
        crate::workspace::factory::review_agent_options(&enabled_agents(&self.prefs))
    }

    /// Why the factory cannot run a stage on `kind`, shown beside it in the
    /// Agent and Review agent dropdowns, which list it but do not pick it.
    pub(crate) fn new_task_agent_unavailable(&self, kind: &AgentKind) -> Option<&'static str> {
        use crate::workspace::factory::{agent_on_path, agent_unavailable};
        agent_unavailable(kind, agent_on_path(kind), self.has_command_override(kind))
    }

    /// The Agent dropdown's choices: every agent turned on in Settings,
    /// custom ones too. Those the factory cannot run are shown unavailable.
    pub(crate) fn new_task_primary_choices(&self) -> Vec<AgentKind> {
        crate::workspace::factory::primary_agent_options(&enabled_agents(&self.prefs))
    }

    /// The Agent dropdown's choices the factory can run a stage on.
    pub(crate) fn new_task_runnable_agents(&self) -> Vec<AgentKind> {
        self.new_task_primary_choices()
            .into_iter()
            .filter(|k| self.new_task_agent_unavailable(k).is_none())
            .collect()
    }

    /// The agent the open dialog's factory run would run on: the chosen
    /// workflow's own, else the Agent dropdown's pick, else the default
    /// agent, as before the dropdown.
    pub(crate) fn new_task_run_agent(&self) -> Option<AgentKind> {
        let dialog = self.new_task.as_ref()?;
        let fixed = self.new_task_workflow().and_then(crate::workspace::factory::fixed_task_agent);
        crate::workspace::factory::new_task_run_agent(
            fixed,
            dialog.primary_agent.as_ref(),
            &self.new_task_runnable_agents(),
            default_enabled_agent(&self.prefs),
        )
    }

    /// ↑/↓ in the open dropdown list: the highlight moves, wrapping round.
    pub(crate) fn step_new_task_menu(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.new_task.as_ref().and_then(|d| d.menu) else {
            return;
        };
        let n = self.new_task_menu_len(menu);
        if let Some(dialog) = self.new_task.as_mut()
            && n > 0
        {
            let at = dialog.menu_highlight.min(n - 1);
            dialog.menu_highlight = if down { (at + 1) % n } else { (at + n - 1) % n };
            cx.notify();
        }
    }

    /// A pick in the open dropdown's list, row `index` or (`None`) the
    /// highlighted one. A project is ticked or unticked and the list stays
    /// open; anything else is chosen and the list closes (a factory run's
    /// one project too).
    pub(crate) fn pick_new_task_menu(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(dialog) = self.new_task.as_mut() else {
            return;
        };
        let Some(menu) = dialog.menu else {
            return;
        };
        let index = index.unwrap_or(dialog.menu_highlight);
        dialog.menu_highlight = index;
        let close = match menu {
            NewTaskMenu::Projects => {
                let Some(name) = self.data.repos.get(index).map(|r| r.name.clone()) else {
                    return;
                };
                let single = self.new_task_single_project();
                self.toggle_new_task_repo(&name, cx);
                single
            }
            NewTaskMenu::Workflow => {
                let Some(name) = self.factory.workflows.get(index).map(|w| w.name.clone()) else {
                    return;
                };
                self.pick_new_task_workflow(&name, cx);
                true
            }
            // An agent the factory cannot run is listed, not picked.
            NewTaskMenu::Agent => {
                let Some(kind) = self.new_task_primary_choices().into_iter().nth(index) else {
                    return;
                };
                if self.new_task_agent_unavailable(&kind).is_some() {
                    return;
                }
                self.pick_new_task_primary_agent(kind, cx);
                true
            }
            NewTaskMenu::ReviewAgent => {
                let Some((choice, _)) = self.new_task_review_choices().into_iter().nth(index) else {
                    return;
                };
                let named = choice.as_deref().filter(|c| *c != "same").map(AgentKind::from);
                if named.is_some_and(|k| self.new_task_agent_unavailable(&k).is_some()) {
                    return;
                }
                self.pick_new_task_review_agent(choice, cx);
                true
            }
        };
        if close {
            self.set_new_task_menu(None, cx);
        }
    }

    /// Open the dialog as a "New worktree" form for `repo` — the PROJECTS
    /// row's `+`. It makes a plain worktree of that project, no task
    /// ([`Self::create_plain_worktree_named`]), so it is listed under the
    /// project; the form asks only for a name and a branch (no brief,
    /// ticket or factory run: those are a task's).
    pub(crate) fn open_new_task_for_repo(
        &mut self,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.data.repos.iter().any(|r| r.name == repo) {
            return;
        }
        self.open_new_task_with(Some(repo.to_string()), window, cx);
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.name.update(cx, |e, cx| {
                e.set_placeholder_text("worktree name…", window, cx)
            });
            // The name first: the form has no ticket field.
            window.focus(&dialog.name.focus_handle(cx), cx);
        }
    }

    /// Open the centered new-task dialog (TASKS `+`).
    pub(crate) fn open_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task_with(None, window, cx);
    }

    /// Open New Task with `repo` the one project chosen: a Tasks panel
    /// project card's `+`. Not the New worktree form of
    /// [`Self::open_new_task_for_repo`]. Nothing for a repo the app doesn't
    /// have (archived or removed).
    pub(crate) fn open_new_task_in_project(
        &mut self,
        repo: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.data.repos.iter().any(|r| r.name == repo) {
            return;
        }
        self.new_task_repos = vec![repo.to_string()];
        self.new_task_home = repo.to_string();
        self.new_target_repo = repo.to_string();
        self.open_new_task(window, cx);
    }

    /// Open the dialog as New Task, or (`worktree_for`) as a project's New
    /// worktree form, which searches no tickets or issues: it shows no
    /// picker ([`super::github_issues::tickets_searched`]).
    fn open_new_task_with(
        &mut self,
        worktree_for: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                {
                    // A refused name is said until it changes.
                    dialog.name_refusal = None;
                    if !editor.read(cx).text(cx).trim().is_empty() {
                        dialog.name_required = false;
                    }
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
            e.set_placeholder_text("Search tickets, ENG-123 or #123", window, cx);
            e
        });
        let ticket_sub = cx.subscribe(&ticket_query, |ws, _, event, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                ws.linear_search(cx);
                ws.github_search(cx);
            }
        });
        // With a ticket source, the ticket comes first (it names the task and
        // fills the brief); otherwise, and in a worktree form, the name.
        let first = if self.ticket_sources() && worktree_for.is_none() {
            &ticket_query
        } else {
            &name
        };
        window.focus(&first.focus_handle(cx), cx);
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
            name_refusal: None,
            brief,
            branch,
            auto_branch_shown: auto,
            _field_subs: [name_sub, brief_sub, branch_sub],
            worktree_for,
            factory: false,
            factory_brief_required: false,
            workflow,
            factory_refusal: None,
            approvals: std::collections::BTreeMap::new(),
            review_agent: None,
            primary_agent: None,
            step: Default::default(),
            brief_images: Vec::new(),
            brief_image_notes: Vec::new(),
            pasted_images: 0,
            ticket_query,
            _ticket_sub: ticket_sub,
            picked: None,
            menu: None,
            menu_press: None,
            menu_highlight: 0,
        });
        self.edit = None;
        self.menu = None;
        // The tickets with the factory label, listed as the dialog opens;
        // nothing from the last time, as a signed-out Linear doesn't search.
        self.linear.results.clear();
        self.linear.note = None;
        self.linear.highlight = 0;
        // Blockers may have moved on since the dialog was last open.
        self.linear.blockers.clear();
        // Cleared here too, as the search skips it while gh is signed out.
        self.github.reset();
        self.linear_search(cx);
        // The sign-in may have gone since launch (another instance, an
        // older build): say so here, where its tickets are missed.
        self.linear_check_signed_in(cx);
        self.github_search(cx);
        // gh may have been offline at launch or signed in since; once it
        // reads as ready, the check searches the dialog itself.
        self.github_check_ready(cx);
        cx.notify();
    }

    pub(crate) fn close_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_task = None;
        self.github.reset();
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Whether the open New Task dialog offers "Run as factory": exactly one
    /// project ticked in the picker and a default agent the factory can
    /// drive — the kind `create_named` uses. Never on a project's plain
    /// worktree form: a factory run is a task's.
    pub(crate) fn new_task_factory_offered(&self) -> bool {
        let Some(dialog) = self.new_task.as_ref() else {
            return false;
        };
        if dialog.worktree_for.is_some() {
            return false;
        }
        let kind = default_enabled_agent(&self.prefs);
        let overridden = kind.as_ref().is_some_and(|k| self.has_command_override(k));
        crate::workspace::factory::factory_offered(self.new_task_repos.len(), kind.as_ref(), overridden)
            || (self.new_task_repos.len() == 1 && self.factory.workflows.iter().any(|workflow| {
                crate::workspace::factory::fixed_task_agent(workflow).is_some_and(|agent| {
                    self.workflow_task_agent(&workflow.name, Some(&agent)).is_ok()
                })
            }))
    }

    /// Tick or untick "Run as factory".
    /// Whether New Task's project list picks one project: a factory run is
    /// on (ticked, and offered), and the factory runs single-project tasks.
    pub(crate) fn new_task_single_project(&self) -> bool {
        self.new_task.as_ref().is_some_and(|d| d.factory) && self.new_task_factory_offered()
    }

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

    /// Pick the agent the dialog's factory run's task runs on
    /// ([`Self::new_task_primary_choices`]).
    pub(crate) fn pick_new_task_primary_agent(&mut self, kind: AgentKind, cx: &mut Context<Self>) {
        if let Some(dialog) = self.new_task.as_mut() {
            dialog.primary_agent = Some(kind);
            dialog.factory_refusal = None;
            cx.notify();
        }
    }

    /// Pick the workflow the dialog's factory run follows; its approval
    /// ticks start over from that workflow's marks.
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
        if self.new_task_workflow().and_then(crate::workspace::factory::fixed_task_agent).is_some() {
            return self.workflow_task_agent(workflow, None).err();
        }
        let Some(kind) = self.new_task_run_agent().filter(crate::workspace::factory::factory_supported) else {
            return Some("Choose a workflow with its own agents or an agent the Factory can run.".into());
        };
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
            // Selecting a workflow on the next step can fix a missing or
            // incompatible agent. Check the chosen workflow on Create.
            if self.factory.workflows.iter().any(|bp| crate::workspace::factory::fixed_task_agent(bp).is_some()) {
                return None;
            }
            // The Agent dropdown on the next step can fix it too: Next stops
            // only when no agent offered there would start the run.
            let refusal = |kind: &AgentKind| {
                crate::workspace::factory::factory_next_refusal(
                    &self.factory.workflows,
                    &dialog.workflow,
                    kind,
                    dialog.review_agent.as_deref(),
                    &crate::workspace::factory::agent_on_path,
                    &|k| self.has_command_override(k),
                )
            };
            let kind = self.new_task_run_agent()?;
            let said = refusal(&kind)?;
            let fixable = self.new_task_runnable_agents().iter().any(|k| refusal(k).is_none());
            (!fixable).then_some(said)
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
        let run_agent = self.new_task_run_agent();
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
        // A project's worktree whose name one of its worktrees already has:
        // said under the Name field, the form left open with what was typed
        // (the registry alone knows, so nothing is created or closed).
        if let Some(repo) = &worktree_for
            && let Some(why) = plain_worktree_name_refusal(&self.manager.registry, repo, &name)
        {
            dialog.name_refusal = Some(why);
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
        // A project's plain worktree takes only its name and branch: a brief,
        // images, ticket or factory run left from a hidden field is dropped.
        let TaskExtras {
            brief,
            mut images,
            picked,
            factory,
        } = submitted_extras(
            worktree_for.is_some(),
            TaskExtras {
                brief,
                images: std::mem::take(&mut dialog.brief_images)
                    .into_iter()
                    .map(|image| image.attachment)
                    .collect(),
                picked: dialog.picked.take().map(|p| p.ticket),
                factory,
            },
        );
        // A picked ticket's or issue's text goes with the task like an image.
        if let Some(p) = &picked {
            images.push(p.attachment());
        }
        self.new_task = None;
        self.github.reset();
        // A PROJECTS row's `+`: a plain worktree of that project, no task.
        if let Some(repo) = worktree_for {
            self.create_plain_worktree_named(&repo, &name, branch.as_deref(), window, cx);
            return;
        }
        let blueprint = self.factory.workflows.iter().find(|bp| factory && bp.name == workflow);
        // A factory run's task runs on the agent its workflow step settled
        // (the workflow's own, the pick or the default); a plain task on the
        // default, as `create_named` picks it.
        let agent = blueprint.and(run_agent);
        let task_id = self.create_named(&name, &brief, &images, branch.as_deref(), agent,
            blueprint.is_some_and(|bp| bp.question_stage.is_some()), window, cx);
        // Armed only now, after creation opened the task: a multi-project
        // task's coordinator gets it when Start agents settles which agent
        // it runs, and a single project's first agent tab starts on it. A
        // factory run's stages carry the brief in their own prompts.
        if !factory
            && !brief.is_empty()
            && let Some(tid) = &task_id
        {
            self.brief_pending.insert(tid.clone());
        }
        // The task keeps its ticket or issue, and none from the other source
        // (a re-created task of the same name does not inherit one), for the
        // run's comments.
        let mut ticket_lost = None;
        if let Some(slug) = task_id.as_ref().and_then(|id| self.task_store.get(id)).map(|t| t.slug.clone()) {
            use crate::workspace::linear::Picked;
            let tasks_root = self.data_dir.join("tasks");
            let linear = match &picked {
                Some(Picked::Linear(t)) => Some(crate::workspace::linear::ticket_ref(t)),
                _ => None,
            };
            let github = match &picked {
                Some(Picked::GitHub { issue, repo_dir }) => Some(worktrees::GithubIssueRef {
                    repo: issue.repo.clone(),
                    number: issue.number,
                    url: issue.url.clone(),
                    repo_dir: repo_dir.clone(),
                }),
                _ => None,
            };
            // Each written on its own: one failing doesn't keep the other's
            // stale file.
            let written = [
                (linear.is_some(), "Linear ticket", worktrees::write_task_linear(&tasks_root, &slug, linear.as_ref())),
                (github.is_some(), "GitHub issue", worktrees::write_task_github(&tasks_root, &slug, github.as_ref())),
            ];
            for (was_picked, what, result) in written {
                if let Err(e) = result {
                    log::warn!("could not keep the task's {what}: {e}");
                    // Said after the run starts, so its own note doesn't hide
                    // it; only the picked one's loss is worth saying.
                    if was_picked && let Some(p) = &picked {
                        ticket_lost = Some(format!(
                            "Created ‘{name}’, but couldn't keep its {what} ({e}): {} won't get the run's comments.",
                            p.label()
                        ));
                    }
                }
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

    /// Create a plain worktree of project `repo` (a PROJECTS row's `+`): no
    /// task, so it is listed under the project, not TASKS. Named, branched
    /// and based as `create_named` would a one-project task's member, with
    /// the same default agent; then selected (its pane opens as any
    /// worktree's does) and its setup hooks run in the shell. Returns the
    /// worktree's id, or `None` when nothing was created.
    pub(crate) fn create_plain_worktree_named(
        &mut self,
        repo: &str,
        name: &str,
        branch: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let Some(project) = self.data.repos.iter().find(|r| r.name == repo) else {
            self.set_error_note(format!("create failed: project {repo} is gone"));
            cx.notify();
            return None;
        };
        // Prefer an enabled local agent; never invent OpenCode when it's off.
        let agent_kind = default_enabled_agent(&self.prefs).unwrap_or(AgentKind::OpenCode);
        let req = plain_worktree_request(
            &project.name,
            &project.repo_root,
            &project.compare_ref,
            name,
            branch,
            now_stamp(),
            agent_kind,
        );
        match create_plain_worktree(&mut self.manager, req, name) {
            Ok(id) => {
                self.set_note(format!("created worktree {name}"));
                self.refresh(window, cx);
                self.select(Selection::Worktree(id.clone()), window, cx);
                // Plain worktrees get no environments.
                self.run_visible_setup_hooks(false, window, cx);
                Some(id)
            }
            Err(note) => {
                self.set_error_note(note);
                cx.notify();
                None
            }
        }
    }

    /// Create a task from a name, optional brief (and its attached `images`),
    /// and optional branch override. An empty branch uses `feat/{name_slug}`.
    /// Returns the new task's id, or `None` when nothing was created.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_named(
        &mut self,
        name: &str,
        brief: &str,
        images: &[worktrees::Attachment],
        branch: Option<&str>,
        agent: Option<AgentKind>,
        setup_in_factory: bool,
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
        let agent_kind = agent.or_else(|| default_enabled_agent(&self.prefs)).unwrap_or(AgentKind::OpenCode);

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
                // With its projects' Start with the task switches on, its
                // environments start once setup succeeds.
                if !setup_in_factory {
                    self.run_visible_setup_hooks(true, window, cx);
                }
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

    /// Run the selection's setup hooks in the visible shell tab: a task's own
    /// setup and each member's project scripts, or, for a project's plain
    /// worktree (no task), that project's scripts.
    ///
    /// Waits for the tmux session (the shell tab is created async by select)
    /// then sends each command so stdout/stderr appear in the terminal. Without
    /// tmux, falls back to a silent runner and surfaces the result in the note.
    ///
    /// With `autostart` (a task just created or restored), the members whose
    /// project has Start with the task on start their environments once
    /// setup exits 0 (`task_env::autostart_decision`).
    pub(crate) fn run_visible_setup_hooks(
        &mut self,
        autostart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(r) = self.resolve() else { return };
        let auto: Vec<String> = match (&r.task_id, autostart) {
            (Some(tid), true) => self
                .task_store
                .get(tid)
                .cloned()
                .map(|t| self.env_autostart_members(&t))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut auto_task = r.task_id.clone().filter(|_| !auto.is_empty());
        let mut untrusted: Vec<super::HookApproval> = Vec::new();
        // The task's folder (its setup script's cwd) and own hooks with the
        // bytes their approval read, the app-only folder for the runner,
        // its status and the script copies, and each worktree's repo with
        // its hook env.
        let (task_dir, task_hooks, task_bytes, member_paths, files, targets) = match r.task_id.clone() {
            Some(task_id) => {
                let Some(task) = self.task_store.get(&task_id).cloned() else {
                    return;
                };
                let (task_hooks, task_bytes) = match TaskHooks::load_trusted_bytes(&self.data_dir, &task.slug) {
                    Ok(loaded) => loaded,
                    Err(worktrees::HooksError::Untrusted { repo_root, review, key, print, .. }) => {
                        untrusted.push(super::HookApproval {
                            name: format!("task {}", task.slug),
                            root: repo_root,
                            review: *review,
                            allow_unshown: false,
                            key,
                            print,
                        });
                        (TaskHooks::default(), worktrees::ScriptBytes::default())
                    }
                    Err(e) => {
                        self.set_error_note(format!("task hooks: {e}"));
                        cx.notify();
                        return;
                    }
                };
                let targets: Vec<(String, HookEnv)> = task
                    .members
                    .iter()
                    .filter_map(|m| {
                        let entry = self.manager.registry.get(&m.worktree_id)?;
                        Some((
                            m.repo.clone(),
                            HookEnv {
                                repo_root: entry.repo_root.clone(),
                                worktree: m.path.clone(),
                                branch: m.branch.clone(),
                                task_slug: task.slug.clone(),
                                task_id: Some(task_id.clone()),
                                home_worktree: task.home_path().map(|p| p.to_path_buf()),
                            },
                        ))
                    })
                    .collect();
                let tasks_root = self.data_dir.join("tasks");
                let task_dir = worktrees::task_coordinator_dir(&tasks_root, &task.slug);
                let files = SetupFiles::task(&tasks_root, &task.slug);
                (Some(task_dir), task_hooks, task_bytes, task.member_paths(), files, targets)
            }
            // A project's plain worktree: no task hooks, no task folder. Its
            // env is the one its teardown gets (lifecycle's task-less plan).
            None => {
                let Selection::Worktree(id) = &self.selection else {
                    return;
                };
                let Some(entry) = self
                    .manager
                    .registry
                    .get(id)
                    .filter(|e| e.task_id.is_none() && r.key == *id)
                else {
                    return;
                };
                let env = HookEnv {
                    repo_root: entry.repo_root.clone(),
                    worktree: entry.path.clone(),
                    branch: entry.branch.clone(),
                    task_slug: entry.task_slug.clone(),
                    task_id: None,
                    home_worktree: None,
                };
                let files = SetupFiles::plain(&self.data_dir, id);
                let no_bytes = worktrees::ScriptBytes::default();
                (None, TaskHooks::default(), no_bytes, Vec::new(), files, vec![(entry.repo.clone(), env)])
            }
        };

        // Each member's approved setup scripts, with the bytes the approval
        // check read: those bytes are what runs.
        let mut members: Vec<(String, HookEnv, Vec<PathBuf>, worktrees::ScriptBytes)> = Vec::new();
        // A member whose hooks did not load: the task's setup is not known
        // whole, so no environment starts with it.
        let mut config_failed = false;
        for (repo, env) in &targets {
            match HooksConfig::load_trusted_bytes(&env.repo_root, &self.data_dir, repo) {
                Ok((hooks, bytes)) => {
                    if !hooks.setup.is_empty() {
                        members.push((repo.clone(), env.clone(), hooks.setup, bytes));
                    }
                }
                Err(worktrees::HooksError::Untrusted { repo_root, review, key, print, .. }) => {
                    // Only start or stop scripts and none starting with the
                    // task: nothing runs now or at archive, and Start asks
                    // for itself.
                    let no_setup = HooksConfig::load(&env.repo_root, &self.data_dir, repo)
                        .is_ok_and(|c| c.setup.is_empty() && c.teardown.is_empty());
                    if no_setup && !auto.contains(repo) {
                        continue;
                    }
                    untrusted.push(super::HookApproval {
                        name: repo.clone(),
                        root: repo_root,
                        review: *review,
                        allow_unshown: false,
                        key,
                        print,
                    });
                }
                Err(e) => {
                    config_failed = true;
                    self.set_error_note(format!("hooks load {repo}: {e}"));
                    cx.notify();
                }
            }
        }
        if config_failed && let Some(tid) = auto_task.take() {
            self.env_autostart(&tid, auto.clone(), task_env::SetupOutcome::ConfigError, None, window, cx);
        }
        // No hook runs unapproved (a repo's committed ones, its local
        // override, the task's own scripts): hold everything until the user
        // has seen what they are (`render_hook_trust`).
        if !untrusted.is_empty() {
            let setup = super::HookTrustPrompt {
                repos: untrusted,
                then: super::AfterTrust::Setup {
                    autostart,
                    starts: auto_task.is_some(),
                },
            };
            super::environments::ask_for_setup(&mut self.hook_trust, &mut self.hook_trust_waiting, setup);
            self.set_note("setup is waiting for you to approve the project's hooks".into());
            cx.notify();
            return;
        }
        let has_task_setup = task_hooks.setup.is_some();
        if !has_task_setup && members.is_empty() {
            if let Some(tid) = &auto_task {
                self.env_autostart(tid, auto, task_env::SetupOutcome::NoSetup, None, window, cx);
            }
            return;
        }
        // Only the approved bytes run, from copies in a folder only the
        // app writes: an edit to a script after its check never runs.
        let (task_hooks, members) = match files.copy_scripts(&task_hooks, &task_bytes, &members) {
            Ok(copies) => copies,
            Err(e) => {
                self.set_error_note(format!("setup didn't start: {e}"));
                if let Some(tid) = &auto_task {
                    let setup = task_env::SetupOutcome::ConfigError;
                    self.env_autostart(tid, auto, setup, None, window, cx);
                }
                cx.notify();
                return;
            }
        };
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
            if let Some(task_dir) = &task_dir {
                let _ = os_compat::private_fs::create_private_dirs(task_dir);
                if let Err(e) =
                    task_hooks.run_setup(self.manager.git().runner(), task_dir, &member_paths)
                {
                    errors.push(format!("task setup: {e}"));
                }
            }
            for (repo, env, scripts) in &members {
                let copies = HooksConfig {
                    setup: scripts.iter().map(|s| s.copy.clone()).collect(),
                    ..Default::default()
                };
                if let Err(e) = copies.run_setup(self.manager.git().runner(), env) {
                    errors.push(format!("setup {repo}: {e}"));
                }
            }
            let failed = !errors.is_empty();
            self.set_note_as(
                if failed { errors.join("; ") } else { "setup finished".into() },
                failed,
            );
            // Environments need tmux: the switch starts nothing here.
            if let Some(tid) = &auto_task {
                let setup = task_env::SetupOutcome::Exited(i32::from(failed));
                self.env_autostart(tid, auto, setup, None, window, cx);
            }
            cx.notify();
            return;
        }

        // Setup's exit status, for the environments waiting on it: in the
        // task's app-only folder, never one an agent works in.
        let mut done_file = auto_task.as_ref().and(files.exit.clone());
        // A status left by an earlier setup must never end this one's wait:
        // one that cannot be cleared starts nothing with the task.
        if let Some(done) = &done_file
            && let Err(e) = std::fs::remove_file(done)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            self.set_error_note(format!(
                "environments not started with the task: the last setup status could not be cleared ({e})"
            ));
            auto_task = None;
            done_file = None;
        }
        let runner_path = files.runner.clone();
        let runs: Vec<(HookEnv, Vec<worktrees::ApprovedScript>)> =
            members.iter().map(|(_, env, scripts)| (env.clone(), scripts.clone())).collect();
        if let Err(e) = write_visible_setup_runner(
            &runner_path,
            task_hooks.setup.as_deref(),
            &member_paths,
            &runs,
            done_file.as_deref(),
        ) {
            self.set_error_note(format!("write setup runner: {e}"));
            cx.notify();
            return;
        }
        let invoke = visible_setup_shell_line(&runner_path);
        if let (Some(tid), Some(done)) = (&auto_task, done_file) {
            self.env_autostart(tid, auto, task_env::SetupOutcome::Running, Some(done), window, cx);
        }
        let typed_task = auto_task.clone();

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
                    if let Some(tid) = &typed_task {
                        ws.env_drop_pending(tid);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Archived tasks' Restore: bring `task_id`'s worktrees back from their
    /// kept branches at their old folders, off the UI thread, then pick the
    /// task up as a new one is: selected, its setup run in the shell.
    ///
    /// The git work runs through `worktrees::restore_task` (all or nothing)
    /// on copies of the task's records kept in a throwaway folder, so its
    /// saves never race the workspace's; the live records are marked active
    /// here once it succeeds.
    pub(crate) fn restore_task_action(
        &mut self,
        task_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asking = self.end_confirm.as_ref().is_some_and(|c| c.plan.id == task_id);
        if self.restoring_task.is_some() || self.ending.contains_key(&task_id) || asking {
            return;
        }
        let Some(task) = self.task_store.get(&task_id).filter(|t| t.archived).cloned() else {
            return;
        };
        let entries: Vec<worktrees::WorktreeEntry> = task
            .members
            .iter()
            .filter_map(|m| self.manager.registry.get(&m.worktree_id).cloned())
            .collect();
        let root = self.data_dir.join("worktrees");
        self.restoring_task = Some(task_id.clone());
        self.set_note(format!("restoring ‘{}’…", task.name));
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let outcome = cx
                .background_spawn(async move { restore_in_scratch(task, entries, root) })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.finish_restore(task_id, outcome, window, cx)
            });
        })
        .detach();
    }

    /// Archived's Restore for a project's plain worktree: bring `id` back
    /// from its kept branch at its old folder, off the UI thread, then pick
    /// it up as a new one is: selected, its setup run in the shell.
    pub(crate) fn restore_worktree_action(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asking = self.end_confirm.as_ref().is_some_and(|c| c.plan.id == id);
        if self.restoring_task.is_some() || self.ending.contains_key(&id) || asking {
            return;
        }
        let Some(entry) = self
            .manager
            .registry
            .get(&id)
            .filter(|e| e.archived && e.task_id.is_none())
            .cloned()
        else {
            return;
        };
        let kind = crate::workspace::ui::archived_tasks::ArchivedKind::Worktree;
        if let Some(why) = self.restore_missing_project(kind, &id) {
            self.set_error_note(why);
            cx.notify();
            return;
        }
        let root = self.data_dir.join("worktrees");
        self.restoring_task = Some(id.clone());
        self.set_note(format!("restoring ‘{}’…", entry.name));
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let outcome = cx
                .background_spawn(async move { restore_worktree_in_scratch(entry, root) })
                .await;
            let _ = view.update_in(cx, |ws, window, cx| {
                ws.finish_worktree_restore(id, outcome, window, cx)
            });
        })
        .detach();
    }

    fn finish_worktree_restore(
        &mut self,
        id: String,
        outcome: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restoring_task = None;
        let name = self
            .manager
            .registry
            .get(&id)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| id.clone());
        let marked = outcome.and_then(|()| {
            self.manager
                .registry
                .mark_active(&id)
                .map_err(|e| e.to_string())
        });
        if let Err(e) = marked {
            self.set_error_note(format!("restore ‘{name}’ failed: {e}"));
            self.check_restore_blocks(cx);
            cx.notify();
            return;
        }
        match self.manager.registry.save() {
            Ok(()) => self.set_note(format!("restored ‘{name}’")),
            Err(e) => self.set_error_note(format!("restored ‘{name}’, but couldn't save: {e}")),
        }
        self.archived_tasks = None;
        self.refresh(window, cx);
        self.select(Selection::Worktree(id), window, cx);
        self.run_visible_setup_hooks(false, window, cx);
    }

    fn finish_restore(
        &mut self,
        task_id: String,
        outcome: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restoring_task = None;
        let name = self
            .task_store
            .get(&task_id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| task_id.clone());
        // `restore_task` failed: it rolled its members back, so the task
        // stays archived; the list says again why it can't be restored.
        let marked = outcome.and_then(|()| {
            mark_task_active(&mut self.manager.registry, &mut self.task_store, &task_id)
        });
        if let Err(e) = marked {
            self.set_error_note(format!("restore ‘{name}’ failed: {e}"));
            self.check_restore_blocks(cx);
            cx.notify();
            return;
        }
        // Its folders are back and it is active in memory: it goes on as
        // restored even if saving that fails, which is said in its note.
        let saved = self
            .manager
            .registry
            .save()
            .map_err(|e| format!("registry: {e}"))
            .and_then(|()| self.task_store.save().map_err(|e| format!("tasks: {e}")));
        let multi = self.task_store.get(&task_id).is_some_and(|t| t.members.len() >= 2);
        if multi {
            self.ensure_task_broker(&task_id);
        }
        match saved {
            Ok(()) => self.set_note(format!("restored ‘{name}’")),
            Err(e) => self.set_error_note(format!("restored ‘{name}’, but couldn't save: {e}")),
        }
        // The restored task takes the screen.
        self.archived_tasks = None;
        // Its PR watch picks up again through refresh.
        self.refresh(window, cx);
        self.select(
            Selection::Task {
                task_id: task_id.clone(),
                member_id: None,
            },
            window,
            cx,
        );
        // Restored, it starts its environments as a new task does.
        self.run_visible_setup_hooks(true, window, cx);
        // Its factory runs were kept as history; the board shows them live.
        self.reload_factory_board(cx);
    }
}

/// Restore `task` (archived, with its members' registry `entries`) through
/// `worktrees::restore_task`, on copies of its records in a throwaway folder:
/// the git work is real (worktrees at their old paths, rolled back on a
/// failure), the saves are not. Its git runs with prompts off and its
/// network git (`ls-remote`, fetch) bounded ([`DeadlineRunner::restore`]),
/// so a dead remote fails instead of holding the restore forever.
/// Blocking: run off-thread.
///
/// [`DeadlineRunner::restore`]: crate::workspace::factory::DeadlineRunner::restore
fn restore_in_scratch(
    task: worktrees::Task,
    entries: Vec<worktrees::WorktreeEntry>,
    worktrees_root: PathBuf,
) -> Result<(), String> {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut registry = Registry::new_at(scratch.path().join("worktrees.json"));
    for entry in entries {
        registry.add(entry).map_err(|e| e.to_string())?;
    }
    let mut store = TaskStore::new_at(scratch.path().join("tasks.json"));
    let task_id = task.id.clone();
    store.add(task).map_err(|e| e.to_string())?;
    let runner = crate::workspace::factory::DeadlineRunner::restore();
    let mut manager = Manager::new(registry, GitWorktrees::new(runner), worktrees_root);
    worktrees::restore_task(&mut manager, &mut store, &task_id).map_err(|e| e.to_string())
}

/// Restore archived plain worktree `entry` through `Manager::restore`, on a
/// copy of its record in a throwaway folder, as [`restore_in_scratch`] does a
/// task's: the git work is real, the save is not. Blocking: run off-thread.
fn restore_worktree_in_scratch(
    entry: worktrees::WorktreeEntry,
    worktrees_root: PathBuf,
) -> Result<(), String> {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let id = entry.id.clone();
    let mut registry = Registry::new_at(scratch.path().join("worktrees.json"));
    registry.add(entry).map_err(|e| e.to_string())?;
    let runner = crate::workspace::factory::DeadlineRunner::restore();
    let mut manager = Manager::new(registry, GitWorktrees::new(runner), worktrees_root);
    manager.restore(&id).map_err(|e| e.to_string())
}

/// Record a restored task as active in memory: its archived members, and
/// the task, no longer stamped archived. The caller saves both.
fn mark_task_active(
    registry: &mut Registry,
    store: &mut TaskStore,
    task_id: &str,
) -> Result<(), String> {
    let task = store
        .get(task_id)
        .cloned()
        .ok_or_else(|| format!("task {task_id} is gone"))?;
    for m in &task.members {
        if registry.get(&m.worktree_id).is_some_and(|e| e.archived) {
            registry.mark_active(&m.worktree_id).map_err(|e| e.to_string())?;
        }
    }
    store.mark_active(task_id).map_err(|e| e.to_string())?;
    store.set_archived_at(task_id, None).map_err(|e| e.to_string())
}

/// What a submitted New Task form carries besides its name and branch: the
/// brief, its images, a picked ticket or issue, and "Run as factory".
#[derive(Debug)]
pub(crate) struct TaskExtras<T> {
    pub(crate) brief: String,
    pub(crate) images: Vec<worktrees::Attachment>,
    pub(crate) picked: Option<T>,
    pub(crate) factory: bool,
}

/// The extras a submit acts on. A task keeps them all. A project's plain
/// worktree (the form opened from a PROJECTS row's `+`) keeps none: its form
/// shows only the name and branch, so nothing typed, dropped or picked while
/// those fields were hidden rides along.
pub(crate) fn submitted_extras<T>(worktree_mode: bool, extras: TaskExtras<T>) -> TaskExtras<T> {
    if worktree_mode {
        TaskExtras {
            brief: String::new(),
            images: Vec::new(),
            picked: None,
            factory: false,
        }
    } else {
        extras
    }
}

/// The [`worktrees::CreateRequest`] for a project's plain worktree named
/// `name`: the slug, default branch (`feat/{slug}`) and base ref
/// `create_named` gives a one-project task's member.
pub(crate) fn plain_worktree_request(
    repo: &str,
    repo_root: &Path,
    compare_ref: &str,
    name: &str,
    branch: Option<&str>,
    created_at: String,
    agent_kind: AgentKind,
) -> worktrees::CreateRequest {
    let task_slug = task_name_slug(name);
    let branch = branch
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("feat/{task_slug}"));
    worktrees::CreateRequest {
        repo: repo.to_string(),
        repo_root: repo_root.to_path_buf(),
        task_slug,
        branch,
        base_ref: Some(compare_ref.to_string()),
        created_at,
        agent_kind,
    }
}

/// Why a plain worktree named `name` can't be made in project `repo`: a
/// registered worktree of the project already has its name (its slug),
/// live or archived: as its id, or as its display name after a rename.
/// Needs no git, so the New worktree form can say it before it closes.
pub(crate) fn plain_worktree_name_refusal(
    registry: &Registry,
    repo: &str,
    name: &str,
) -> Option<String> {
    let slug = task_name_slug(name);
    let taken = registry
        .get(&worktrees::WorktreeEntry::id_for(repo, &slug))
        .or_else(|| {
            registry
                .entries()
                .iter()
                .find(|e| e.repo == repo && task_name_slug(&e.name) == slug)
        })?;
    Some(if taken.archived {
        format!(
            "An archived worktree is already named ‘{}’: restore or delete it from Archived first.",
            taken.name
        )
    } else {
        format!("A worktree named ‘{}’ already exists in {}.", taken.name, taken.repo)
    })
}

/// Create a project's plain worktree: no task. Refuses a name a registered
/// worktree of the project already has (live or archived) and a branch that
/// already exists (as task creation does), then registers it under the typed
/// `name` and saves the registry. Returns the new worktree's id, or the
/// note to show.
pub(crate) fn create_plain_worktree<R: worktrees::CommandRunner>(
    manager: &mut Manager<R>,
    req: worktrees::CreateRequest,
    name: &str,
) -> Result<String, String> {
    // The same name (its slug) as one already registered: said plainly, and
    // before git, rather than as the registry's duplicate-id error after it.
    if let Some(refusal) = plain_worktree_name_refusal(&manager.registry, &req.repo, name) {
        return Err(refusal);
    }
    if manager
        .git()
        .ref_exists(&req.repo_root, &format!("refs/heads/{}", req.branch))
    {
        return Err(format!(
            "create failed: branch {:?} already exists in {}",
            req.branch, req.repo
        ));
    }
    let id = manager
        .create(req)
        .map_err(|e| format!("create failed: {e}"))?;
    // The worktree is made and saved; a name that doesn't stick leaves it
    // listed under its slug.
    let named = manager
        .registry
        .rename(&id, name)
        .map_err(|e| e.to_string())
        .and_then(|()| manager.registry.save().map_err(|e| e.to_string()));
    if let Err(e) = named {
        log::warn!("could not name worktree {id} {name:?}: {e}");
    }
    Ok(id)
}

#[cfg(test)]
mod plain_worktree_tests {
    use super::*;

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A repo on `main` with one commit, and a manager whose registry saves
    /// to `<tmp>/registry.json` and whose worktrees go under `<tmp>/wt`.
    fn repo_and_manager(tmp: &Path) -> (PathBuf, Manager<SystemRunner>) {
        let repo = tmp.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        git_in(&repo, &["add", "a"]);
        git_in(&repo, &["commit", "-qm", "base"]);
        let manager = Manager::new(
            Registry::new_at(tmp.join("registry.json")),
            GitWorktrees::new(SystemRunner),
            tmp.join("wt"),
        );
        (repo, manager)
    }

    fn extras() -> TaskExtras<&'static str> {
        TaskExtras {
            brief: "do the thing".into(),
            images: vec![worktrees::Attachment::File(PathBuf::from("/tmp/shot.png"))],
            picked: Some("ENG-1"),
            factory: true,
        }
    }

    #[test]
    fn a_plain_worktree_submits_no_brief_images_ticket_or_factory() {
        let kept = submitted_extras(true, extras());
        assert_eq!(kept.brief, "");
        assert!(kept.images.is_empty());
        assert_eq!(kept.picked, None);
        assert!(!kept.factory);
    }

    #[test]
    fn a_task_submits_all_its_extras() {
        let kept = submitted_extras(false, extras());
        assert_eq!(kept.brief, "do the thing");
        assert_eq!(kept.images.len(), 1);
        assert_eq!(kept.picked, Some("ENG-1"));
        assert!(kept.factory);
    }

    #[test]
    fn the_request_uses_the_names_slug_and_the_default_branch() {
        let req = plain_worktree_request(
            "app",
            Path::new("/r/app"),
            "origin/main",
            "Fix the Login!",
            None,
            "100".into(),
            AgentKind::ClaudeCode,
        );
        assert_eq!(req.repo, "app");
        assert_eq!(req.repo_root, PathBuf::from("/r/app"));
        assert_eq!(req.task_slug, "fix-the-login");
        assert_eq!(req.branch, "feat/fix-the-login");
        assert_eq!(req.base_ref.as_deref(), Some("origin/main"));
        assert_eq!(req.created_at, "100");
        assert_eq!(req.agent_kind, AgentKind::ClaudeCode);
        // A typed branch wins; blank is the default.
        let typed = |b| {
            plain_worktree_request("app", Path::new("/r"), "main", "x", Some(b), "1".into(), AgentKind::default()).branch
        };
        assert_eq!(typed(" fix/it "), "fix/it");
        assert_eq!(typed("  "), "feat/x");
    }

    /// The bug: a project's `+` made a one-project task. Now it is a
    /// registry entry no task owns, saved, under the typed name.
    #[test]
    fn a_plain_worktree_is_registered_with_no_task() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, mut manager) = repo_and_manager(tmp.path());
        let req = plain_worktree_request("app", &repo, "main", "Fix login", None, "100".into(), AgentKind::default());
        let id = create_plain_worktree(&mut manager, req, "Fix login").unwrap();
        assert_eq!(id, "app/fix-login");
        let entry = manager.registry.get(&id).unwrap();
        assert_eq!(entry.task_id, None);
        assert_eq!(entry.name, "Fix login");
        assert_eq!(entry.branch, "feat/fix-login");
        assert!(entry.path.join("a").exists(), "worktree checked out");
        // Saved: the registry on disk has it, still task-less, and no task
        // store was written.
        let saved = Registry::load(tmp.path().join("registry.json")).unwrap();
        assert_eq!(saved.get(&id).unwrap().task_id, None);
        assert!(!tmp.path().join("tasks.json").exists());
    }

    #[test]
    fn a_taken_branch_is_refused_and_nothing_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, mut manager) = repo_and_manager(tmp.path());
        git_in(&repo, &["branch", "feat/x"]);
        let req = plain_worktree_request("app", &repo, "main", "x", None, "100".into(), AgentKind::default());
        let path = manager.worktree_path("app", "x");
        let err = create_plain_worktree(&mut manager, req, "x").unwrap_err();
        assert_eq!(err, "create failed: branch \"feat/x\" already exists in app");
        assert!(manager.registry.get("app/x").is_none());
        assert!(!path.exists());
    }

    /// Same name as an archived plain worktree: refused before git, with
    /// where to go instead; its branch and record are left alone.
    #[test]
    fn a_name_an_archived_worktree_holds_is_refused_with_where_to_find_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, mut manager) = repo_and_manager(tmp.path());
        let req = plain_worktree_request("app", &repo, "main", "Login spike", None, "1".into(), AgentKind::default());
        let id = create_plain_worktree(&mut manager, req, "Login spike").unwrap();
        manager.archive(&id).unwrap();
        let again = plain_worktree_request("app", &repo, "main", "login spike", Some("other"), "2".into(), AgentKind::default());
        let err = create_plain_worktree(&mut manager, again, "login spike").unwrap_err();
        assert_eq!(
            err,
            "An archived worktree is already named ‘Login spike’: restore or delete it from Archived first."
        );
        assert!(manager.registry.get(&id).unwrap().archived);
        assert!(!manager.git().local_branch_exists(&repo, "other"), "git untouched");
    }

    /// Same name as a live one: a plain note, not the registry's raw
    /// duplicate-id error.
    #[test]
    fn a_name_a_live_worktree_holds_is_refused_plainly() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, mut manager) = repo_and_manager(tmp.path());
        let req = plain_worktree_request("app", &repo, "main", "Login spike", None, "1".into(), AgentKind::default());
        create_plain_worktree(&mut manager, req, "Login spike").unwrap();
        let again = plain_worktree_request("app", &repo, "main", "Login Spike!", Some("other"), "2".into(), AgentKind::default());
        let err = create_plain_worktree(&mut manager, again, "Login Spike!").unwrap_err();
        assert_eq!(err, "A worktree named ‘Login spike’ already exists in app.");
        assert!(!manager.git().local_branch_exists(&repo, "other"));
    }

    /// The New worktree form's same-name refusal needs only the registry,
    /// so the submit can say it in the still-open form, before anything is
    /// created or closed. A free name (or another project's) is no refusal.
    #[test]
    fn a_same_name_refusal_is_known_before_the_form_closes() {
        let mut registry = Registry::new_at("/nonexistent/registry.json");
        let mut live = worktrees::WorktreeEntry {
            id: worktrees::WorktreeEntry::id_for("app", "login-spike"),
            repo: "app".into(),
            repo_root: PathBuf::from("/r/app"),
            branch: "feat/login-spike".into(),
            task_slug: "login-spike".into(),
            name: "Login spike".into(),
            path: PathBuf::from("/wt/app/login-spike"),
            session_file: None,
            avatar: worktrees::Avatar::from_slug("login-spike"),
            pr_number: None,
            created_at: "1".into(),
            archived: false,
            agent_kind: AgentKind::default(),
            task_id: None,
            archived_at: None,
        };
        registry.add(live.clone()).unwrap();
        assert_eq!(
            plain_worktree_name_refusal(&registry, "app", "login SPIKE"),
            Some("A worktree named ‘Login spike’ already exists in app.".to_string())
        );
        assert_eq!(plain_worktree_name_refusal(&registry, "app", "other"), None);
        assert_eq!(plain_worktree_name_refusal(&registry, "web", "Login spike"), None);
        // Renamed: only its display name changed, so its id is no guide.
        let mut renamed = live.clone();
        renamed.id = worktrees::WorktreeEntry::id_for("app", "x");
        renamed.name = "Login".into();
        registry.add(renamed).unwrap();
        assert_eq!(
            plain_worktree_name_refusal(&registry, "app", "login"),
            Some("A worktree named ‘Login’ already exists in app.".to_string())
        );
        assert_eq!(plain_worktree_name_refusal(&registry, "web", "Login"), None);
        live.id = worktrees::WorktreeEntry::id_for("app", "old");
        live.name = "Old".into();
        live.archived = true;
        registry.add(live).unwrap();
        assert_eq!(
            plain_worktree_name_refusal(&registry, "app", "old"),
            Some(
                "An archived worktree is already named ‘Old’: restore or delete it from Archived first."
                    .to_string()
            )
        );
    }

    /// An archived plain worktree comes back at its folder on its branch,
    /// through copies: nothing is written to the live records.
    #[test]
    fn a_scratch_restore_brings_a_plain_worktree_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, mut manager) = repo_and_manager(tmp.path());
        let req = plain_worktree_request("app", &repo, "main", "x", None, "1".into(), AgentKind::default());
        let id = create_plain_worktree(&mut manager, req, "x").unwrap();
        manager.archive(&id).unwrap();
        let entry = manager.registry.get(&id).unwrap().clone();
        let saved = std::fs::read_to_string(tmp.path().join("registry.json")).unwrap();
        restore_worktree_in_scratch(entry.clone(), tmp.path().join("wt")).unwrap();
        assert!(entry.path.join("a").exists(), "worktree re-created at its path");
        assert_eq!(std::fs::read_to_string(tmp.path().join("registry.json")).unwrap(), saved);
        // Its folder there now: a second restore refuses.
        assert!(restore_worktree_in_scratch(entry, tmp.path().join("wt")).is_err());
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    use worktrees::{Avatar, Task, TaskMember, WorktreeEntry};

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A repo with `main` and `feat/x` (one commit ahead), an archived
    /// registry entry for `feat/x` at `<tmp>/wt/app/x`, and its task.
    fn archived_task(tmp: &Path) -> (PathBuf, WorktreeEntry, Task) {
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a"), "1").unwrap();
        git_in(&repo, &["add", "a"]);
        git_in(&repo, &["commit", "-qm", "base"]);
        git_in(&repo, &["switch", "-qc", "feat/x"]);
        std::fs::write(repo.join("b"), "2").unwrap();
        git_in(&repo, &["add", "b"]);
        git_in(&repo, &["commit", "-qm", "work"]);
        git_in(&repo, &["switch", "-q", "main"]);
        let path = tmp.join("wt").join("app").join("x");
        let entry = WorktreeEntry {
            id: "app/x".into(),
            repo: "app".into(),
            repo_root: repo.clone(),
            branch: "feat/x".into(),
            avatar: Avatar::from_slug("x"),
            name: "x".into(),
            task_slug: "x".into(),
            path: path.clone(),
            session_file: None,
            pr_number: None,
            created_at: "100".into(),
            archived: true,
            agent_kind: AgentKind::default(),
            task_id: Some("x".into()),
            archived_at: None,
        };
        let task = Task {
            id: "x".into(),
            name: "Ship x".into(),
            slug: "x".into(),
            home_repo: "app".into(),
            members: vec![TaskMember {
                repo: "app".into(),
                worktree_id: "app/x".into(),
                path,
                branch: "feat/x".into(),
            }],
            agent_kind: AgentKind::default(),
            created_at: "100".into(),
            archived: true,
            archived_at: Some("200".into()),
        };
        (repo, entry, task)
    }

    /// The worktree comes back at its old folder on its branch, and nothing
    /// is written to the live records' files.
    #[test]
    fn a_scratch_restore_brings_the_worktree_back_and_saves_nothing_live() {
        let tmp = tempfile::tempdir().unwrap();
        let (_repo, entry, task) = archived_task(tmp.path());
        let path = entry.path.clone();
        let root = tmp.path().join("wt");
        restore_in_scratch(task, vec![entry], root.clone()).unwrap();
        assert!(path.join(".git").exists(), "worktree re-created at its path");
        assert!(path.join("b").exists(), "on its branch's commit");
        assert!(!tmp.path().join("worktrees.json").exists());
        assert!(!tmp.path().join("tasks.json").exists());
    }

    /// A branch gone everywhere (no origin either) fails, and creates no folder.
    #[test]
    fn a_scratch_restore_of_a_gone_branch_fails_and_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, entry, task) = archived_task(tmp.path());
        git_in(&repo, &["branch", "-D", "feat/x"]);
        let path = entry.path.clone();
        assert!(restore_in_scratch(task, vec![entry], tmp.path().join("wt")).is_err());
        assert!(!path.exists());
    }

    /// The live records turn active and unstamped.
    #[test]
    fn restoring_marks_the_live_records_active() {
        let tmp = tempfile::tempdir().unwrap();
        let (_repo, entry, task) = archived_task(tmp.path());
        let reg_path = tmp.path().join("worktrees.json");
        let tasks_path = tmp.path().join("tasks.json");
        let mut registry = Registry::new_at(&reg_path);
        registry.add(entry).unwrap();
        let mut store = TaskStore::new_at(&tasks_path);
        store.add(task).unwrap();
        mark_task_active(&mut registry, &mut store, "x").unwrap();
        assert!(!registry.get("app/x").unwrap().archived);
        let t = store.get("x").unwrap();
        assert!(!t.archived);
        assert_eq!(t.archived_at, None);
        assert!(mark_task_active(&mut registry, &mut store, "gone").is_err());
    }
}

/// Where a setup run's own files go: its runner, its exit status (a task's
/// only) and the copies of the approved scripts it runs. A task's sit in its
/// app-only folder ([`worktrees::task_app_dir`]), a plain worktree's in
/// `worktree-setup/`: never in a folder an agent works in, and never in a
/// worktree (they would dirty git).
pub(crate) struct SetupFiles {
    /// A task's tasks root and slug; `None` for a plain worktree.
    task: Option<(PathBuf, String)>,
    /// The folder holding them, made private before anything is written.
    dir: PathBuf,
    pub(crate) runner: PathBuf,
    pub(crate) exit: Option<PathBuf>,
    pub(crate) copies: PathBuf,
}

/// Each member's repo, hook env and the copies of its setup scripts.
type MemberCopies = Vec<(String, HookEnv, Vec<worktrees::ApprovedScript>)>;

impl SetupFiles {
    pub(crate) fn task(tasks_root: &Path, slug: &str) -> Self {
        SetupFiles {
            task: Some((tasks_root.to_path_buf(), slug.to_string())),
            dir: worktrees::task_app_dir(tasks_root, slug),
            runner: worktrees::task_setup_runner_path(tasks_root, slug),
            exit: Some(worktrees::task_setup_exit_path(tasks_root, slug)),
            copies: worktrees::task_script_copies_dir(tasks_root, slug).join("setup"),
        }
    }

    pub(crate) fn plain(data_dir: &Path, worktree_id: &str) -> Self {
        let dir = data_dir.join("worktree-setup");
        let name = worktree_id.replace('/', "--");
        SetupFiles {
            task: None,
            runner: dir.join(format!("{name}.sh")),
            exit: None,
            copies: dir.join(format!("{name}.d")),
            dir,
        }
    }

    /// Make the folders (mode 0700) and copy the approved bytes of the
    /// task's setup and each member's setup scripts into them. Returns the
    /// task's hooks and the members with their scripts swapped for the
    /// copies.
    pub(crate) fn copy_scripts(
        &self,
        task_hooks: &TaskHooks,
        task_bytes: &worktrees::ScriptBytes,
        members: &[(String, HookEnv, Vec<PathBuf>, worktrees::ScriptBytes)],
    ) -> Result<(TaskHooks, MemberCopies), worktrees::HooksError> {
        match &self.task {
            Some((tasks_root, slug)) => {
                worktrees::ensure_task_app_dir(tasks_root, slug)?;
                // An older build's runner and status in the task folder go.
                worktrees::remove_legacy_task_files(tasks_root, slug);
            }
            None => worktrees::ensure_private_dir(&self.dir)?,
        }
        if let Some(parent) = self.copies.parent() {
            worktrees::ensure_private_dir(parent)?;
        }
        match std::fs::remove_dir_all(&self.copies) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        worktrees::ensure_private_dir(&self.copies)?;
        let task_hooks = TaskHooks {
            // Teardown runs from its own copy when the task ends.
            setup: task_hooks.setup.clone(),
            teardown: None,
        }
        .approved_copies(task_bytes, &self.copies.join("task"))?;
        let members = members
            .iter()
            .enumerate()
            .map(|(i, (repo, env, scripts, bytes))| {
                let dir = self.copies.join(i.to_string());
                let copies = worktrees::copy_approved_scripts(&dir, scripts, bytes)?;
                Ok((repo.clone(), env.clone(), copies))
            })
            .collect::<Result<_, worktrees::HooksError>>()?;
        Ok((task_hooks, members))
    }
}

#[cfg(all(test, unix))]
mod setup_files_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_task_setup_runs_approved_copies_kept_out_of_the_task_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let tasks_root = tmp.path().join("tasks");
        let folder = worktrees::task_coordinator_dir(&tasks_root, "t");
        std::fs::create_dir_all(&folder).unwrap();
        let setup = folder.join("setup.sh");
        std::fs::write(&setup, "echo edited").unwrap();
        // The approval check read other bytes than the file holds now.
        let bytes = worktrees::ScriptBytes(vec![(setup.clone(), Some(b"echo approved".to_vec()))]);
        let hooks = TaskHooks { setup: Some(setup.clone()), teardown: None };
        let files = SetupFiles::task(&tasks_root, "t");
        for path in [&files.runner, files.exit.as_ref().unwrap(), &files.copies] {
            assert!(!path.starts_with(&folder), "{}", path.display());
        }
        let (copies, _) = files.copy_scripts(&hooks, &bytes, &[]).unwrap();
        let copy = copies.setup.unwrap();
        assert!(!copy.starts_with(&folder));
        assert_eq!(std::fs::read(&copy).unwrap(), b"echo approved");
        assert_eq!(mode(&copy), 0o700);
        assert_eq!(mode(&worktrees::task_app_dir(&tasks_root, "t")), 0o700);
    }

    #[test]
    fn a_plain_worktree_setup_keeps_its_files_in_a_private_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let files = SetupFiles::plain(tmp.path(), "app/fix");
        let wt = tmp.path().join("wt");
        let script = tmp.path().join("setup.sh");
        let bytes = worktrees::ScriptBytes(vec![(script.clone(), Some(b"echo ok".to_vec()))]);
        let env = HookEnv {
            repo_root: tmp.path().to_path_buf(),
            worktree: wt,
            branch: "b".into(),
            task_slug: "fix".into(),
            task_id: None,
            home_worktree: None,
        };
        let members = [("app".to_string(), env, vec![script.clone()], bytes)];
        let (_, copies) = files.copy_scripts(&TaskHooks::default(), &Default::default(), &members).unwrap();
        assert_eq!(copies[0].2[0].source, script);
        assert_eq!(std::fs::read(&copies[0].2[0].copy).unwrap(), b"echo ok");
        assert_eq!(mode(&tmp.path().join("worktree-setup")), 0o700);
        assert!(files.exit.is_none());
    }
}
