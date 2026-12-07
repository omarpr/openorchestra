//! Task environments M5 (OO-5): the built-in remote backend in the app.
//!
//! A project with no start scripts, a compose file at the member's root and
//! a machine saved in Settings > Environments gets an environment from Start
//! alone. The app runs the shipped script pair ([`task_env::builtin`])
//! through M1's Start path, so the record, the gate, the Start tab, the stop
//! copy and relaunch all work as for a project's own scripts.
//!
//! Every Start asks first ([`EnvConsentPrompt`]): the dialog shows the
//! machine, folder and compose analysis it captured when it opened, and
//! Send and start hands exactly those to the launch. Redeploy, reconnects
//! and relaunch continue a run the user approved and never ask. An open
//! record keeps its backend and its own copy of the machine (`OO_REMOTE_*`
//! in its `env`) until it closes, whatever the project or Settings say now.

use super::environments::EnvLaunch;
use super::*;

use std::path::Path;

use task_env::{ComposePlan, EnvRecord, Machine};
use worktrees::HooksConfig;

/// The key whose presence in a record's `env` makes it built-in.
pub(crate) const REMOTE_HOST_KEY: &str = "OO_REMOTE_HOST";

/// Whether `rec` was started by the built-in backend.
pub(crate) fn is_builtin(rec: &EnvRecord) -> bool {
    rec.env.iter().any(|(k, _)| k == REMOTE_HOST_KEY)
}

/// How a member gets its environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    /// The project's own start and stop scripts (M1).
    Scripts,
    /// The shipped script pair on the machine in Settings.
    Builtin,
    /// It would be built-in, but no machine is saved.
    NeedsMachine,
    /// No environment.
    None,
}

/// The member rule: an open built-in record stays built-in until it
/// closes; else start scripts win; else a compose file with a saved
/// machine is built-in.
pub(crate) fn backend(open_builtin: bool, has_start: bool, has_compose: bool, machine_saved: bool) -> Backend {
    if open_builtin {
        Backend::Builtin
    } else if has_start {
        Backend::Scripts
    } else if has_compose && machine_saved {
        Backend::Builtin
    } else if has_compose {
        Backend::NeedsMachine
    } else {
        Backend::None
    }
}

/// What a Start of a built-in environment does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinStart {
    /// Ask in the consent dialog first.
    Ask,
    /// Redeploy: continue the approved run without asking.
    Continue,
    /// An auto-start: built-in projects never start with the task.
    Refuse,
}

/// [`BuiltinStart`] for a Start, a Redeploy or an auto-start.
pub(crate) fn builtin_start(redeploy: bool, auto: bool) -> BuiltinStart {
    if auto {
        BuiltinStart::Refuse
    } else if redeploy {
        BuiltinStart::Continue
    } else {
        BuiltinStart::Ask
    }
}

/// The consent dialog for one Start of a built-in environment, with
/// everything it shows captured when it opened: Send and start launches
/// exactly this, never what Settings or the compose file say later.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EnvConsentPrompt {
    pub task_id: String,
    pub task_name: String,
    pub repo: String,
    pub machine: Machine,
    pub plan: ComposePlan,
    /// The environment's name, so its folder on the machine. The launch
    /// refuses if the Start would use another one.
    pub env_name: String,
    /// The record as the dialog saw it ([`seen`]); the launch refuses if it
    /// changed meanwhile.
    pub seen: Option<Seen>,
    /// The local port the link will use.
    pub port: Option<u16>,
}

/// Where a Start's consent dialog goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsentSlot {
    /// This environment's dialog is open: focus it, ask nothing new.
    Focus,
    /// No dialog is open: show this one.
    Show,
    /// Another environment's dialog is open: ask once it is answered.
    Wait,
    /// It already waits.
    Waiting,
}

/// Where a Start of `repo` on `task_id` asks, given the dialog open and the
/// Starts waiting behind it: one dialog per environment.
pub(crate) fn consent_slot(
    open: Option<&EnvConsentPrompt>,
    waiting: &[(String, String)],
    task_id: &str,
    repo: &str,
) -> ConsentSlot {
    match open {
        Some(p) if p.task_id == task_id && p.repo == repo => ConsentSlot::Focus,
        Some(_) if waiting.iter().any(|(t, r)| t == task_id && r == repo) => ConsentSlot::Waiting,
        Some(_) => ConsentSlot::Wait,
        None => ConsentSlot::Show,
    }
}

