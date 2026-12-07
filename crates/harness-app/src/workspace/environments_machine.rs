//! Settings > Environments (task environments M5): the one machine
//! built-in environments run on. The form's state, Save, Remove machine and
//! Test connection. Its rendering is `ui/settings_environments.rs`; the
//! machine itself is `task_env::Machine`.
//!
//! Test connection runs `ssh <the machine's options> <host> bash -s` with
//! [`CHECKS`] on stdin, off the UI thread and bounded by [`TEST_TIMEOUT`].
//! The checks print `oo-check:` lines; [`result_line`] turns them, with
//! ssh's exit status and stderr, into the one line Settings shows.

use super::*;

use std::io::{Read, Write as _};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use task_env::{Field, FieldError, Machine};

/// How long Test connection may take, from starting ssh to its end.
pub(crate) const TEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The most Test connection keeps of each of ssh's outputs. The checks
/// print a few hundred bytes; past this the rest is read and dropped.
const MAX_OUTPUT: usize = 256 * 1024;

/// The oldest Docker Compose built-in environments work with
/// (`--env-file` and `!reset` in overrides need 2.24.4).
pub(crate) const MIN_COMPOSE: (u32, u32, u32) = (2, 24, 4);

/// The checks Test connection runs on the machine, through `bash -s`. Every
/// line it means for the app starts with `oo-check:`, so a login file that
/// prints something changes nothing; the last is `oo-check:end`, so a run
/// cut short is told from one that finished. Its own stderr goes nowhere:
/// what the app reads on stderr is ssh's alone.
///
/// The order is the spec's: bash (this script running at all), rsync,
/// docker and `docker compose`, the daemon without `sudo`, then the Compose
/// version, which [`result_line`] compares.
///
/// PATH is the machine's own for a non-interactive `bash -s` plus
/// `/usr/local/bin` and `/opt/homebrew/bin`, the line the shipped remote
/// scripts add, so a tool found here is one the scripts find.
pub(crate) const CHECKS: &str = r#"exec 2>/dev/null
# The shipped remote scripts start every remote command with this same
# line, so Docker on a macOS machine is found (spec Decision 17).
PATH="$PATH:/usr/local/bin:/opt/homebrew/bin"
echo "oo-check:user=$(id -un)"
echo "oo-check:bash=$BASH_VERSION"
if command -v rsync >/dev/null; then
  echo "oo-check:rsync=$(rsync --version | head -n 3 | tr '\n' ' ')"
else
  echo "oo-check:rsync=missing"
fi
if ! command -v docker >/dev/null; then
  echo "oo-check:docker=missing"
else
  echo "oo-check:docker=ok"
  if c=$(docker compose version --short) || c=$(docker compose version); then
    echo "oo-check:compose=$(printf '%s\n' "$c" | head -n 1)"
  else
    echo "oo-check:compose=missing"
  fi
  if d=$(docker version --format '{{.Server.Version}}' 2>&1); then
    echo "oo-check:daemon=ok"
  else
    case $d in
      *"permission denied"*) echo "oo-check:daemon=denied" ;;
      *) echo "oo-check:daemon=down $(printf '%s\n' "$d" | tail -n 1)" ;;
    esac
  fi
fi
echo "oo-check:end"
"#;

/// The six fields of Settings > Environments, as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Draft {
    pub name: String,
    pub host: String,
    pub user: String,
    pub port: String,
    pub key: String,
    pub folder: String,
}

impl Draft {
    /// The fields of a saved machine.
    pub(crate) fn of(m: &Machine) -> Self {
        Draft {
            name: m.name.clone(),
            host: m.host.clone(),
            user: m.user.clone(),
            port: m.port.map(|p| p.to_string()).unwrap_or_default(),
            key: m.key.clone(),
            folder: m.folder.clone(),
        }
    }

    /// The machine these fields describe, trimmed, or every refused field
    /// in the order Settings shows them (the port's note in its place).
    pub(crate) fn machine(&self) -> Result<Machine, Vec<FieldError>> {
        let mut errors = Vec::new();
        let port = Machine::parse_port(&self.port).unwrap_or_else(|e| {
            errors.push(e);
            None
        });
        let m = Machine {
            name: self.name.trim().to_string(),
            host: self.host.trim().to_string(),
            user: self.user.trim().to_string(),
            port,
            key: self.key.trim().to_string(),
            folder: self.folder.trim().to_string(),
        };
        if let Err(more) = m.validate() {
            errors.extend(more);
        }
        if errors.is_empty() {
            return Ok(m);
        }
        errors.sort_by_key(|e| field_order(e.field));
        Err(errors)
    }
}

/// Where `field` is in the form, top to bottom.
fn field_order(field: Field) -> usize {
    match field {
        Field::Name => 0,
        Field::Host => 1,
        Field::User => 2,
        Field::Port => 3,
        Field::Key => 4,
        Field::Folder => 5,
    }
}

/// The form's six editors, made when the section opens and dropped when
/// Settings closes, so the next open reads the file again.
pub(crate) struct MachineFields {
    pub name: Entity<Editor>,
    pub host: Entity<Editor>,
    pub user: Entity<Editor>,
    pub port: Entity<Editor>,
    pub key: Entity<Editor>,
    pub folder: Entity<Editor>,
    /// Clear a field's note as it is edited.
    _subs: Vec<gpui::Subscription>,
}

