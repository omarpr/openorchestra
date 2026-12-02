//! Reading a workflow's files from disk within limits: regular files only,
//! never through a link, never blocking on a pipe or device, and bounded in
//! size and number, so a hostile or broken workflow folder can't hang or
//! bloat whoever loads it.

use std::io::{self, Read as _};
use std::path::Path;

/// The most one workflow file may hold.
pub const MAX_WORKFLOW_FILE_BYTES: u64 = 256 * 1024;
/// The most one workflow's files may hold in all.
pub const MAX_WORKFLOW_BYTES: u64 = 2 * 1024 * 1024;
/// The most prompt files one workflow may have.
pub const MAX_PROMPT_FILES: usize = 200;

/// `Err` when a workflow has more than [`MAX_PROMPT_FILES`] prompt files.
pub fn check_prompt_count(count: usize) -> io::Result<()> {
    if count > MAX_PROMPT_FILES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the workflow has more than {MAX_PROMPT_FILES} prompt files"),
        ));
    }
    Ok(())
}

/// Read workflow file `path` as text, taking what it holds from `budget`
/// (the bytes the workflow's files may still hold in all; start it at
/// [`MAX_WORKFLOW_BYTES`]). Only a regular file: checked without following
/// a link before it is opened, and again on what was opened (never through
/// a link, and without blocking on a pipe or device), so a special file
/// can't hang the read. At most [`MAX_WORKFLOW_FILE_BYTES`] and what
/// `budget` has left are read; past either, `Err` says so.
pub fn read_workflow_file(path: &Path, budget: &mut u64) -> io::Result<String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let not_regular =
        || io::Error::new(io::ErrorKind::InvalidData, format!("{name} is not a regular file"));
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(not_regular());
    }
    let file = open_no_follow(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    let cap = MAX_WORKFLOW_FILE_BYTES.min(*budget);
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        let why = if cap < MAX_WORKFLOW_FILE_BYTES {
            format!(
                "the workflow's files are over {} MB in all",
                MAX_WORKFLOW_BYTES / (1024 * 1024)
            )
        } else {
            format!("{name} is over {} KB", MAX_WORKFLOW_FILE_BYTES / 1024)
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    *budget -= bytes.len() as u64;
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, format!("{name} is not UTF-8 text"))
    })
}

/// Open `path` to read, never through a link and without waiting on a
/// pipe or device.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Open `path` to read. A link was refused before (`symlink_metadata`),
/// and Windows has no FIFO in a folder to block on.
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    std::fs::File::open(path)
}