/// Drop `repo` on `task_id` from the Starts waiting for a dialog.
pub(crate) fn forget_waiting(waiting: &mut Vec<(String, String)>, task_id: &str, repo: &str) {
    waiting.retain(|(t, r)| !(t == task_id && r == repo));
}

/// `a`, `a and b`, `a, b and c` (no Oxford comma).
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Where the machine is reached: `user@host`, with ` (port N)` when the
/// port is set and not 22.
pub(crate) fn machine_target(m: &Machine) -> String {
    let at = match m.user() {
        Some(user) => format!("{user}@{}", m.host),
        None => m.host.clone(),
    };
    match m.port {
        Some(port) if port != 22 => format!("{at} (port {port})"),
        _ => at,
    }
}

/// The consent dialog's title and paragraphs.
pub(crate) fn consent_text(p: &EnvConsentPrompt) -> (String, Vec<String>) {
    let machine = p.machine.display_name();
    let title = format!("Send {} to {machine}?", p.repo);
    let mut body = vec![format!(
        "openOrchestra copies the {} worktree of task \"{}\" to {}, folder {}/{}, and runs its {} there.",
        p.repo,
        p.task_name,
        machine_target(&p.machine),
        p.machine.folder().trim_end_matches('/'),
        p.env_name,
        and_list(&p.plan.files),
    )];
    body.push(
        "Sent: every file git does not ignore. Your edits keep being sent while the environment runs.\n\
         Not sent: files git ignores (such as .env), .git and .harness."
            .into(),
    );
    if !p.plan.warnings.is_empty() {
        body.push(p.plan.warnings.join("\n"));
    }
    let here = crate::platform::CURRENT.this_computer;
    let link = match p.port {
        Some(port) => format!("The link stays on {here} at localhost:{port}."),
        None => format!("The link stays on {here}, on localhost."),
    };
    body.push(format!(
        "{link} Stop removes the stack, its volumes and the copy on {machine}."
    ));
    (title, body)
}

/// The note when the consent dialog is answered Don't start.
pub(crate) fn skipped_note(machine: &Machine) -> String {
    format!("start skipped: not sent to {}", machine.display_name())
}

/// The line for members that have a compose file but no machine to run it
/// on: `None` when there are none.
pub(crate) fn add_machine_line(repos: &[String]) -> Option<String> {
    match repos {
        [] => None,
        [one] => Some(format!("{one} has a compose file. Add a machine in Settings to run it there.")),
        several => Some(format!(
            "{} have compose files. Add a machine in Settings to run them there.",
            and_list(several)
        )),
    }
}

/// A row's "on <machine>": the record's own machine while it is open and
/// built-in, else the one in Settings for a member that would start there.
pub(crate) fn row_machine(rec: Option<&EnvRecord>, backend: Backend, saved: Option<&Machine>) -> Option<String> {
    if let Some(r) = rec.filter(|r| r.open && is_builtin(r)) {
        return task_env::machine_from_env(&r.env).map(|m| m.display_name().to_string());
    }
    (backend == Backend::Builtin)
        .then(|| saved.map(|m| m.display_name().to_string()))
        .flatten()
}

/// Which launch a record holds: open, first opened and its Start tab.
/// Every launch rewrites it; reports arriving do not.
pub(crate) type Seen = (bool, u64, u64);

/// `rec` as [`Seen`].
pub(crate) fn seen(rec: Option<&EnvRecord>) -> Option<Seen> {
    rec.map(|r| (r.open, r.opened_at, r.tab_id))
}

/// What a built-in launch expects of the environment's record when the
/// store transaction reads it: what the Start saw when it chose to ask or
/// to continue. Another instance may have changed it since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Send and start: the name the consent dialog showed (its folder on
    /// the machine) and the record as it saw it.
    Asked { name: String, seen: Option<Seen> },
    /// A Redeploy that continues an approved run without asking: the
    /// record, by this name, is still open and built-in.
    Open(String),
}