impl MachineFields {
    /// Each field with the one it is.
    pub(crate) fn each(&self) -> [(Field, &Entity<Editor>); 6] {
        [
            (Field::Name, &self.name),
            (Field::Host, &self.host),
            (Field::User, &self.user),
            (Field::Port, &self.port),
            (Field::Key, &self.key),
            (Field::Folder, &self.folder),
        ]
    }

    fn draft(&self, cx: &App) -> Draft {
        let text = |e: &Entity<Editor>| e.read(cx).text(cx);
        Draft {
            name: text(&self.name),
            host: text(&self.host),
            user: text(&self.user),
            port: text(&self.port),
            key: text(&self.key),
            folder: text(&self.folder),
        }
    }
}

/// How a line under the buttons reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Good,
    Bad,
}

/// What Test connection found: whether the machine is ready, and the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestOutcome {
    pub ok: bool,
    pub line: String,
}

impl TestOutcome {
    fn bad(line: impl Into<String>) -> Self {
        TestOutcome {
            ok: false,
            line: line.into(),
        }
    }
}

/// Settings > Environments' state.
#[derive(Default)]
pub(crate) struct MachineForm {
    pub fields: Option<MachineFields>,
    /// The notes under refused fields, from the last Save or Test.
    pub notes: Vec<FieldError>,
    /// `machine.json` is there but unreadable: why. Save is refused (the
    /// file is never written over); Remove machine removes it.
    pub load_error: Option<String>,
    /// The saved machine's name, when one is saved.
    pub saved: Option<String>,
    /// The line under the buttons: a test's result, Saved, a failure.
    pub line: Option<(Tone, String)>,
    /// A test is running; the button waits.
    pub testing: bool,
    /// The line is a test's (its result, or "Testing…"): an edit to the
    /// fields outdates it.
    pub tested: bool,
    /// Which test a result is for: Remove and a newer test outdate it.
    pub test_gen: u64,
    /// Remove machine was clicked: its confirmation shows.
    pub confirm_remove: bool,
}

impl MachineForm {
    /// The note under `field`, if it was refused.
    pub(crate) fn note(&self, field: Field) -> Option<&str> {
        self.notes
            .iter()
            .find(|e| e.field == field)
            .map(|e| e.message.as_str())
    }

    /// A field was edited: a test running or done was of other values, so
    /// its result is dropped (one still running is never shown). Other
    /// lines (Saved, Removed) stay. Returns whether anything changed.
    pub(crate) fn fields_edited(&mut self) -> bool {
        let running = std::mem::take(&mut self.testing);
        if running {
            self.test_gen += 1;
        }
        let shown = std::mem::take(&mut self.tested);
        if shown {
            self.line = None;
        }
        running || shown
    }
}

/// Environments run here: not on Windows (milestone 1's rule, no tmux).
pub(crate) fn machine_supported() -> bool {
    !matches!(crate::platform::OS, crate::platform::Os::Windows)
}

