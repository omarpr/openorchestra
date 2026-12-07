//! An environment's folder, `<data_dir>/environments/<name>/`.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// One approved script: its file name and the bytes the approval hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// Most bytes [`tail_lines`] reads from the end of a file.
pub const TAIL_BYTES: u64 = 64 * 1024;

/// `<data_dir>/environments/`.
pub fn env_root(data_dir: &Path) -> PathBuf {
    data_dir.join("environments")
}

/// The files of one environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFiles {
    pub dir: PathBuf,
    /// `<data_dir>/environments/`.
    root: PathBuf,
    /// The name was a [`crate::valid_name`]. An invalid one (a damaged
    /// record) gets a folder no valid name can have, and is never removed.
    valid: bool,
}

/// The folder an invalid name gets: never a valid name, never removed.
const INVALID_DIR: &str = ".invalid-name";

impl EnvFiles {
    pub fn new(data_dir: &Path, name: &str) -> Self {
        let root = env_root(data_dir);
        let valid = crate::valid_name(name);
        EnvFiles {
            dir: root.join(if valid { name } else { INVALID_DIR }),
            root,
            valid,
        }
    }
    /// `HARNESS_ENV_FILE`.
    pub fn report(&self) -> PathBuf {
        self.dir.join("report")
    }
    /// `HARNESS_ENV_DIR`.
    pub fn state_dir(&self) -> PathBuf {
        self.dir.join("state")
    }
    /// The stop copy taken at Start.
    pub fn stop_script(&self) -> PathBuf {
        self.dir.join("stop.sh")
    }
    /// Copies of each stop script, when the phase lists several, taken by
    /// the launch of Start tab `tab_id`.
    pub fn stop_parts(&self, tab_id: u64) -> PathBuf {
        self.dir.join(format!("stop.d.{tab_id}"))
    }
    /// The next launch's stop copy, until that launch is committed
    /// ([`Self::commit_launch`]): the current copy stays for the backend
    /// the current launch made.
    pub fn stop_staged(&self) -> PathBuf {
        self.dir.join("stop.next")
    }
    /// The current stop copy while [`Self::commit_launch`] replaces it.
    fn stop_backup(&self) -> PathBuf {
        self.dir.join("stop.prev")
    }

    /// The last launch's report while a launch's result is not known.
    fn report_backup(&self) -> PathBuf {
        self.dir.join("report.prev")
    }

    /// The last launch's number (empty: none) while a launch's result is
    /// not known; present only once all of its backups are.
    fn launch_backup(&self) -> PathBuf {
        self.dir.join("launch.prev")
    }
    /// Copies of the start scripts the runner runs.
    pub fn start_parts(&self) -> PathBuf {
        self.dir.join("start.d")
    }
    /// The start runner the Start tab runs.
    pub fn runner(&self) -> PathBuf {
        self.dir.join("run.sh")
    }
    pub fn pid(&self) -> PathBuf {
        self.dir.join("runner.pid")
    }
    pub fn exit(&self) -> PathBuf {
        self.dir.join("exit")
    }
    pub fn start_log(&self) -> PathBuf {
        self.dir.join("start.log")
    }
    pub fn stop_log(&self) -> PathBuf {
        self.dir.join("stop.log")
    }
    /// Which launch the runner files are from: its Start tab's id.
    pub fn launch(&self) -> PathBuf {
        self.dir.join("launch")
    }