/// Why a built-in launch expecting `expect` must not go ahead when the
/// record is `previous` and the launch would use `name`, as the note.
pub(crate) fn expect_refusal(
    expect: &Expect,
    repo: &str,
    previous: Option<&EnvRecord>,
    name: &str,
) -> Option<String> {
    match expect {
        // The consent dialog named the folder on the machine after this
        // name, and the machine after the record it saw: opened or
        // replaced meanwhile (maybe by the other instance, on another
        // machine), the Start sends nothing.
        Expect::Asked { name: n, seen: s } => (n != name || *s != seen(previous)).then(|| {
            format!("environment {repo} did not start: it changed while you were asked. Start it again")
        }),
        // Stopped meanwhile (maybe in the other instance): continuing would
        // send the project again with no one asked.
        Expect::Open(n) => (!previous.is_some_and(|r| r.open && is_builtin(r) && r.name == *n)).then(|| {
            format!("environment {repo} was not redeployed: it stopped meanwhile. Start it again")
        }),
    }
}

/// The compose plan for a built-in Start or Redeploy of `repo` in
/// `worktree`, or the note: "<repo>: <why>", naming `machine` where it
/// matters.
pub(crate) fn plan_for(repo: &str, worktree: &Path, machine: &Machine) -> Result<ComposePlan, String> {
    task_env::plan(worktree).map_err(|e| format!("{repo}: {}", e.message(machine.display_name())))
}

/// The `OO_REMOTE_*` values a launch adds to the record's `env`: from the
/// machine and plan the user approved (or the open record carries), never
/// read again from Settings.
pub(crate) fn launch_env(machine: &Machine, plan: &ComposePlan, data_dir: &Path) -> Vec<(String, String)> {
    task_env::remote_env(machine, plan, data_dir)
}

impl HarnessWorkspace {
    /// How `member` of `task_id` gets its environment, from what the poll
    /// last saw.
    pub(crate) fn env_member_backend(&self, task_id: &str, member: &worktrees::TaskMember) -> Backend {
        let open = self
            .envs
            .store
            .find(task_id, &member.repo)
            .filter(|r| r.open);
        backend(
            open.is_some_and(is_builtin),
            // An open record of the project's scripts stays theirs.
            open.is_some_and(|r| !is_builtin(r))
                || self.envs.has_start.get(&member.repo).copied().unwrap_or(false),
            self.envs.has_compose.get(&member.path).copied().unwrap_or(false),
            self.envs.machine.is_some(),
        )
    }