impl HarnessWorkspace {
    /// Settings > Environments opens: make its fields and fill them from
    /// the saved machine, unless they are already there (switching
    /// sections keeps what was typed).
    pub(crate) fn env_machine_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.machine_form.fields.is_some() {
            return;
        }
        let form = &mut self.machine_form;
        form.notes.clear();
        form.confirm_remove = false;
        let draft = match Machine::load(&self.data_dir) {
            Ok(Some(m)) => {
                form.load_error = None;
                form.saved = Some(m.display_name().to_string());
                Draft::of(&m)
            }
            Ok(None) => {
                form.load_error = None;
                form.saved = None;
                Draft::default()
            }
            Err(e) => {
                form.load_error = Some(e.to_string());
                form.saved = None;
                Draft::default()
            }
        };
        let read_only = !machine_supported();
        let mut make = |text: &str, placeholder: &str| {
            cx.new(|cx| {
                let mut e = Editor::single_line(window, cx);
                e.set_placeholder_text(placeholder, window, cx);
                e.set_text(text, window, cx);
                e.set_read_only(read_only);
                e
            })
        };
        // No example values: an empty field means ssh's own config.
        let name = make(&draft.name, "");
        let host = make(&draft.host, "");
        let user = make(&draft.user, "");
        let port = make(&draft.port, "");
        let key = make(&draft.key, "");
        let folder = make(&draft.folder, task_env::machine::DEFAULT_FOLDER);
        let subs = [
            (Field::Name, &name),
            (Field::Host, &host),
            (Field::User, &user),
            (Field::Port, &port),
            (Field::Key, &key),
            (Field::Folder, &folder),
        ]
        .map(|(field, editor)| {
            cx.subscribe(editor, move |ws, _, event, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    let edited = ws.machine_form.fields_edited();
                    let notes = &mut ws.machine_form.notes;
                    let before = notes.len();
                    notes.retain(|e| e.field != field);
                    if edited || notes.len() != before {
                        cx.notify();
                    }
                }
            })
        })
        .into_iter()
        .collect();
        self.machine_form.fields = Some(MachineFields {
            name,
            host,
            user,
            port,
            key,
            folder,
            _subs: subs,
        });
    }

    /// Settings closes: drop the form, so the next open reads the file.
    /// A test still running keeps going; its result is not shown.
    pub(crate) fn env_machine_close(&mut self) {
        let form = &mut self.machine_form;
        form.fields = None;
        form.confirm_remove = false;
        form.line = None;
        form.tested = false;
        form.notes.clear();
        if form.testing {
            form.testing = false;
            form.test_gen += 1;
        }
    }

    /// The fields as a machine, or `None` with the notes set.
    fn env_machine_draft(&mut self, cx: &App) -> Option<Machine> {
        let draft = self.machine_form.fields.as_ref()?.draft(cx);
        match draft.machine() {
            Ok(m) => {
                self.machine_form.notes.clear();
                Some(m)
            }
            Err(errors) => {
                self.machine_form.notes = errors;
                self.machine_form.line = None;
                self.machine_form.tested = false;
                None
            }
        }
    }

    /// Save: write the fields as the machine, or show why not.
    pub(crate) fn env_machine_save(&mut self, cx: &mut Context<Self>) {
        // An unreadable file is never written over: Save waits for Remove.
        if !machine_supported() || self.machine_form.load_error.is_some() {
            return;
        }
        self.machine_form.confirm_remove = false;
        let Some(m) = self.env_machine_draft(cx) else {
            cx.notify();
            return;
        };
        let form = &mut self.machine_form;
        // A test still running was of the fields before this Save: its
        // result would overwrite this line with what no longer holds.
        form.testing = false;
        form.tested = false;
        form.test_gen += 1;
        match m.save(&self.data_dir) {
            Ok(()) => {
                form.load_error = None;
                form.saved = Some(m.display_name().to_string());
                form.line = Some((Tone::Plain, format!("Saved {}.", m.display_name())));
                self.envs.set_machine(Some(m));
            }
            Err(e) => {
                form.line = Some((Tone::Bad, format!("Could not save: {e}")));
            }
        }
        cx.notify();
    }

    /// Test connection: run the checks on the machine the fields describe
    /// (saved or not), off the UI thread.
    pub(crate) fn env_machine_test(&mut self, cx: &mut Context<Self>) {
        if !machine_supported() || self.machine_form.testing {
            return;
        }
        self.machine_form.confirm_remove = false;
        let Some(m) = self.env_machine_draft(cx) else {
            cx.notify();
            return;
        };
        let form = &mut self.machine_form;
        form.testing = true;
        form.tested = true;
        form.test_gen += 1;
        let generation = form.test_gen;
        form.line = Some((
            Tone::Plain,
            format!("Testing the connection to {}…", m.display_name()),
        ));
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |ws, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { test_connection(&m, &data_dir) })
                .await;
            ws.update(cx, |ws, cx| {
                let form = &mut ws.machine_form;
                if form.test_gen != generation {
                    return;
                }
                form.testing = false;
                let tone = if outcome.ok { Tone::Good } else { Tone::Bad };
                form.line = Some((tone, outcome.line));
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Remove machine's confirmation, Remove: forget the saved machine and
    /// empty the fields. Open environments keep the copy they carry.
    pub(crate) fn env_machine_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !machine_supported() {
            return;
        }
        let form = &mut self.machine_form;
        form.confirm_remove = false;
        match Machine::remove(&self.data_dir) {
            Ok(()) => {
                let name = form.saved.take();
                form.load_error = None;
                form.notes.clear();
                // A test of the machine just removed says nothing now.
                form.testing = false;
                form.tested = false;
                form.test_gen += 1;
                form.line = Some((
                    Tone::Plain,
                    match name {
                        Some(name) => format!("Removed {name}."),
                        None => "Removed the saved machine.".to_string(),
                    },
                ));
                if let Some(fields) = &form.fields {
                    for (_, editor) in fields.each() {
                        editor.update(cx, |e, cx| e.set_text("", window, cx));
                    }
                }
                self.envs.set_machine(None);
            }
            Err(e) => {
                form.tested = false;
                form.line = Some((Tone::Bad, format!("Could not remove: {e}")));
            }
        }
        cx.notify();
    }
}

/// How ssh ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ran {
    /// ssh could not be started (not installed).
    NoSsh,
    /// It ran past [`TEST_TIMEOUT`] and was stopped.
    TimedOut,
    /// Waiting for it failed here (it was stopped): why.
    WaitFailed(String),
    /// It printed more than [`MAX_OUTPUT`] on one output: the checks are
    /// not trusted.
    TooMuch,
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
}

/// Test connection's background half: run the checks on `m` and read the
/// result. The app's `known_hosts` folder is made first, so ssh can record
/// a new host's key there (`accept-new`).
pub(crate) fn test_connection(m: &Machine, data_dir: &Path) -> TestOutcome {
    let known = Machine::known_hosts(data_dir);
    if let Some(dir) = known.parent()
        && let Err(e) = os_compat::private_fs::create_private_dirs(dir)
    {
        return TestOutcome::bad(format!("Could not make {}: {e}", dir.display()));
    }
    let mut args = m.ssh_args(data_dir);
    args.extend([m.host.clone(), "bash".to_string(), "-s".to_string()]);
    let ran = run_ssh(&args, CHECKS, TEST_TIMEOUT);
    result_line(&ran, m.display_name(), &m.host, &known)
}