    /// Ready the folder for the launch of Start tab `tab_id`: the report
    /// keeps only its `id`, the old exit status and pid go, the start log
    /// is emptied, and `launch` names `tab_id`, written last. Until then
    /// [`Self::is_launch`] says the files are the last launch's, so no
    /// reader (this instance or another) takes its exit or `gone=1` for the
    /// new one's.
    pub fn prepare_launch(&self, tab_id: u64) -> io::Result<()> {
        self.create()?;
        let carried = crate::carry_over(&self.read_report());
        // In place, as before (a backend may still hold it open), but never
        // through a link and private.
        let dir = os_compat::private_fs::PrivateDir::open_tail(&self.dir)?;
        dir.rewrite_in_place("report", carried.as_bytes())?;
        for stale in [self.exit(), self.pid()] {
            match fs::remove_file(&stale) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        dir.rewrite_in_place("start.log", b"")?;
        crate::write_atomic(&self.launch(), tab_id.to_string().as_bytes())
    }

    /// Whether the runner files (`report`, `exit`, `runner.pid`) are from the
    /// launch of Start tab `tab_id`. Read it before them. A folder with no
    /// `launch` file at all was never launched by number and counts.
    pub fn is_launch(&self, tab_id: u64) -> bool {
        match fs::read_to_string(self.launch()) {
            Ok(text) => text.trim().parse::<u64>().ok() == Some(tab_id),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        }
    }

    /// Make the folder and `HARNESS_ENV_DIR` (each one made here 0700).
    pub fn create(&self) -> io::Result<()> {
        os_compat::private_fs::create_private_dirs(&self.state_dir())
    }

    /// The built-in backend's compose override, in `HARNESS_ENV_DIR`: the
    /// shipped start script sends it to the machine.
    pub fn compose_override(&self) -> PathBuf {
        self.state_dir().join("compose.override.yaml")
    }

    /// Write [`Self::compose_override`] whole or not at all, after
    /// [`Self::create`].
    pub fn write_compose_override(&self, yaml: &str) -> io::Result<()> {
        crate::write_atomic(&self.compose_override(), yaml.as_bytes())
    }

    /// Commit the launch of Start tab `tab_id`, whose stop copy was staged
    /// ([`stage_stop_script`], `staged` says whether there is one): the
    /// staged copy becomes `stop.sh` (or, with none, `stop.sh` goes), then
    /// [`Self::prepare_launch`]. Until this returns `Ok`, the last launch's
    /// stop copy and report are what is there: on an error both are put
    /// back, so a Start that fails leaves the old backend its own cleanup.
    ///
    /// The last launch's copy, report and launch number are kept aside
    /// until the launch's result is known: [`Self::undo_launch`] puts them
    /// back when its runner never ran, [`Self::finish_launch`] lets them go
    /// (with the older launches' stop parts) when it ran or may have.
    pub fn commit_launch(&self, tab_id: u64, staged: bool) -> io::Result<()> {
        // Leftovers of a launch whose result was never known (the app
        // quit): its commit is the one there now, so they are stale.
        self.discard_backups()?;
        let report = fs::read(self.report()).ok();
        let stop = self.stop_script();
        // A copy, not a move: `stop.sh` is never missing while the last
        // launch is still the one on record.
        if stop.exists() {
            os_compat::private_fs::write_new_file(&self.stop_backup(), &fs::read(&stop)?, 0o700)?;
        }
        if let Some(bytes) = &report {
            crate::write_atomic(&self.report_backup(), bytes)?;
        }
        let last = match fs::read_to_string(self.launch()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        // Written last: its presence says the backups are complete.
        crate::write_atomic(&self.launch_backup(), last.as_bytes())?;
        let committed = (|| {
            if staged {
                fs::rename(self.stop_staged(), &stop)?;
            } else {
                remove_file(&stop)?;
            }
            self.prepare_launch(tab_id)
        })();
        if let Err(e) = committed {
            let _ = self.undo_launch(tab_id);
            let _ = remove_file(&self.stop_staged());
            return Err(e);
        }
        Ok(())
    }

    /// The launch of Start tab `tab_id` was committed but its runner never
    /// ran: put the last launch's stop copy, report and number back, so its
    /// backend keeps its own cleanup. Nothing happens when no committed
    /// launch is waiting for its result.
    pub fn undo_launch(&self, tab_id: u64) -> io::Result<()> {
        let last = match fs::read_to_string(self.launch_backup()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let stop = self.stop_script();
        if self.stop_backup().exists() {
            fs::rename(self.stop_backup(), &stop)?;
        } else {
            remove_file(&stop)?;
        }
        if self.report_backup().exists() {
            fs::rename(self.report_backup(), self.report())?;
        } else {
            remove_file(&self.report())?;
        }
        if last.trim().is_empty() {
            remove_file(&self.launch())?;
        } else {
            crate::write_atomic(&self.launch(), last.as_bytes())?;
        }
        remove_dir(&self.stop_parts(tab_id))?;
        remove_file(&self.launch_backup())
    }

    /// The launch of Start tab `tab_id` ran (or may have): the last
    /// launch's kept files and the older launches' stop parts go. Tidying
    /// only: it never undoes the launch.
    pub fn finish_launch(&self, tab_id: u64) {
        let _ = self.discard_backups();
        let keep = format!("stop.d.{tab_id}");
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if (name == "stop.d" || name.starts_with("stop.d.")) && name != keep {
                    let _ = remove_dir(&entry.path());
                }
            }
        }
    }

    /// Drop what [`Self::commit_launch`] kept aside, the marker first.
    fn discard_backups(&self) -> io::Result<()> {
        remove_file(&self.launch_backup())?;
        remove_file(&self.stop_backup())?;
        remove_file(&self.report_backup())
    }

    /// Delete the folder (the record closed after its task went). Only a
    /// valid name's folder, directly under `environments/`, is removed.
    pub fn remove(&self) -> io::Result<()> {
        if !self.valid || self.dir.parent() != Some(self.root.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not an environment folder", self.dir.display()),
            ));
        }
        match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The runner's pid, when it wrote one.
    pub fn read_pid(&self) -> Option<u32> {
        fs::read_to_string(self.pid()).ok()?.trim().parse().ok()
    }

