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
}

impl EnvFiles {
    pub fn new(data_dir: &Path, name: &str) -> Self {
        EnvFiles {
            dir: env_root(data_dir).join(name),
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
    /// Copies of each stop script when the phase lists several.
    pub fn stop_parts(&self) -> PathBuf {
        self.dir.join("stop.d")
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
        fs::write(self.report(), carried)?;
        for stale in [self.exit(), self.pid()] {
            match fs::remove_file(&stale) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        fs::write(self.start_log(), "")?;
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

    /// Make the folder and `HARNESS_ENV_DIR`.
    pub fn create(&self) -> io::Result<()> {
        fs::create_dir_all(self.state_dir())
    }

    /// Delete the folder (the record closed after its task went).
    pub fn remove(&self) -> io::Result<()> {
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

fn make_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn write_part(dir: &Path, i: usize, script: &Script) -> io::Result<PathBuf> {
    let name = Path::new(&script.file_name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "script".into());
    let part = dir.join(format!("{:02}-{name}", i + 1));
    fs::write(&part, &script.bytes)?;
    make_executable(&part)?;
    Ok(part)
}

/// Take the stop copy: the approved stop scripts' bytes, written into the
/// environment's folder with mode 755, so Stop runs what was approved at
/// Start whatever happens to the project's scripts later. One script
/// becomes `stop.sh`; several are copied to `stop.d/` and `stop.sh` runs
/// each in order, stopping at the first failure. With none, any old copy is
/// removed. Returns whether there is a copy.
pub fn copy_stop_script(src: &[Script], files: &EnvFiles) -> io::Result<bool> {
    fs::create_dir_all(&files.dir)?;
    let stop = files.stop_script();
    let parts = files.stop_parts();
    if parts.exists() {
        fs::remove_dir_all(&parts)?;
    }
    match src {
        [] => {
            match fs::remove_file(&stop) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            Ok(false)
        }
        [one] => {
            fs::write(&stop, &one.bytes)?;
            make_executable(&stop)?;
            Ok(true)
        }
        many => {
            fs::create_dir_all(&parts)?;
            let mut body = String::from("#!/bin/sh\n# Generated by openOrchestra. Do not edit.\n");
            for (i, script) in many.iter().enumerate() {
                let part = write_part(&parts, i, script)?;
                body.push_str(&format!(
                    "{} || exit $?\n",
                    crate::shell_quote(&part.to_string_lossy())
                ));
            }
            fs::write(&stop, body)?;
            make_executable(&stop)?;
            Ok(true)
        }
    }
}

/// Copy the approved start scripts' bytes to `start.d/` (mode 755), for the
/// runner to run: an edit to the project's scripts after approval never
/// reaches a Start. Returns the copies in order.
pub fn copy_start_scripts(src: &[Script], files: &EnvFiles) -> io::Result<Vec<PathBuf>> {
    let parts = files.start_parts();
    if parts.exists() {
        fs::remove_dir_all(&parts)?;
    }
    fs::create_dir_all(&parts)?;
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
            assert_eq!(mode & 0o777, 0o755);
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
}