/// Run `ssh <args>` with `input` on its stdin, stopping it (and what it
/// started) after `timeout`. Pipes are read on threads; once ssh exits, a
/// helper it left holding them (a control master) is given a moment, then
/// what was read is taken.
fn run_ssh(args: &[String], input: &str, timeout: Duration) -> Ran {
    let mut cmd = os_compat::process::command("ssh");
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    os_compat::process::own_process_group(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return Ran::NoSsh;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_string();
        // A write error (ssh ended before reading it) is ssh's failure to
        // report, not this one.
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let out = Collected::start(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = Collected::start(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let grace = (Instant::now() + Duration::from_secs(2)).min(deadline);
                while !(out.done() && err.done()) && Instant::now() < grace {
                    std::thread::sleep(Duration::from_millis(20));
                }
                if out.overflowed() || err.overflowed() {
                    return Ran::TooMuch;
                }
                return Ran::Exited {
                    code: status.code(),
                    stdout: out.text(),
                    stderr: err.text(),
                };
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                stop(&mut child);
                return Ran::TimedOut;
            }
            Err(e) => {
                stop(&mut child);
                return Ran::WaitFailed(e.to_string());
            }
        }
    }
}

/// Stop ssh and what it started, and reap it.
fn stop(child: &mut std::process::Child) {
    os_compat::process::kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// What a pipe gave: the bytes kept, whether it ended, and whether more
/// than the limit came.
#[derive(Default)]
struct Taken {
    kept: Vec<u8>,
    ended: bool,
    overflowed: bool,
}

/// A pipe read to its end on a thread of its own, keeping at most
/// [`MAX_OUTPUT`] bytes (it is drained past that, so ssh never blocks on a
/// full pipe).
struct Collected {
    buf: Arc<Mutex<Taken>>,
}

impl Collected {
    fn start(pipe: Option<Box<dyn Read + Send>>) -> Self {
        Self::start_with(pipe, MAX_OUTPUT)
    }

    fn start_with(pipe: Option<Box<dyn Read + Send>>, limit: usize) -> Self {
        let buf = Arc::new(Mutex::new(Taken {
            ended: pipe.is_none(),
            ..Taken::default()
        }));
        if let Some(mut pipe) = pipe {
            let shared = buf.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut b) = shared.lock() {
                                let room = limit.saturating_sub(b.kept.len());
                                b.kept.extend_from_slice(&chunk[..n.min(room)]);
                                b.overflowed |= n > room;
                            }
                        }
                    }
                }
                if let Ok(mut b) = shared.lock() {
                    b.ended = true;
                }
            });
        }
        Collected { buf }
    }

    fn done(&self) -> bool {
        self.buf.lock().map(|b| b.ended).unwrap_or(true)
    }

    fn overflowed(&self) -> bool {
        self.buf.lock().map(|b| b.overflowed).unwrap_or(false)
    }

    fn text(&self) -> String {
        self.buf
            .lock()
            .map(|b| String::from_utf8_lossy(&b.kept).into_owned())
            .unwrap_or_default()
    }
}

/// The line Settings shows for a test of the machine called `name` at
/// `host`; `app_known_hosts` is the app's own host key file, named when
/// ssh does not say which file holds a changed key.
pub(crate) fn result_line(ran: &Ran, name: &str, host: &str, app_known_hosts: &Path) -> TestOutcome {
    let (code, stdout, stderr) = match ran {
        Ran::NoSsh => {
            return TestOutcome::bad(format!(
                "ssh not found on {}",
                crate::platform::CURRENT.this_computer
            ));
        }
        Ran::TimedOut => {
            return TestOutcome::bad(format!(
                "No answer from {name} in {} seconds",
                TEST_TIMEOUT.as_secs()
            ));
        }
        Ran::WaitFailed(why) => {
            return TestOutcome::bad(format!("Could not wait for ssh: {}", clip(why)));
        }
        Ran::TooMuch => {
            return TestOutcome::bad(format!(
                "The checks on {name} did not finish: the machine sent more output than they print"
            ));
        }
        Ran::Exited {
            code,
            stdout,
            stderr,
        } => (*code, stdout.as_str(), stderr.as_str()),
    };
    if key_changed(stderr) {
        let path = offending_file(stderr)
            .unwrap_or_else(|| app_known_hosts.to_string_lossy().into_owned());
        return TestOutcome::bad(format!(
            "the host key of {} changed. If that is expected, remove its line from {path}",
            host_part(host)
        ));
    }
    let checks = Checks::read(stdout);
    if !checks.ended {
        // ssh's own failures end it with 255; a machine without bash ends
        // with 127 before the checks print anything.
        if code == Some(255) || (checks.lines == 0 && code != Some(127)) {
            return TestOutcome::bad(ssh_line(stderr, name));
        }
        if checks.lines == 0 {
            return TestOutcome::bad(format!("bash not found on {name}: install it there"));
        }
        return TestOutcome::bad(format!("The checks on {name} did not finish"));
    }
    checks.verdict(name)
}

/// What the checks printed, by key.
#[derive(Debug, Default)]
struct Checks<'a> {
    values: Vec<(&'a str, &'a str)>,
    /// How many `oo-check:` lines there were.
    lines: usize,
    /// The last, `oo-check:end`, was there.
    ended: bool,
}

impl<'a> Checks<'a> {
    fn read(stdout: &'a str) -> Self {
        let mut checks = Checks::default();
        for line in stdout.lines() {
            let Some(rest) = line.trim_end_matches('\r').strip_prefix("oo-check:") else {
                continue;
            };
            checks.lines += 1;
            if rest == "end" {
                checks.ended = true;
            } else if let Some((k, v)) = rest.split_once('=') {
                checks.values.push((k, v.trim()));
            }
        }
        checks
    }