    /// The start runner's exit status, when it wrote one.
    pub fn read_exit(&self) -> Option<i32> {
        fs::read_to_string(self.exit()).ok()?.trim().parse().ok()
    }

    /// The report file's text, empty when there is none.
    pub fn read_report(&self) -> String {
        fs::read_to_string(self.report()).unwrap_or_default()
    }
}

/// Write a script copy new (a link or a stale file there is removed
/// first), runnable by this user only.
fn write_script(path: &Path, bytes: &[u8]) -> io::Result<()> {
    os_compat::private_fs::write_new_file(path, bytes, 0o700)
}

fn write_part(dir: &Path, i: usize, script: &Script) -> io::Result<PathBuf> {
    let name = Path::new(&script.file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "script".into());
    let part = dir.join(format!("{:02}-{name}", i + 1));
    write_script(&part, &script.bytes)?;
    Ok(part)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Stage the stop copy of the launch of Start tab `tab_id`: the approved
/// stop scripts' bytes, mode 700, so Stop runs what was approved at Start
/// whatever happens to the project's scripts later. One script is staged
/// byte for byte; several are copied to `stop.d.<tab_id>/` and the staged
/// script runs each in order, stopping at the first failure. Nothing of
/// the current copy changes until [`EnvFiles::commit_launch`]. Returns
/// whether there is a copy.
pub fn stage_stop_script(src: &[Script], files: &EnvFiles, tab_id: u64) -> io::Result<bool> {
    os_compat::private_fs::create_private_dirs(&files.dir)?;
    let staged = files.stop_staged();
    let parts = files.stop_parts(tab_id);
    remove_dir(&parts)?;
    remove_file(&staged)?;
    match src {
        [] => Ok(false),
        [one] => {
            write_script(&staged, &one.bytes)?;
            Ok(true)
        }
        many => {
            os_compat::private_fs::create_private_dirs(&parts)?;
            let mut body = String::from("#!/bin/sh\n# Generated by openOrchestra. Do not edit.\n");
            for (i, script) in many.iter().enumerate() {
                let part = write_part(&parts, i, script)?;
                body.push_str(&format!(
                    "{} || exit $?\n",
                    crate::shell_quote(&part.to_string_lossy())
                ));
            }
            write_script(&staged, body.as_bytes())?;
            Ok(true)
        }
    }
}

/// Take the stop copy at once, outside a launch: [`stage_stop_script`] and
/// install it as `stop.sh` (with none, `stop.sh` goes). Returns whether
/// there is a copy.
pub fn copy_stop_script(src: &[Script], files: &EnvFiles) -> io::Result<bool> {
    let staged = stage_stop_script(src, files, 0)?;
    if staged {
        fs::rename(files.stop_staged(), files.stop_script())?;
    } else {
        remove_file(&files.stop_script())?;
    }
    Ok(staged)
}

/// Copy the approved start scripts' bytes to `start.d/` (mode 700), for the
/// runner to run: an edit to the project's scripts after approval never
/// reaches a Start. Returns the copies in order.
pub fn copy_start_scripts(src: &[Script], files: &EnvFiles) -> io::Result<Vec<PathBuf>> {
    let parts = files.start_parts();
    if parts.exists() {
        fs::remove_dir_all(&parts)?;
    }
    os_compat::private_fs::create_private_dirs(&parts)?;
    src.iter()
        .enumerate()
        .map(|(i, script)| write_part(&parts, i, script))
        .collect()
}

/// The last `n` lines of the file at `path` (empty when it is missing),
/// read from at most the last [`TAIL_BYTES`] of it, so a huge log (or one
/// huge line) costs no more than that.
pub fn tail_lines(path: &Path, n: usize) -> String {
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(from)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::with_capacity((len - from) as usize);
    if file.take(TAIL_BYTES).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    // Cut mid-file: the first line is partial, unless it is all there is.
    if from > 0 {
        if let Some(nl) = bytes.iter().position(|b| *b == b'\n').filter(|nl| nl + 1 < bytes.len()) {
            bytes.drain(..=nl);
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stop_copy_is_byte_for_byte_and_outlives_its_source() {
        let tmp = tempfile::tempdir().unwrap();
        let body = b"#!/bin/sh\necho stopping \xe2\x9c\x93\n";
        let files = EnvFiles::new(tmp.path(), "oo-t-web");
        assert!(copy_stop_script(&[script("stop.sh", body)], &files).unwrap());
        assert_eq!(fs::read(files.stop_script()).unwrap(), body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(files.stop_script()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    fn script(name: &str, body: &[u8]) -> Script {
        Script { file_name: name.into(), bytes: body.to_vec() }
    }

    #[test]
    fn no_stop_script_leaves_no_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        copy_stop_script(&[script("stop.sh", b"echo\n")], &files).unwrap();
        assert!(!copy_stop_script(&[], &files).unwrap());
        assert!(!files.stop_script().exists());
    }

    #[cfg(unix)]
    #[test]
    fn several_stop_scripts_run_in_order_until_one_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("log");
        let mk = |name: &str, body: String| script(name, body.as_bytes());
        let a = mk("a.sh", format!("#!/bin/sh\necho a >> '{}'\n", log.display()));
        let b = mk("b.sh", format!("#!/bin/sh\necho b >> '{}'\nexit 3\n", log.display()));
        let c = mk("c.sh", format!("#!/bin/sh\necho c >> '{}'\n", log.display()));
        let files = EnvFiles::new(tmp.path(), "e");
        assert!(copy_stop_script(&[a, b, c], &files).unwrap());
        let out = std::process::Command::new("sh").arg(files.stop_script()).output().unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(fs::read_to_string(&log).unwrap(), "a\nb\n");
    }

    #[test]
    fn start_copies_are_the_approved_bytes_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        let copies = copy_start_scripts(
            &[script("/repo/hooks/a.sh", b"one"), script("b.sh", b"two")],
            &files,
        )
        .unwrap();
        assert_eq!(copies, vec![files.start_parts().join("01-a.sh"), files.start_parts().join("02-b.sh")]);
        assert_eq!(fs::read(&copies[0]).unwrap(), b"one");
        assert_eq!(fs::read(&copies[1]).unwrap(), b"two");
        // A later Start with one script leaves no old copy behind.
        let again = copy_start_scripts(&[script("c.sh", b"three")], &files).unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(fs::read_dir(files.start_parts()).unwrap().count(), 1);
    }

    #[test]
    fn a_huge_log_is_tailed_from_its_end_only() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("log");
        let mut text = String::new();
        for i in 0..20_000 {
            text.push_str(&format!("line {i}\n"));
        }
        fs::write(&p, &text).unwrap();
        let tail = tail_lines(&p, 3);
        assert_eq!(tail, "line 19997\nline 19998\nline 19999");
        // One line longer than the cap comes back cut to the cap.
        let long = "x".repeat(3 * TAIL_BYTES as usize);
        fs::write(&p, &long).unwrap();
        assert_eq!(tail_lines(&p, 40).len(), TAIL_BYTES as usize);
    }

    #[test]
    fn tail_keeps_the_last_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("log");
        fs::write(&p, "1\n2\n3\n4\n").unwrap();
        assert_eq!(tail_lines(&p, 2), "3\n4");
        assert_eq!(tail_lines(&p, 40), "1\n2\n3\n4");
        assert_eq!(tail_lines(&tmp.path().join("none"), 3), "");
    }

    #[test]
    fn a_start_from_ended_does_not_take_the_last_launchs_files_for_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        // Launch 3 ran, reported gone=1 and exited.
        files.prepare_launch(3).unwrap();
        fs::write(files.report(), "id=vm-1\ngone=1\n").unwrap();
        fs::write(files.exit(), "0\n").unwrap();
        fs::write(files.pid(), "123\n").unwrap();
        assert!(files.is_launch(3));
        // Start again: the record now names tab 7, while the launch is
        // still being prepared. The old files are not tab 7's.
        assert!(!files.is_launch(7));
        files.prepare_launch(7).unwrap();
        assert!(files.is_launch(7));
        assert_eq!(files.read_exit(), None);
        assert_eq!(files.read_pid(), None);
        let report = crate::parse(&files.read_report());
        assert!(!report.gone, "gone=1 does not carry over");
        assert_eq!(report.id.as_deref(), Some("vm-1"), "the id does");
    }

    #[test]
    fn a_failed_launch_keeps_the_last_launchs_stop_copy_and_report() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        // Launch 3 committed with stop A and reported its VM.
        assert!(stage_stop_script(&[script("stop.sh", b"A")], &files, 3).unwrap());
        files.commit_launch(3, true).unwrap();
        fs::write(files.report(), "id=vm-1\nurl=https://a\n").unwrap();
        // Launch 7 stages a different stop script: nothing changes yet.
        assert!(stage_stop_script(&[script("stop.sh", b"B")], &files, 7).unwrap());
        assert_eq!(fs::read(files.stop_script()).unwrap(), b"A");
        // Its commit fails (the start log cannot be written).
        fs::remove_file(files.start_log()).unwrap();
        fs::create_dir(files.start_log()).unwrap();
        assert!(files.commit_launch(7, true).is_err());
        assert_eq!(fs::read(files.stop_script()).unwrap(), b"A", "Stop runs the original bytes");
        assert_eq!(files.read_report(), "id=vm-1\nurl=https://a\n");
        assert!(files.is_launch(3) && !files.is_launch(7));
        assert!(!files.stop_staged().exists());
        // A later launch commits: its copy, the old parts gone.
        fs::remove_dir(files.start_log()).unwrap();
        let two = [script("a.sh", b"x"), script("b.sh", b"y")];
        assert!(stage_stop_script(&two, &files, 9).unwrap());
        files.commit_launch(9, true).unwrap();
        files.finish_launch(9);
        assert!(files.is_launch(9));
        assert!(files.stop_parts(9).is_dir());
        assert!(fs::read_to_string(files.stop_script()).unwrap().contains("stop.d.9"));
        // And one with no stop script removes the copy.
        assert!(!stage_stop_script(&[], &files, 11).unwrap());
        files.commit_launch(11, false).unwrap();
        assert!(!files.stop_script().exists());
        assert!(files.stop_parts(9).exists(), "kept until launch 11's result is known");
        files.finish_launch(11);
        assert!(!files.stop_parts(9).exists());
    }

    #[test]
    fn a_committed_launch_that_never_ran_puts_the_last_one_back() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        // Launch 3 ran with two stop scripts and reported its VM.
        let two = [script("a.sh", b"x"), script("b.sh", b"y")];
        assert!(stage_stop_script(&two, &files, 3).unwrap());
        files.commit_launch(3, true).unwrap();
        files.finish_launch(3);
        fs::write(files.report(), "id=vm-1\nurl=https://a\n").unwrap();
        let copy = fs::read(files.stop_script()).unwrap();
        // Launch 7 has no stop script; it commits, then tmux never ran it.
        assert!(!stage_stop_script(&[], &files, 7).unwrap());
        files.commit_launch(7, false).unwrap();
        assert!(files.is_launch(7) && !files.stop_script().exists());
        files.undo_launch(7).unwrap();
        assert_eq!(fs::read(files.stop_script()).unwrap(), copy, "launch 3's copy is back");
        assert!(files.stop_parts(3).is_dir(), "with the parts it runs");
        assert_eq!(files.read_report(), "id=vm-1\nurl=https://a\n");
        assert!(files.is_launch(3) && !files.is_launch(7));
        // Undone once, a second undo changes nothing.
        files.undo_launch(7).unwrap();
        assert!(files.is_launch(3));
        // A first launch that never ran leaves no launch number behind.
        let fresh = EnvFiles::new(tmp.path(), "f");
        assert!(stage_stop_script(&[script("stop.sh", b"S")], &fresh, 2).unwrap());
        fresh.commit_launch(2, true).unwrap();
        fresh.undo_launch(2).unwrap();
        assert!(!fresh.stop_script().exists() && !fresh.launch().exists());
    }

    #[test]
    fn a_damaged_name_never_reaches_outside_the_environments_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let neighbor = tmp.path().join("neighbor");
        fs::create_dir_all(neighbor.join("keep")).unwrap();
        fs::create_dir_all(env_root(tmp.path())).unwrap();
        let abs = neighbor.to_string_lossy().into_owned();
        for bad in ["", "..", "../neighbor", "a/b", abs.as_str()] {
            let files = EnvFiles::new(tmp.path(), bad);
            assert_eq!(files.dir.parent(), Some(env_root(tmp.path()).as_path()), "{bad:?}");
            assert!(files.remove().is_err(), "{bad:?}");
        }
        assert!(neighbor.join("keep").is_dir());
        assert!(env_root(tmp.path()).is_dir());
    }

    #[test]
    fn a_folder_from_before_numbered_launches_counts_as_current() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        files.create().unwrap();
        assert!(files.is_launch(5));
    }

    #[test]
    fn exit_and_pid_files_are_read_when_written() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "e");
        files.create().unwrap();
        assert!(files.state_dir().is_dir());
        assert_eq!(files.read_exit(), None);
        fs::write(files.exit(), "3\n").unwrap();
        fs::write(files.pid(), "123\n").unwrap();
        assert_eq!(files.read_exit(), Some(3));
        assert_eq!(files.read_pid(), Some(123));
        files.remove().unwrap();
        assert!(!files.dir.exists());
        files.remove().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn environment_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "oo-t-web");
        let parts = copy_start_scripts(&[script("a.sh", b"echo a\n")], &files).unwrap();
        stage_stop_script(&[script("s1.sh", b"echo 1\n"), script("s2.sh", b"echo 2\n")], &files, 7)
            .unwrap();
        files.commit_launch(7, true).unwrap();
        crate::write_runner(&[], tmp.path(), &parts, &files).unwrap();
        crate::EnvSettings::default().save(tmp.path()).unwrap();
        drop(crate::lock(tmp.path()).unwrap());
        for file in [files.report(), files.start_log(), files.launch(), env_root(tmp.path()).join(".lock"), crate::EnvSettings::path(tmp.path())] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        for script in [files.runner(), files.stop_script(), parts[0].clone()] {
            assert_eq!(mode(&script), 0o700, "{}", script.display());
        }
        for dir in [env_root(tmp.path()), files.dir.clone(), files.state_dir(), files.start_parts(), files.stop_parts(7)] {
            assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        }
        for part in fs::read_dir(files.stop_parts(7)).unwrap() {
            assert_eq!(mode(&part.unwrap().path()), 0o700);
        }
    }

    #[test]
    fn the_compose_override_is_written_into_the_state_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let files = EnvFiles::new(tmp.path(), "oo-t-web");
        files.create().unwrap();
        files.write_compose_override("services: {}\n").unwrap();
        assert_eq!(files.compose_override(), files.state_dir().join("compose.override.yaml"));
        assert_eq!(fs::read_to_string(files.compose_override()).unwrap(), "services: {}\n");
        files.write_compose_override("x: 1\n").unwrap();
        assert_eq!(fs::read_to_string(files.compose_override()).unwrap(), "x: 1\n");
    }
}