    /// The built-in half of [`Self::env_start`], run before the project's
    /// scripts are read. Returns whether it handled the Start (asked,
    /// continued, refused or noted an error); `false` leaves it to the
    /// project's scripts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn env_start_builtin_route(
        &mut self,
        task: &worktrees::Task,
        member: &worktrees::TaskMember,
        repo_root: &Path,
        redeploy: bool,
        auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let repo = member.repo.as_str();
        let current = self.envs.store.find(&task.id, repo).cloned();
        let open = current.as_ref().filter(|r| r.open);
        // An open record keeps the backend it started with.
        if open.is_some_and(|r| !is_builtin(r)) {
            return false;
        }
        let saved = if open.is_some() {
            None
        } else {
            // A project's start scripts win; one it cannot read is theirs
            // to report.
            let has_start = HooksConfig::load(repo_root, &self.data_dir, repo)
                .map_or(true, |c| !c.start.is_empty());
            if has_start || task_env::compose_file(&member.path).is_none() {
                return false;
            }
            match Machine::load(&self.data_dir) {
                Ok(Some(m)) => Some(m),
                Ok(None) => {
                    if !auto {
                        self.set_error_note(add_machine_line(&[repo.to_string()]).unwrap_or_default());
                        cx.notify();
                    }
                    return true;
                }
                Err(e) => {
                    self.set_error_note(format!("environment {repo}: the machine in Settings could not be read: {e}"));
                    cx.notify();
                    return true;
                }
            }
        };
        // The machine this Start uses: the open record's own copy, else
        // the one in Settings now.
        let machine = match (open, saved) {
            (Some(r), _) => match task_env::machine_from_env(&r.env) {
                Some(m) => m,
                // An open record keeps its backend: never the project's
                // scripts over it.
                None => {
                    self.set_error_note(format!("environment {repo}: its record names no machine. Stop it first"));
                    cx.notify();
                    return true;
                }
            },
            (None, Some(m)) => m,
            (None, None) => return false,
        };
        let mut route = builtin_start(redeploy, auto);
        // A Redeploy continues only an open run; with none it is a Start.
        if route == BuiltinStart::Continue && open.is_none() {
            route = BuiltinStart::Ask;
        }
        if route == BuiltinStart::Refuse {
            return true;
        }
        // A Start or stop of it in flight: nothing to ask (as the scripts
        // path, which returns there too).
        if route == BuiltinStart::Ask
            && let Some(rec) = &current
            && (self.envs.busy(&rec.name) || self.envs.launching.contains_key(&rec.name))
        {
            return true;
        }
        // Continue is chosen only with an open record.
        let continues = match (route, open) {
            (BuiltinStart::Continue, Some(r)) => Some(Expect::Open(r.name.clone())),
            _ => None,
        };
        // Reading the compose files and asking git which are sent is done
        // off the UI thread; what holds is checked again when it is back.
        let (task_id, repo, worktree) = (task.id.clone(), repo.to_string(), member.path.clone());
        let for_plan = machine.clone();
        let plan_repo = repo.clone();
        cx.spawn_in(window, async move |ws, cx| {
            let plan = cx
                .background_executor()
                .spawn(async move { plan_for(&plan_repo, &worktree, &for_plan) })
                .await;
            ws.update_in(cx, |ws, window, cx| {
                ws.env_start_builtin_planned(&task_id, &repo, machine, continues, plan, window, cx)
            })
            .ok();
        })
        .detach();
        true
    }

    /// The rest of [`Self::env_start_builtin_route`] once the plan is read:
    /// a Redeploy that continues (`continues`, with what it expects of the
    /// record) launches, a Start asks. Nothing happens for a task or member
    /// gone meanwhile, nor for an environment being started or stopped.
    #[allow(clippy::too_many_arguments)]
    fn env_start_builtin_planned(
        &mut self,
        task_id: &str,
        repo: &str,
        machine: Machine,
        continues: Option<Expect>,
        plan: Result<ComposePlan, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plan = match plan {
            Ok(plan) => plan,
            Err(e) => {
                // Asked nothing; a Redeploy leaves the record as it was.
                self.set_error_note(e);
                cx.notify();
                return;
            }
        };
        if let Some(expect) = continues {
            // Continues only the open record the click saw.
            self.env_start_builtin(task_id, repo, machine, plan, true, Some(expect), window, cx);
            return;
        }
        if self.ending.contains_key(task_id) {
            return;
        }
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        if !task.members.iter().any(|m| m.repo == repo) {
            return;
        }
        let current = self.envs.store.find(task_id, repo).cloned();
        // A Start or stop of it in flight: nothing to ask.
        if let Some(rec) = &current
            && (self.envs.busy(&rec.name) || self.envs.launching.contains_key(&rec.name))
        {
            return;
        }
        let env_name = match &current {
            Some(r) => r.name.clone(),
            None => task_env::env_name(&task.slug, repo, &self.envs.store.names()),
        };
        // The port the Start will reserve, as far as can be told now: the
        // launch reserves it again, so in a race the link can differ from
        // the dialog's (it stays on this computer either way).
        let mut ports = self.envs.store.ports.clone();
        let port = task_env::reserve(&mut ports, &env_name, super::environments::port_free);
        let prompt = EnvConsentPrompt {
            task_id: task.id.clone(),
            task_name: task.name.clone(),
            repo: repo.to_string(),
            machine,
            plan,
            env_name,
            seen: seen(current.as_ref()),
            port,
        };
        self.env_ask_consent(prompt, window, cx);
    }

    /// Start (or, with `redeploy`, restart) `repo`'s built-in environment
    /// on `task_id` with exactly `machine` and `plan`: the shipped script
    /// pair through M1's Start path. `expect` is what the launch must find
    /// of the record (see [`Expect`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn env_start_builtin(
        &mut self,
        task_id: &str,
        repo: &str,
        machine: Machine,
        plan: ComposePlan,
        redeploy: bool,
        expect: Option<Expect>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.envs_supported() || self.ending.contains_key(task_id) {
            return;
        }
        let Some(task) = self.task_store.get(task_id).cloned() else {
            return;
        };
        let Some(member) = task.members.iter().find(|m| m.repo == repo).cloned() else {
            return;
        };
        let Some(repo_root) = self
            .manager
            .registry
            .get(&member.worktree_id)
            .map(|e| e.repo_root.clone())
        else {
            return;
        };
        let extra_env = launch_env(&machine, &plan, &self.data_dir);
        self.env_launch(
            EnvLaunch {
                task,
                member,
                repo_root,
                start: vec![task_env::builtin::start_script()],
                stop: vec![task_env::builtin::stop_script()],
                extra_env,
                compose_override: Some(plan.override_yaml),
                expect,
                redeploy,
                auto: false,
            },
            window,
            cx,
        );
    }

    /// Ask before a Start of `repo` on `task_id` sends anything: one dialog
    /// per environment, a second Start focuses it, another environment's
    /// Start waits behind it.
    pub(crate) fn env_ask_consent(&mut self, prompt: EnvConsentPrompt, window: &mut Window, cx: &mut Context<Self>) {
        match consent_slot(self.env_consent.as_ref(), &self.env_consent_waiting, &prompt.task_id, &prompt.repo) {
            ConsentSlot::Show => {
                // Asked now: it no longer waits (or it would be asked twice).
                forget_waiting(&mut self.env_consent_waiting, &prompt.task_id, &prompt.repo);
                self.env_consent = Some(prompt);
                window.focus(&self.env_consent_focus, cx);
            }
            ConsentSlot::Focus => window.focus(&self.env_consent_focus, cx),
            ConsentSlot::Wait => self.env_consent_waiting.push((prompt.task_id, prompt.repo)),
            ConsentSlot::Waiting => {}
        }
        cx.notify();
    }

    /// Send and start: launch exactly what the dialog showed.
    pub(crate) fn env_consent_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.env_consent.take() else {
            return;
        };
        let expect = Expect::Asked {
            name: p.env_name,
            seen: p.seen,
        };
        self.env_start_builtin(&p.task_id, &p.repo, p.machine, p.plan, false, Some(expect), window, cx);
        self.env_consent_next(window, cx);
    }

    /// Don't start, Escape or a click outside: nothing is sent.
    pub(crate) fn env_consent_skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.env_consent.take() else {
            return;
        };
        self.set_note(skipped_note(&p.machine));
        self.env_consent_next(window, cx);
        cx.notify();
    }

    /// The Starts waiting for their own dialog, asked afresh so each shows
    /// what is true now, until one opens a dialog: one that no longer asks
    /// (a note, a task gone, now on scripts) does not hold up the rest.
    fn env_consent_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while self.env_consent.is_none() && !self.env_consent_waiting.is_empty() {
            let (task_id, repo) = self.env_consent_waiting.remove(0);
            self.env_start(&task_id, &repo, false, false, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        Machine {
            name: "build-box".into(),
            host: "build-box.local".into(),
            user: "omar".into(),
            port: None,
            key: String::new(),
            folder: String::new(),
        }
    }

    fn plan() -> ComposePlan {
        ComposePlan {
            files: vec!["compose.yaml".into()],
            service: "web".into(),
            target: 3000,
            override_yaml: String::new(),
            warnings: vec!["compose.yaml reads .env, which git ignores, so it is not sent.".into()],
        }
    }

    fn prompt() -> EnvConsentPrompt {
        EnvConsentPrompt {
            task_id: "t1".into(),
            task_name: "Fix login".into(),
            repo: "web".into(),
            machine: machine(),
            plan: plan(),
            env_name: "oo-fix-login-web".into(),
            seen: None,
            port: Some(41207),
        }
    }

    fn record(env: &[(&str, &str)], open: bool) -> EnvRecord {
        EnvRecord {
            name: "oo-fix-login-web".into(),
            task_id: "t1".into(),
            task_slug: "fix-login".into(),
            task_name: "Fix login".into(),
            repo: "web".into(),
            worktree: "/wt".into(),
            pane_key: "k".into(),
            tab_id: 1,
            retiring: Vec::new(),
            port: 41207,
            opened_at: 0,
            open,
            outcome: None,
            has_stop_copy: true,
            last_report: Default::default(),
            last_stop_error: None,
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            updated: 0,
        }
    }

    #[test]
    fn a_redeploy_continues_only_a_record_still_open_and_built_in() {
        let builtin = [(REMOTE_HOST_KEY, "build-box.local")];
        let expect = Expect::Open("oo-fix-login-web".into());
        let refused = |rec: Option<&EnvRecord>| expect_refusal(&expect, "web", rec, "oo-fix-login-web");
        assert_eq!(refused(Some(&record(&builtin, true))), None);
        let stopped = "environment web was not redeployed: it stopped meanwhile. Start it again";
        // Stopped in the other instance: it would send with no one asked.
        assert_eq!(refused(Some(&record(&builtin, false))).as_deref(), Some(stopped));
        assert_eq!(refused(None).as_deref(), Some(stopped));
        // Started again with the project's scripts.
        assert_eq!(refused(Some(&record(&[], true))).as_deref(), Some(stopped));
    }

    #[test]
    fn a_start_goes_ahead_only_with_the_record_the_dialog_saw() {
        let builtin = [(REMOTE_HOST_KEY, "build-box.local")];
        let changed = Some("environment web did not start: it changed while you were asked. Start it again");
        let closed = record(&builtin, false);
        let asked = |rec: Option<&EnvRecord>| Expect::Asked {
            name: "oo-fix-login-web".into(),
            seen: seen(rec),
        };
        let refusal = |e: &Expect, rec: Option<&EnvRecord>, name: &str| expect_refusal(e, "web", rec, name);
        // Unchanged: no record, a closed one, a Left running one.
        assert_eq!(refusal(&asked(None), None, "oo-fix-login-web"), None);
        assert_eq!(refusal(&asked(Some(&closed)), Some(&closed), "oo-fix-login-web"), None);
        let left = record(&builtin, true);
        assert_eq!(refusal(&asked(Some(&left)), Some(&left), "oo-fix-login-web"), None);
        // Started meanwhile by the other instance (on another machine).
        let mut other = record(&[(REMOTE_HOST_KEY, "other-box")], true);
        other.opened_at = 99;
        other.tab_id = 7;
        assert_eq!(refusal(&asked(None), Some(&other), "oo-fix-login-web").as_deref(), changed);
        assert_eq!(refusal(&asked(Some(&closed)), Some(&other), "oo-fix-login-web").as_deref(), changed);
        // Started again there while this dialog showed it Left running.
        let mut again = left.clone();
        again.tab_id = 2;
        assert_eq!(refusal(&asked(Some(&left)), Some(&again), "oo-fix-login-web").as_deref(), changed);
        // Reports arriving change nothing that counts.
        let mut reported = left.clone();
        reported.updated = 5;
        reported.last_report.note = Some("x".into());
        assert_eq!(refusal(&asked(Some(&left)), Some(&reported), "oo-fix-login-web"), None);
        // Another name is another folder.
        assert_eq!(refusal(&asked(None), None, "oo-fix-login-web-2").as_deref(), changed);
    }

    #[test]
    fn scripts_win_and_compose_with_a_machine_is_built_in() {
        use Backend::*;
        assert_eq!(backend(false, true, true, true), Scripts, "scripts win over a compose file");
        assert_eq!(backend(false, false, true, true), Builtin);
        assert_eq!(backend(false, false, true, false), NeedsMachine);
        assert_eq!(backend(false, false, false, true), None);
        assert_eq!(backend(false, true, false, false), Scripts);
        // An open built-in record stays built-in after scripts are added,
        // the compose file goes or the machine is removed.
        assert_eq!(backend(true, true, false, false), Builtin);
    }

    #[test]
    fn a_record_is_built_in_by_its_remote_host() {
        assert!(is_builtin(&record(&[("OO_REMOTE_HOST", "box")], true)));
        assert!(!is_builtin(&record(&[("HARNESS_ENV_NAME", "x")], true)));
    }

    #[test]
    fn start_asks_redeploy_continues_and_auto_never_starts() {
        assert_eq!(builtin_start(false, false), BuiltinStart::Ask);
        assert_eq!(builtin_start(true, false), BuiltinStart::Continue);
        assert_eq!(builtin_start(false, true), BuiltinStart::Refuse);
        assert_eq!(builtin_start(true, true), BuiltinStart::Refuse);
    }

    #[test]
    fn one_dialog_per_environment() {
        let open = prompt();
        assert_eq!(consent_slot(None, &[], "t1", "web"), ConsentSlot::Show);
        assert_eq!(consent_slot(Some(&open), &[], "t1", "web"), ConsentSlot::Focus);
        assert_eq!(consent_slot(Some(&open), &[], "t1", "api"), ConsentSlot::Wait);
        let waiting = vec![("t1".to_string(), "api".to_string())];
        assert_eq!(consent_slot(Some(&open), &waiting, "t1", "api"), ConsentSlot::Waiting);
        // Pressed again once nothing is open: shown now, and no longer
        // waiting, so answering it does not ask for it a second time.
        let mut waiting = vec![
            ("t1".to_string(), "api".to_string()),
            ("t2".to_string(), "web".to_string()),
        ];
        assert_eq!(consent_slot(None, &waiting, "t1", "api"), ConsentSlot::Show);
        forget_waiting(&mut waiting, "t1", "api");
        assert_eq!(waiting, vec![("t2".to_string(), "web".to_string())]);
    }

    #[test]
    fn the_dialog_says_where_what_and_what_stop_removes() {
        let (title, body) = consent_text(&prompt());
        assert_eq!(title, "Send web to build-box?");
        assert_eq!(
            body[0],
            "openOrchestra copies the web worktree of task \"Fix login\" to omar@build-box.local, \
             folder openorchestra/oo-fix-login-web, and runs its compose.yaml there."
        );
        assert!(body[1].starts_with("Sent: every file git does not ignore."));
        assert!(body[1].contains("Not sent: files git ignores (such as .env), .git and .harness."));
        assert_eq!(body[2], "compose.yaml reads .env, which git ignores, so it is not sent.");
        assert_eq!(
            body[3],
            format!(
                "The link stays on {} at localhost:41207. Stop removes the stack, its volumes and the copy on build-box.",
                crate::platform::CURRENT.this_computer
            )
        );
        let text = format!("{title}{}", body.join(""));
        assert!(!text.contains('\u{2014}'), "no em-dash");
    }

    #[test]
    fn the_target_shows_the_port_only_when_not_22() {
        let mut m = machine();
        assert_eq!(machine_target(&m), "omar@build-box.local");
        m.port = Some(22);
        assert_eq!(machine_target(&m), "omar@build-box.local");
        m.port = Some(2222);
        m.user.clear();
        assert_eq!(machine_target(&m), "build-box.local (port 2222)");
        let mut p = prompt();
        p.plan.files.push("compose.override.yaml".into());
        p.plan.warnings.clear();
        p.machine.folder = "/srv/oo/".into();
        let (_, body) = consent_text(&p);
        assert!(body[0].contains("folder /srv/oo/oo-fix-login-web, and runs its compose.yaml and compose.override.yaml there."), "{}", body[0]);
        assert_eq!(body.len(), 3, "no warning paragraph without warnings");
    }

    #[test]
    fn dont_start_says_nothing_was_sent() {
        assert_eq!(skipped_note(&machine()), "start skipped: not sent to build-box");
    }

    #[test]
    fn members_without_a_machine_get_the_add_a_machine_line() {
        assert_eq!(add_machine_line(&[]), None);
        assert_eq!(
            add_machine_line(&["web".into()]).as_deref(),
            Some("web has a compose file. Add a machine in Settings to run it there.")
        );
        assert_eq!(
            add_machine_line(&["web".into(), "api".into(), "db".into()]).as_deref(),
            Some("web, api and db have compose files. Add a machine in Settings to run them there.")
        );
    }

    #[test]
    fn the_row_names_the_records_machine_while_open() {
        let saved = Machine { name: "other".into(), ..machine() };
        let open = record(&[("OO_REMOTE_HOST", "build-box.local"), ("OO_REMOTE_NAME", "build-box")], true);
        assert_eq!(row_machine(Some(&open), Backend::Builtin, Some(&saved)).as_deref(), Some("build-box"));
        assert_eq!(row_machine(None, Backend::Builtin, Some(&saved)).as_deref(), Some("other"));
        let closed = record(&[("OO_REMOTE_HOST", "build-box.local")], false);
        assert_eq!(row_machine(Some(&closed), Backend::Scripts, Some(&saved)), None);
        assert_eq!(row_machine(None, Backend::Builtin, None), None);
    }

    #[test]
    fn the_launch_env_carries_the_machine_and_plan_it_is_given() {
        let tmp = tempfile::tempdir().unwrap();
        let p = prompt();
        let env = launch_env(&p.machine, &p.plan, tmp.path());
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("OO_REMOTE_HOST"), Some("build-box.local"));
        assert_eq!(get("OO_REMOTE_SERVICE"), Some("web"));
    }

    #[test]
    fn a_redeploy_with_no_compose_file_is_a_note() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(plan_for("web", tmp.path(), &machine()), Err("web: no compose file".to_string()));
    }
}