    fn get(&self, key: &str) -> Option<&'a str> {
        self.values.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    /// The first failing check, in the spec's order, or the versions.
    fn verdict(&self, name: &str) -> TestOutcome {
        if self.get("bash").is_none_or(str::is_empty) {
            return TestOutcome::bad(format!("bash not found on {name}: install it there"));
        }
        let rsync = match self.get("rsync") {
            None | Some("missing") | Some("") => {
                return TestOutcome::bad(format!("rsync not found on {name}: install it there"));
            }
            Some(text) => rsync_version(text),
        };
        if self.get("docker") == Some("missing") {
            return TestOutcome::bad(format!("docker not found on {name}: install Docker there"));
        }
        let compose = match self.get("compose") {
            None | Some("missing") | Some("") => {
                return TestOutcome::bad(format!("docker compose not found on {name}"));
            }
            Some(text) => text,
        };
        match self.get("daemon") {
            Some("ok") => {}
            Some("denied") => {
                let user = self.get("user").filter(|u| !u.is_empty()).unwrap_or("your user");
                return TestOutcome::bad(format!(
                    "Docker on {name} needs sudo: add {user} to the docker group there"
                ));
            }
            other => {
                let why = other
                    .and_then(|d| d.strip_prefix("down"))
                    .map(str::trim)
                    .filter(|w| !w.is_empty());
                return TestOutcome::bad(match why {
                    Some(why) => format!("Docker on {name} does not answer: {}", clip(why)),
                    None => format!("Docker on {name} does not answer"),
                });
            }
        }
        let Some(version) = compose_version(compose) else {
            return TestOutcome::bad(format!(
                "Could not read the Docker Compose version on {name}: {}",
                clip(compose)
            ));
        };
        let shown = version_text(version);
        if !compose_new_enough(version) {
            return TestOutcome::bad(format!(
                "Docker Compose {shown} is too old: {} or later is needed",
                version_text(MIN_COMPOSE)
            ));
        }
        let rsync = rsync.unwrap_or_else(|| "(version unknown)".to_string());
        TestOutcome {
            ok: true,
            line: format!("Connected. Docker Compose {shown}, rsync {rsync}"),
        }
    }
}

/// ssh's stderr says the host's key is not the one it knows.
fn key_changed(stderr: &str) -> bool {
    stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || stderr.contains("has changed and you have requested strict checking")
}

/// The known_hosts file ssh names as holding the changed key
/// ("Offending ED25519 key in <path>:<line>"), without the line number.
fn offending_file(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("Offending ")?;
        let (_, at) = rest.split_once(" in ")?;
        let path = match at.rsplit_once(':') {
            Some((path, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => path,
            _ => at,
        };
        Some(path.to_string()).filter(|p| !p.is_empty())
    })
}

/// The host without a `user@` in front.
fn host_part(host: &str) -> &str {
    host.rsplit_once('@').map_or(host, |(_, h)| h)
}

/// "ssh: " and ssh's last word on why it failed: its last stderr line that
/// is not a warning, without the `user@host: ` or `ssh: ` it starts with
/// and the full stop it ends with.
fn ssh_line(stderr: &str, name: &str) -> String {
    let last = stderr.lines().map(str::trim).rfind(|l| {
        !l.is_empty() && !l.starts_with("Warning:") && !l.starts_with("**") && !l.starts_with('@')
    });
    let Some(last) = last else {
        return format!("ssh could not connect to {name}");
    };
    let mut text = last.strip_prefix("ssh: ").unwrap_or(last);
    if let Some(at) = text.find("Permission denied") {
        text = &text[at..];
    }
    let text = text.strip_suffix('.').unwrap_or(text);
    format!("ssh: {}", clip(text))
}

/// `text` cut to one short line for Settings.
fn clip(text: &str) -> String {
    const MAX: usize = 160;
    let text = text.lines().next().unwrap_or("").trim();
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX).collect();
    format!("{cut}…")
}

/// The numbers of a version as Compose prints it ("2.29.1", "v2.29.1",
/// "2.29.1-desktop.1", "Docker Compose version v2.20.2"): the first word
/// that starts with a digit (after an optional `v`), up to three parts,
/// each read to its first non-digit. A missing part is 0.
pub(crate) fn compose_version(text: &str) -> Option<(u32, u32, u32)> {
    let word = text.split_whitespace().find_map(|w| {
        let w = w.strip_prefix('v').unwrap_or(w);
        w.starts_with(|c: char| c.is_ascii_digit()).then_some(w)
    })?;
    let mut parts = word.split('.').map(|p| {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    let major = parts.next()??;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

/// Compose `v` is [`MIN_COMPOSE`] or later.
pub(crate) fn compose_new_enough(v: (u32, u32, u32)) -> bool {
    v >= MIN_COMPOSE
}

fn version_text((a, b, c): (u32, u32, u32)) -> String {
    format!("{a}.{b}.{c}")
}

/// rsync's version from the start of `rsync --version`: the word after
/// "rsync version" (GNU rsync, and openrsync's "rsync version 2.6.9
/// compatible"), else after the first "version".
fn rsync_version(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let numeric = |w: &str| w.starts_with(|c: char| c.is_ascii_digit());
    let after = |i: usize| words.get(i + 1).filter(|w| numeric(w)).map(|w| w.to_string());
    let at = |rsync_before: bool| {
        (0..words.len()).find_map(|i| {
            if words[i] != "version" {
                return None;
            }
            if rsync_before && (i == 0 || words[i - 1] != "rsync") {
                return None;
            }
            after(i)
        })
    };
    at(true).or_else(|| at(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_past_the_limit_is_drained_and_not_trusted() {
        let big = vec![b'x'; 100_000];
        let c = Collected::start_with(Some(Box::new(std::io::Cursor::new(big))), 1000);
        let end = Instant::now() + Duration::from_secs(5);
        while !c.done() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(c.done(), "read to its end");
        assert!(c.overflowed());
        assert_eq!(c.text().len(), 1000);
        let small = Collected::start_with(Some(Box::new(std::io::Cursor::new(b"oo-check:end\n".to_vec()))), 1000);
        while !small.done() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!small.overflowed());
        assert_eq!(
            result_line(&Ran::TooMuch, "box", "box.local", Path::new("/k")).line,
            "The checks on box did not finish: the machine sent more output than they print"
        );
    }

    #[test]
    fn an_edit_drops_a_test_of_other_values_and_keeps_other_lines() {
        // A test still running: its result will not show.
        let mut form = MachineForm {
            testing: true,
            tested: true,
            test_gen: 3,
            line: Some((Tone::Plain, "Testing the connection to box-a…".into())),
            ..MachineForm::default()
        };
        assert!(form.fields_edited());
        assert!(!form.testing && form.line.is_none());
        assert_eq!(form.test_gen, 4, "the running test's result is for an old draft");
        // A result shown: gone.
        let mut form = MachineForm {
            tested: true,
            line: Some((Tone::Good, "Connected to box-a".into())),
            ..MachineForm::default()
        };
        assert!(form.fields_edited());
        assert!(form.line.is_none());
        // Saved and Removed stay (Remove empties the fields itself).
        let mut form = MachineForm {
            line: Some((Tone::Plain, "Removed box-a.".into())),
            ..MachineForm::default()
        };
        assert!(!form.fields_edited());
        assert_eq!(form.line, Some((Tone::Plain, "Removed box-a.".into())));
    }

    #[test]
    fn the_start_script_needs_the_same_compose_as_test_connection() {
        let floor = format!("is too old: {} or later is needed", version_text(MIN_COMPOSE));
        assert!(
            task_env::REMOTE_START.contains(&floor),
            "remote-start.sh checks another Compose floor than Test connection"
        );
    }


    const KNOWN: &str = "/Users/me/.openorchestra/environments/known_hosts";

    fn exited(code: i32, stdout: &str, stderr: &str) -> Ran {
        Ran::Exited {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn environments_is_a_settings_section_right_after_factory() {
        let all = SettingsSection::ALL;
        let at = all
            .iter()
            .position(|s| *s == SettingsSection::Environments)
            .unwrap();
        assert_eq!(all[at - 1], SettingsSection::Factory);
        assert_eq!(all[at + 1], SettingsSection::Notifications);
        assert_eq!(SettingsSection::Environments.label(), "Environments");
        // The phone remote control keeps its own section.
        assert!(all.contains(&SettingsSection::Remote));
    }

    fn line(ran: &Ran) -> TestOutcome {
        result_line(ran, "build-box", "build-box.local", Path::new(KNOWN))
    }

    fn bad(ran: &Ran) -> String {
        let out = line(ran);
        assert!(!out.ok, "{out:?}");
        out.line
    }

    /// What the checks print on a ready Linux machine, with `edit`
    /// replacing one key's line ("" drops it).
    fn checks(edit: &[(&str, &str)]) -> String {
        let mut lines = vec![
            ("user", "omar"),
            ("bash", "5.2.21(1)-release"),
            ("rsync", "rsync  version 3.2.7  protocol version 31 Copyright (C) 1996-2022 "),
            ("docker", "ok"),
            ("compose", "2.29.1"),
            ("daemon", "ok"),
        ];
        for (k, v) in edit {
            if let Some(l) = lines.iter_mut().find(|(key, _)| key == k) {
                l.1 = v;
            }
        }
        let mut out = String::from("Welcome to build-box\n");
        for (k, v) in lines {
            if !v.is_empty() {
                out.push_str(&format!("oo-check:{k}={v}\n"));
            }
        }
        out.push_str("oo-check:end\n");
        out
    }

    #[test]
    fn a_ready_machine_says_connected_with_both_versions() {
        let out = line(&exited(0, &checks(&[]), "Warning: Permanently added 'build-box.local' (ED25519) to the list of known hosts.\n"));
        assert_eq!(
            out,
            TestOutcome {
                ok: true,
                line: "Connected. Docker Compose 2.29.1, rsync 3.2.7".into()
            }
        );
        // A macOS machine: openrsync, and Docker Desktop's Compose.
        let mac = checks(&[
            ("rsync", "openrsync: protocol version 29 rsync version 2.6.9 compatible "),
            ("compose", "v2.29.1-desktop.1"),
        ]);
        assert_eq!(line(&exited(0, &mac, "")).line, "Connected. Docker Compose 2.29.1, rsync 2.6.9");
        let unknown = checks(&[("rsync", "rsync something else")]);
        assert_eq!(
            line(&exited(0, &unknown, "")).line,
            "Connected. Docker Compose 2.29.1, rsync (version unknown)"
        );
    }

    #[test]
    fn ssh_failures_say_ssh_and_its_last_line() {
        let denied = "omar@build-box.local: Permission denied (publickey).\n";
        assert_eq!(bad(&exited(255, "", denied)), "ssh: Permission denied (publickey)");
        let resolve = "ssh: Could not resolve hostname nope.local: nodename nor servname provided, or not known\n";
        assert_eq!(
            bad(&exited(255, "", resolve)),
            "ssh: Could not resolve hostname nope.local: nodename nor servname provided, or not known"
        );
        let refused = "** WARNING: connection is not using a post-quantum key exchange algorithm.\nssh: connect to host build-box.local port 2222: Connection refused\n";
        assert_eq!(
            bad(&exited(255, "", refused)),
            "ssh: connect to host build-box.local port 2222: Connection refused"
        );
        let timed_out = "ssh: connect to host 10.0.0.9 port 22: Operation timed out\n";
        assert_eq!(
            bad(&exited(255, "", timed_out)),
            "ssh: connect to host 10.0.0.9 port 22: Operation timed out"
        );
        assert_eq!(bad(&exited(255, "", "")), "ssh could not connect to build-box");
        // The connection dropped after the checks started.
        let cut = "oo-check:user=omar\noo-check:bash=5.2\n";
        assert_eq!(
            bad(&exited(255, cut, "Connection to build-box.local closed by remote host.\n")),
            "ssh: Connection to build-box.local closed by remote host"
        );
    }

    #[test]
    fn no_ssh_and_no_answer_have_their_own_lines() {
        assert_eq!(
            bad(&Ran::NoSsh),
            format!("ssh not found on {}", crate::platform::CURRENT.this_computer)
        );
        assert_eq!(bad(&Ran::TimedOut), "No answer from build-box in 30 seconds");
        assert_eq!(
            bad(&Ran::WaitFailed("Interrupted system call".into())),
            "Could not wait for ssh: Interrupted system call"
        );
    }

    #[test]
    fn a_changed_host_key_names_the_file_that_holds_it() {
        let stderr = "\
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @
@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@
IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!
Someone could be eavesdropping on you right now (man-in-the-middle attack)!
It is also possible that a host key has just been changed.
The fingerprint for the ED25519 key sent by the remote host is
SHA256:Wz1k3mFqP0bC9o1yX0aQ1y3hJ0bC9o1yX0aQ1y3hJ0b.
Please contact your system administrator.
Add correct host key in /Users/me/.ssh/known_hosts to get rid of this message.
Offending ED25519 key in /Users/me/.ssh/known_hosts:12
Host key for build-box.local has changed and you have requested strict checking.
Host key verification failed.
";
        assert_eq!(
            bad(&exited(255, "", stderr)),
            "the host key of build-box.local changed. If that is expected, remove its line from /Users/me/.ssh/known_hosts"
        );
        let app = stderr.replace("/Users/me/.ssh/known_hosts:12", &format!("{KNOWN}:1"));
        assert_eq!(
            bad(&exited(255, "", &app)),
            format!("the host key of build-box.local changed. If that is expected, remove its line from {KNOWN}")
        );
        // ssh names no file: the app's own.
        let short = "Host key for build-box.local has changed and you have requested strict checking.\nHost key verification failed.\n";
        let out = result_line(&exited(255, "", short), "build-box", "omar@build-box.local", Path::new(KNOWN));
        assert_eq!(
            out.line,
            format!("the host key of build-box.local changed. If that is expected, remove its line from {KNOWN}")
        );
    }

    #[test]
    fn each_missing_tool_has_its_line_in_the_spec_order() {
        assert_eq!(
            bad(&exited(127, "", "bash: bash: command not found\n")),
            "bash not found on build-box: install it there"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("rsync", "missing"), ("compose", "missing")]), "")),
            "rsync not found on build-box: install it there"
        );
        let no_docker = "oo-check:user=omar\noo-check:bash=5.2\noo-check:rsync=rsync  version 3.2.7\noo-check:docker=missing\noo-check:end\n";
        assert_eq!(
            bad(&exited(0, no_docker, "")),
            "docker not found on build-box: install Docker there"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("compose", "missing"), ("daemon", "denied")]), "")),
            "docker compose not found on build-box"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("daemon", "denied"), ("compose", "2.20.2")]), "")),
            "Docker on build-box needs sudo: add omar to the docker group there"
        );
        let down = "down Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";
        assert_eq!(
            bad(&exited(0, &checks(&[("daemon", down)]), "")),
            "Docker on build-box does not answer: Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("compose", "2.20.2")]), "")),
            "Docker Compose 2.20.2 is too old: 2.24.4 or later is needed"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("compose", "Docker Compose version v2.20.2")]), "")),
            "Docker Compose 2.20.2 is too old: 2.24.4 or later is needed"
        );
        assert_eq!(
            bad(&exited(0, &checks(&[("compose", "weird")]), "")),
            "Could not read the Docker Compose version on build-box: weird"
        );
        // Started, but never got to the end.
        let cut = "oo-check:user=omar\noo-check:bash=5.2\n";
        assert_eq!(bad(&exited(0, cut, "")), "The checks on build-box did not finish");
    }

    #[test]
    fn compose_2_24_4_or_later_is_needed() {
        let ok = |t: &str| compose_new_enough(compose_version(t).unwrap());
        assert!(!ok("2.24.3"));
        assert!(ok("2.24.4"));
        assert!(ok("5.5.0"));
        assert!(ok("2.25.0"));
        assert!(ok("3.0.0"));
        assert!(!ok("1.29.2"));
        assert!(!ok("2.9.9"));
        assert!(!ok("2.24"));
        assert_eq!(compose_version("v2.29.1"), Some((2, 29, 1)));
        assert_eq!(compose_version("2.29.1-desktop.1"), Some((2, 29, 1)));
        assert_eq!(compose_version("2.24.4+ds1-0ubuntu1"), Some((2, 24, 4)));
        assert_eq!(compose_version("Docker Compose version v2.20.2"), Some((2, 20, 2)));
        assert_eq!(compose_version("2"), Some((2, 0, 0)));
        assert_eq!(compose_version(""), None);
        assert_eq!(compose_version("dev"), None);
    }

    #[test]
    fn rsync_versions_from_gnu_and_openrsync() {
        assert_eq!(
            rsync_version("rsync  version 3.2.7  protocol version 31"),
            Some("3.2.7".into())
        );
        assert_eq!(
            rsync_version("openrsync: protocol version 29 rsync version 2.6.9 compatible"),
            Some("2.6.9".into())
        );
        assert_eq!(rsync_version("something version 1.0"), Some("1.0".into()));
        assert_eq!(rsync_version("rsync"), None);
    }

    #[test]
    fn the_draft_is_trimmed_and_its_notes_come_in_form_order() {
        let draft = Draft {
            name: " build-box ".into(),
            host: " build-box.local ".into(),
            user: "omar".into(),
            port: " 2222 ".into(),
            key: "~/.ssh/id_ed25519 ".into(),
            folder: "".into(),
        };
        let m = draft.machine().unwrap();
        assert_eq!(m.name, "build-box");
        assert_eq!(m.host, "build-box.local");
        assert_eq!(m.port, Some(2222));
        assert_eq!(m.key, "~/.ssh/id_ed25519");
        assert_eq!(Draft::of(&m).machine().unwrap(), m);

        let refused = Draft {
            host: "bad host".into(),
            port: "70000".into(),
            folder: "a\nb".into(),
            ..Draft::default()
        };
        let errors = refused.machine().unwrap_err();
        let fields: Vec<Field> = errors.iter().map(|e| e.field).collect();
        assert_eq!(fields, vec![Field::Host, Field::Port, Field::Folder]);
        assert_eq!(errors[1].message, "The port must be a number from 1 to 65535.");
        assert_eq!(
            Draft::default().machine().unwrap_err(),
            vec![FieldError {
                field: Field::Host,
                message: "Enter the SSH host.".into()
            }]
        );
    }

    /// Run [`CHECKS`] with stub `rsync` and `docker` first on PATH, and
    /// read what it printed.
    #[cfg(unix)]
    fn run_checks(rsync: Option<&str>, docker: Option<&str>) -> TestOutcome {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        for (tool, body) in [("rsync", rsync), ("docker", docker)] {
            if let Some(body) = body {
                let path = tmp.path().join(tool);
                std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        // Only the stubs and the few tools the checks use, so this
        // computer's own rsync is not found.
        for tool in ["id", "head", "tr", "tail"] {
            let real = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap();
            std::os::unix::fs::symlink(real, tmp.path().join(tool)).unwrap();
        }
        let mut child = std::process::Command::new("/bin/bash")
            .arg("-s")
            .env("PATH", tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(CHECKS.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        let ran = Ran::Exited {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        };
        assert_eq!(out.stderr, b"", "the checks' stderr goes nowhere");
        line(&ran)
    }

    #[cfg(unix)]
    #[test]
    fn the_checks_script_runs_and_its_lines_read_back() {
        let rsync = Some("echo 'rsync  version 3.2.7  protocol version 31'");
        let docker = |compose: &str, daemon: &str| {
            format!(
                "case \"$1 $2\" in\n\
                 'compose version') {compose} ;;\n\
                 'version --format') {daemon} ;;\n\
                 esac"
            )
        };
        let ready = docker("echo v2.29.1", "echo 27.1.1");
        assert_eq!(
            run_checks(rsync, Some(&ready)),
            TestOutcome {
                ok: true,
                line: "Connected. Docker Compose 2.29.1, rsync 3.2.7".into()
            }
        );
        // Compose without --short (older v2): the long form is read.
        let long = docker(
            "[ \"$3\" = --short ] && exit 1; echo 'Docker Compose version v2.20.2'",
            "echo 27.1.1",
        );
        assert_eq!(
            run_checks(rsync, Some(&long)).line,
            "Docker Compose 2.20.2 is too old: 2.24.4 or later is needed"
        );
        let denied = docker(
            "echo 2.29.1",
            "echo 'permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock' >&2; exit 1",
        );
        let user = String::from_utf8(std::process::Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
        assert_eq!(
            run_checks(rsync, Some(&denied)).line,
            format!("Docker on build-box needs sudo: add {} to the docker group there", user.trim())
        );
        let no_compose = docker("echo \"docker: 'compose' is not a docker command.\" >&2; exit 1", "echo 27.1.1");
        assert_eq!(
            run_checks(rsync, Some(&no_compose)).line,
            "docker compose not found on build-box"
        );
        // The checks add /usr/local/bin and /opt/homebrew/bin to PATH: an
        // rsync there is found, as it would be on the machine.
        let extra_rsync = ["/usr/local/bin/rsync", "/opt/homebrew/bin/rsync"]
            .iter()
            .any(|p| Path::new(p).exists());
        if !extra_rsync {
            assert_eq!(
                run_checks(None, Some(&ready)).line,
                "rsync not found on build-box: install it there"
            );
        }
    }
}
