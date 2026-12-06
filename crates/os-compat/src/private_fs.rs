//! Private files for the app's own state: folders only the user can enter
//! (0700), files only the user can read (0600), written through a fresh temp
//! file and a rename so a reader never sees half a file and a link at the
//! target is replaced, never written through.
//!
//! Some of the app's files sit in folders an agent can write (a task's
//! folder, a worktree's state folder). There [`PrivateDir`] opens the folder
//! once, refusing a link at it or at any folder below the trusted base it
//! walks, and creates, appends to or replaces files relative to that open
//! folder, so a folder swapped for a link afterwards changes nothing.
//!
//! On Windows the modes are no-ops (files get [`crate::fs::restrict_to_user`])
//! and folders are checked by path.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Make `dir` a plain folder with mode 0700 (its missing parents are made
/// 0700 too). A link or a file at `dir` is an error, not followed.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    // Opened without following a link, and the mode set on the open
    // folder: a link swapped in between a check and a chmod by path can't
    // pass the mode on to what it points at.
    PrivateDir::open_tail(dir)?.make_private()
}

/// Create `dir` and any missing parents, each one made here with mode 0700.
/// Folders already there are left as they are.
pub fn create_private_dirs(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Create the one folder `dir` with mode 0700; an error if anything is
/// already there.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)
}

/// Write `bytes` to `path` readable by this user only, atomically: missing
/// folders are made 0700, then [`replace_file`]. For files in the app's own
/// folders; in a folder an agent can write, use [`PrivateDir`].
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_private_dirs(parent)?;
    }
    replace_file(path, bytes)
}

/// Write `bytes` to `path` by creating a fresh temp file beside it (mode
/// 0600) and renaming it over `path`: a link at `path` is replaced, never
/// written through, and a reader never sees half a file.
pub fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_file_with_mode(path, bytes, 0o600)
}

/// [`replace_file`] with the new file's `mode` (unix) set before it is
/// renamed in, so `path` never has another mode, even for a moment.
pub fn replace_file_with_mode(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let mut attempts = 0;
    let (tmp, mut file) = loop {
        let tmp = parent.join(temp_name(&name));
        match create_new(&tmp, mode) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 16 => attempts += 1,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    match written.and_then(|()| fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Create `path` new with `mode` (unix) and write `bytes`. Whatever was at
/// `path` (a stale file, a link) is removed first, never followed or reused.
pub fn write_new_file(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    remove_if_present(path)?;
    let mut file = create_new(path, mode)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Remove the file or link at `path` (never what a link points at); one
/// already gone is fine.
pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Open `path` for writing only if nothing is there yet (`O_EXCL`: a link
/// at `path` is an error, not followed), with `mode` on unix.
pub fn create_new(path: &Path, mode: u32) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    let file = options.open(path)?;
    // The umask may have taken bits off. Set on the open file, never by
    // path: the path may name something else by now.
    set_file_mode(&file, mode)?;
    #[cfg(windows)]
    restrict_best_effort(path);
    Ok(file)
}

/// Limit the new file at `path` to this user. Best effort: some volumes
/// (exFAT, some network shares) take no access list, and a write there
/// should still work.
#[cfg(windows)]
fn restrict_best_effort(path: &Path) {
    if let Err(e) = crate::fs::restrict_to_user(path) {
        eprintln!(
            "[openorchestra] could not limit {} to this user: {e}",
            path.display()
        );
    }
}

/// Write `bytes` to `path`, which sits below `base`: every folder from
/// `base` down is opened without following a link (missing ones are made
/// 0700) and the file is replaced as [`PrivateDir::replace`] does.
pub fn write_private_under(base: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (dir, name) = PrivateDir::open_parent_of(base, path)?;
    dir.replace(name, bytes)
}

/// Append `bytes` to `path`, which sits below `base`, as
/// [`PrivateDir::append`] does, opening every folder from `base` down
/// without following a link.
pub fn append_private_under(base: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (dir, name) = PrivateDir::open_parent_of(base, path)?;
    dir.append(name, bytes)
}

/// A folder opened once, without following a link at it or at any folder
/// between it and the trusted base it was reached from. Files are made,
/// appended to and replaced relative to the open folder (unix), so a link
/// put in its place later is never followed.
#[derive(Debug)]
pub struct PrivateDir {
    path: PathBuf,
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
}

impl PrivateDir {
    /// Open `base` (trusted, followed as given, made 0700 when missing),
    /// then each folder of `rel` below it without following a link; a
    /// missing one is made with mode 0700. `rel` must be plain names (no
    /// `..`, not absolute).
    pub fn open(base: &Path, rel: &Path) -> io::Result<Self> {
        let names = plain_components(rel)?;
        if !base.as_os_str().is_empty() && fs::symlink_metadata(base).is_err() {
            create_private_dirs(base)?;
        }
        let mut dir = Self::open_base(base)?;
        for name in names {
            dir = dir.subdir(name)?;
        }
        Ok(dir)
    }

    /// Open `base` (trusted, followed as given) and each folder of `rel`
    /// below it as [`Self::open`] does, but make nothing: a missing folder
    /// is `NotFound`. For reading what an agent may have put there.
    pub fn open_existing(base: &Path, rel: &Path) -> io::Result<Self> {
        let names = plain_components(rel)?;
        let mut dir = Self::open_base(base)?;
        for name in names {
            dir = dir.existing_subdir(name)?;
        }
        Ok(dir)
    }

    /// Open `dir` with its parent as the trusted base: `dir` itself (and
    /// anything opened from it) is never followed if it is a link.
    pub fn open_tail(dir: &Path) -> io::Result<Self> {
        let parent = dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = dir.file_name().ok_or_else(|| not_plain_folder(dir))?;
        Self::open(parent, Path::new(name))
    }

    /// The folder holding `path` (opened from `base` as [`Self::open`]
    /// does) and the file's name in it.
    pub fn open_parent_of<'a>(base: &Path, path: &'a Path) -> io::Result<(Self, &'a OsStr)> {
        let name = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} names no file", path.display()),
            )
        })?;
        let parent = path.parent().unwrap_or(Path::new(""));
        let rel = parent.strip_prefix(base).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not under {}", path.display(), base.display()),
            )
        })?;
        Ok((Self::open(base, rel)?, name))
    }

    /// The folder's path, as it was reached.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Open (making it 0700 when missing) the folder `name` inside this
    /// one. A link or a file there is an error, not followed.
    pub fn subdir(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = plain_name(name.as_ref())?;
        self.open_subdir(name)
    }

    /// Open the folder `name` inside this one without making it. A link
    /// or a file there is an error, not followed; a missing one `NotFound`.
    pub fn existing_subdir(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = plain_name(name.as_ref())?;
        self.open_existing_subdir(name)
    }

    /// Open the file `name` here for reading, only if it is a plain file:
    /// a link is not followed, a pipe or a device is refused without
    /// waiting on it, and a file with another name elsewhere (a hard link)
    /// is refused too. Read through a cap ([`Self::read_capped`]).
    pub fn open_read(&self, name: impl AsRef<OsStr>) -> io::Result<fs::File> {
        let name = plain_name(name.as_ref())?;
        self.open_read_at(name)
    }

    /// The bytes of the plain file `name` here ([`Self::open_read`]), at
    /// most `cap` of them: a longer file is an `InvalidData` error.
    pub fn read_capped(&self, name: impl AsRef<OsStr>, cap: u64) -> io::Result<Vec<u8>> {
        let path = self.path.join(name.as_ref());
        read_to_cap(self.open_read(name)?, cap, &path)
    }

    /// The names of the entries in this folder, read from the open folder
    /// (unix), never `.` or `..`.
    pub fn names(&self) -> io::Result<Vec<std::ffi::OsString>> {
        self.read_names()
    }

    /// Make this folder 0700, through the open folder (unix).
    pub fn make_private(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unix_impl::fchmod(self.fd.as_raw_fd(), 0o700)
        }
        #[cfg(not(unix))]
        Ok(())
    }

    /// Whether anything (a link included, never followed) is at `name`.
    pub fn exists(&self, name: impl AsRef<OsStr>) -> bool {
        let Ok(name) = plain_name(name.as_ref()) else {
            return false;
        };
        self.lstat_exists(name)
    }

    /// Create the file `name` new (nothing may be there, a link included)
    /// with `mode` (unix).
    pub fn create_new(&self, name: impl AsRef<OsStr>, mode: u32) -> io::Result<fs::File> {
        let name = plain_name(name.as_ref())?;
        self.create_new_at(name, mode)
    }

    /// Open the file `name` for appending, making it 0600 when missing. A
    /// link there is an error; an existing file is made 0600.
    pub fn open_append(&self, name: impl AsRef<OsStr>) -> io::Result<fs::File> {
        let name = plain_name(name.as_ref())?;
        self.open_existing_or_new(name, true)
    }

    /// Append `bytes` to the file `name` ([`Self::open_append`]) in one write.
    pub fn append(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        self.open_append(name)?.write_all(bytes)
    }

    /// Open (making it 0600 when missing) the file `name` to hold a lock on,
    /// without truncating it. A link there is an error, not followed.
    pub fn open_lock(&self, name: impl AsRef<OsStr>) -> io::Result<fs::File> {
        let name = plain_name(name.as_ref())?;
        self.open_existing_or_new(name, false)
    }

    /// Make the file `name` hold just `bytes`, in place: the same file
    /// (anything that has it open keeps writing to it), emptied and written,
    /// made 0600. A link there is an error, not followed.
    pub fn rewrite_in_place(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        let mut file = self.open_lock(name)?;
        file.set_len(0)?;
        file.write_all(bytes)
    }

    /// Remove the file or link `name` (never what a link points at); one
    /// already gone is fine.
    pub fn remove_file(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = plain_name(name.as_ref())?;
        match self.remove_at(name) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Remove `name` here and everything under it, walking through the open
    /// folders (unix): a link anywhere in it, `name` included, is removed
    /// itself and never followed. One already gone is fine.
    pub fn remove_tree(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = plain_name(name.as_ref())?;
        self.remove_tree_at(name, MAX_TREE_DEPTH)
    }

    /// Replace the file `name` with `bytes`: a fresh temp file (0600) made
    /// in this folder and renamed over `name`. A link at `name` is
    /// replaced, never written through.
    pub fn replace(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        let name = plain_name(name.as_ref())?;
        let display = name.to_string_lossy().into_owned();
        let mut attempts = 0;
        let (tmp, mut file) = loop {
            let tmp = temp_name(&display);
            match self.create_new_at(OsStr::new(&tmp), 0o600) {
                Ok(file) => break (tmp, file),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 16 => {
                    attempts += 1
                }
                Err(e) => return Err(e),
            }
        };
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        match written.and_then(|()| self.rename_at(OsStr::new(&tmp), name)) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = self.remove_at(OsStr::new(&tmp));
                Err(e)
            }
        }
    }
}

/// How deep [`PrivateDir::remove_tree`] goes before it stops.
const MAX_TREE_DEPTH: usize = 64;

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    fn cstr(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name holds a NUL byte"))
    }

    fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
        if ret < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(ret)
        }
    }

    /// The flags every open here takes: never inherited by a child process.
    const CLOEXEC: libc::c_int = libc::O_CLOEXEC;

    pub(super) fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `st` is a valid out-pointer for the call's duration.
        check(unsafe { libc::fstat(fd, &mut st) })?;
        Ok(st)
    }

    pub(super) fn openat(
        dir: libc::c_int,
        name: &OsStr,
        flags: libc::c_int,
        mode: libc::c_uint,
    ) -> io::Result<OwnedFd> {
        let c = cstr(name)?;
        // SAFETY: `c` is a valid C string; the returned fd is owned below.
        let fd = check(unsafe { libc::openat(dir, c.as_ptr(), flags | CLOEXEC, mode) })?;
        // SAFETY: `fd` was just opened and is owned by nothing else.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub(super) fn is_dir(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    pub(super) fn is_file(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFREG
    }

    pub(super) fn fchmod(fd: libc::c_int, mode: u32) -> io::Result<()> {
        // SAFETY: plain syscall on an fd we own.
        check(unsafe { libc::fchmod(fd, mode as libc::mode_t) }).map(|_| ())
    }

    /// Why opening `name` as a folder failed, in words: a link or a file
    /// there reads as "not a plain folder".
    fn folder_error(path: &Path, e: io::Error) -> io::Error {
        match e.raw_os_error() {
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => not_plain_folder(path),
            _ => e,
        }
    }

    impl PrivateDir {
        pub(super) fn open_base(base: &Path) -> io::Result<Self> {
            // The base is trusted and followed as given, but only ever
            // opened as a folder: a pipe there is refused without waiting.
            let path = if base.as_os_str().is_empty() {
                Path::new(".")
            } else {
                base
            };
            let c = cstr(path.as_os_str())?;
            // SAFETY: valid C string; the returned fd is owned below.
            let fd = check(unsafe {
                libc::open(
                    c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK | CLOEXEC,
                )
            })
            .map_err(|e| match e.raw_os_error() {
                Some(libc::ENOTDIR) => not_plain_folder(base),
                _ => e,
            })?;
            // SAFETY: `fd` was just opened and is owned by nothing else.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            if !is_dir(&fstat(fd.as_raw_fd())?) {
                return Err(not_plain_folder(base));
            }
            Ok(PrivateDir {
                path: base.to_path_buf(),
                fd,
            })
        }

        pub(super) fn open_subdir(&self, name: &OsStr) -> io::Result<Self> {
            let path = self.path.join(name);
            let c = cstr(name)?;
            // SAFETY: valid C string and an fd we hold.
            let made = unsafe { libc::mkdirat(self.fd.as_raw_fd(), c.as_ptr(), 0o700) } == 0;
            if !made {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EEXIST) {
                    return Err(e);
                }
            }
            let fd = openat(
                self.fd.as_raw_fd(),
                name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )
            .map_err(|e| folder_error(&path, e))?;
            if made {
                // The umask may have taken bits off.
                fchmod(fd.as_raw_fd(), 0o700)?;
            }
            Ok(PrivateDir { path, fd })
        }

        pub(super) fn lstat_exists(&self, name: &OsStr) -> bool {
            let Ok(c) = cstr(name) else { return false };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: valid C string, fd we hold, valid out-pointer.
            let ret = unsafe {
                libc::fstatat(
                    self.fd.as_raw_fd(),
                    c.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            ret == 0
        }

        pub(super) fn create_new_at(&self, name: &OsStr, mode: u32) -> io::Result<fs::File> {
            let fd = openat(
                self.fd.as_raw_fd(),
                name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
                mode as libc::c_uint,
            )?;
            fchmod(fd.as_raw_fd(), mode)?;
            Ok(fs::File::from(fd))
        }

        pub(super) fn open_existing_or_new(
            &self,
            name: &OsStr,
            append: bool,
        ) -> io::Result<fs::File> {
            let mut flags = libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK;
            if append {
                flags |= libc::O_APPEND;
            }
            let fd = openat(self.fd.as_raw_fd(), name, flags, 0o600)?;
            let st = fstat(fd.as_raw_fd())?;
            // A file with another name elsewhere (a hard link) is not ours
            // to write or chmod.
            if !is_file(&st) || st.st_nlink > 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a plain file", self.path.join(name).display()),
                ));
            }
            // st_mode is u16 on macOS and u32 on Linux.
            #[allow(clippy::unnecessary_cast)]
            let mode = st.st_mode as u32;
            if mode & 0o777 != 0o600 {
                fchmod(fd.as_raw_fd(), 0o600)?;
            }
            // Back to blocking writes now the type is known.
            // SAFETY: fcntl on an fd we own.
            unsafe {
                let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                if fl >= 0 {
                    libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl & !libc::O_NONBLOCK);
                }
            }
            Ok(fs::File::from(fd))
        }

        pub(super) fn open_existing_subdir(&self, name: &OsStr) -> io::Result<Self> {
            let path = self.path.join(name);
            let fd = openat(
                self.fd.as_raw_fd(),
                name,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
                0,
            )
            .map_err(|e| folder_error(&path, e))?;
            Ok(PrivateDir { path, fd })
        }

        pub(super) fn open_read_at(&self, name: &OsStr) -> io::Result<fs::File> {
            let fd = openat(
                self.fd.as_raw_fd(),
                name,
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
                0,
            )
            .map_err(|e| match e.raw_os_error() {
                Some(libc::ELOOP) => not_plain_file(&self.path.join(name)),
                _ => e,
            })?;
            let st = fstat(fd.as_raw_fd())?;
            if !is_file(&st) || st.st_nlink > 1 {
                return Err(not_plain_file(&self.path.join(name)));
            }
            Ok(fs::File::from(fd))
        }

        pub(super) fn read_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
            // A copy of the open folder (never inherited by a child process):
            // closedir closes the fd it is given.
            // SAFETY: fcntl on an fd we hold.
            let fd = check(unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
            // SAFETY: `fd` is a fresh directory fd; on success it is owned by
            // the stream and closed by closedir below.
            let stream = unsafe { libc::fdopendir(fd) };
            if stream.is_null() {
                let e = io::Error::last_os_error();
                // SAFETY: fdopendir failed, so `fd` is still ours to close.
                unsafe { libc::close(fd) };
                return Err(e);
            }
            // The stream may start where an earlier listing of the same open
            // folder left off.
            // SAFETY: `stream` is a valid open directory stream.
            unsafe { libc::rewinddir(stream) };
            let mut names = Vec::new();
            let mut failed = None;
            loop {
                // readdir returns null both at the end and on an error; only
                // errno tells them apart.
                set_errno(0);
                // SAFETY: `stream` is valid; the entry is read before the next
                // call reuses it.
                let entry = unsafe { libc::readdir(stream) };
                if entry.is_null() {
                    let e = io::Error::last_os_error();
                    if e.raw_os_error().is_some_and(|n| n != 0) {
                        failed = Some(e);
                    }
                    break;
                }
                // SAFETY: d_name is a NUL-terminated name inside the entry.
                let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
                let bytes = name.to_bytes();
                if bytes != b"." && bytes != b".." {
                    names.push(OsStr::from_bytes(bytes).to_os_string());
                }
            }
            // SAFETY: closes the stream and its fd, once.
            unsafe { libc::closedir(stream) };
            match failed {
                Some(e) => Err(e),
                None => Ok(names),
            }
        }

        pub(super) fn lstat_at(&self, name: &OsStr) -> io::Result<libc::stat> {
            let c = cstr(name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: valid C string, fd we hold, valid out-pointer.
            check(unsafe {
                libc::fstatat(
                    self.fd.as_raw_fd(),
                    c.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            })?;
            Ok(st)
        }

        pub(super) fn remove_tree_at(&self, name: &OsStr, depth: usize) -> io::Result<()> {
            let st = match self.lstat_at(name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                other => other?,
            };
            if !is_dir(&st) {
                // A file or a link: the entry itself goes, never its target.
                return self.remove_at(name);
            }
            if depth == 0 {
                return Err(io::Error::other(format!(
                    "{} is nested too deep to remove",
                    self.path.join(name).display()
                )));
            }
            let dir = self.open_existing_subdir(name)?;
            for entry in dir.read_names()? {
                dir.remove_tree_at(&entry, depth - 1)?;
            }
            let c = cstr(name)?;
            // SAFETY: valid C string and an fd we hold.
            match check(unsafe {
                libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR)
            }) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other.map(|_| ()),
            }
        }

        pub(super) fn rename_at(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
            let (a, b) = (cstr(from)?, cstr(to)?);
            let fd = self.fd.as_raw_fd();
            // SAFETY: valid C strings and an fd we hold.
            check(unsafe { libc::renameat(fd, a.as_ptr(), fd, b.as_ptr()) }).map(|_| ())
        }

        pub(super) fn remove_at(&self, name: &OsStr) -> io::Result<()> {
            let c = cstr(name)?;
            // SAFETY: valid C string and an fd we hold.
            check(unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), 0) }).map(|_| ())
        }
    }

    fn set_errno(value: libc::c_int) {
        // SAFETY: the calling thread's errno slot, written once.
        unsafe {
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
            {
                *libc::__error() = value;
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                *libc::__errno_location() = value;
            }
        }
    }
}

#[cfg(not(unix))]
mod other_impl {
    use super::*;

    impl PrivateDir {
        pub(super) fn open_base(base: &Path) -> io::Result<Self> {
            if !fs::metadata(base)?.is_dir() {
                return Err(not_plain_folder(base));
            }
            Ok(PrivateDir {
                path: base.to_path_buf(),
            })
        }

        pub(super) fn open_subdir(&self, name: &OsStr) -> io::Result<Self> {
            let path = self.path.join(name);
            match fs::create_dir(&path) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
            if !fs::symlink_metadata(&path)?.is_dir() {
                return Err(not_plain_folder(&path));
            }
            Ok(PrivateDir { path })
        }

        pub(super) fn lstat_exists(&self, name: &OsStr) -> bool {
            fs::symlink_metadata(self.path.join(name)).is_ok()
        }

        pub(super) fn create_new_at(&self, name: &OsStr, mode: u32) -> io::Result<fs::File> {
            create_new(&self.path.join(name), mode)
        }

        pub(super) fn open_existing_or_new(
            &self,
            name: &OsStr,
            append: bool,
        ) -> io::Result<fs::File> {
            let path = self.path.join(name);
            let existing = match fs::symlink_metadata(&path) {
                Ok(m) if !m.is_file() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{} is not a plain file", path.display()),
                    ))
                }
                Ok(_) => true,
                Err(_) => false,
            };
            let file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .append(append)
                .truncate(false)
                .open(&path)?;
            // Only a file made here: one already there keeps its own.
            if !existing {
                super::restrict_best_effort(&path);
            }
            Ok(file)
        }

        pub(super) fn open_existing_subdir(&self, name: &OsStr) -> io::Result<Self> {
            let path = self.path.join(name);
            if !fs::symlink_metadata(&path)?.is_dir() {
                return Err(not_plain_folder(&path));
            }
            Ok(PrivateDir { path })
        }

        pub(super) fn open_read_at(&self, name: &OsStr) -> io::Result<fs::File> {
            let path = self.path.join(name);
            if !fs::symlink_metadata(&path)?.is_file() {
                return Err(not_plain_file(&path));
            }
            crate::fs::open_regular(&path)
        }

        pub(super) fn read_names(&self) -> io::Result<Vec<std::ffi::OsString>> {
            fs::read_dir(&self.path)?
                .map(|e| e.map(|e| e.file_name()))
                .collect()
        }

        pub(super) fn rename_at(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
            fs::rename(self.path.join(from), self.path.join(to))
        }

        pub(super) fn remove_at(&self, name: &OsStr) -> io::Result<()> {
            fs::remove_file(self.path.join(name))
        }

        pub(super) fn remove_tree_at(&self, name: &OsStr, _depth: usize) -> io::Result<()> {
            let path = self.path.join(name);
            let meta = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                other => other?,
            };
            if meta.file_type().is_symlink() {
                // A link (or a junction) itself goes, never its target.
                return fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
            }
            if meta.is_dir() {
                // std's remove_dir_all removes links inside without
                // following them.
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            }
        }
    }
}

/// How much a [`tighten_tree`] walk may look at.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Entries for `root`'s own, for each folder directly in it and for each
    /// folder in those (one task's folder, say): one huge folder can't keep
    /// the others from being looked at.
    pub share: usize,
    /// Entries for the whole walk, so it always ends.
    pub total: usize,
}

/// How a [`tighten_tree`] walk ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tightened {
    /// Some folder had more entries than its share.
    pub share_cut: bool,
    /// The walk stopped at its overall limit.
    pub total_cut: bool,
}

impl Tightened {
    /// Everything was looked at.
    pub fn complete(&self) -> bool {
        !self.share_cut && !self.total_cut
    }
}

/// Take group and other access off what sits below `root`: files keep their
/// owner bits (an executable stays executable), folders become 0700. Links
/// are never followed, nor is anything `skip` names entered; a folder
/// holding `.git` (a repository) and a file with more than one name are
/// left as they are. The walk looks at no more than `limits` allow. Best
/// effort: what can't be opened is passed over.
pub fn tighten_tree(root: &Path, skip: &dyn Fn(&Path) -> bool, limits: Limits) -> Tightened {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mut walk = Walk {
            limits,
            total_left: limits.total,
            out: Tightened::default(),
        };
        if let Ok(dir) = fs::File::open(root) {
            let mut share = limits.share;
            tighten_children(dir.as_raw_fd(), root, skip, &mut walk, &mut share, 0);
        }
        walk.out
    }
    #[cfg(not(unix))]
    {
        let _ = (root, skip, limits);
        Tightened::default()
    }
}

/// A [`tighten_tree`] walk in progress.
#[cfg(unix)]
struct Walk {
    limits: Limits,
    total_left: usize,
    out: Tightened,
}

/// Tighten what is in `dir`, counting each entry against `share` (the
/// folder's own, or the one it shares with the folder above) and the walk's
/// overall limit.
#[cfg(unix)]
fn tighten_children(
    dir_fd: libc::c_int,
    dir: &Path,
    skip: &dyn Fn(&Path) -> bool,
    walk: &mut Walk,
    share: &mut usize,
    depth: usize,
) {
    use std::os::fd::AsRawFd;
    use unix_impl::{fchmod, fstat, is_dir, is_file, openat};
    if depth > 64 {
        return;
    }
    // Names only: each one is opened relative to the folder already open,
    // so a folder swapped meanwhile is never walked into.
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if walk.total_left == 0 {
            walk.out.total_cut = true;
            return;
        }
        if *share == 0 {
            walk.out.share_cut = true;
            return;
        }
        walk.total_left -= 1;
        *share -= 1;
        let name = entry.file_name();
        let path = dir.join(&name);
        if skip(&path) {
            continue;
        }
        let Ok(fd) = openat(
            dir_fd,
            &name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0,
        ) else {
            continue;
        };
        let Ok(st) = fstat(fd.as_raw_fd()) else {
            continue;
        };
        // st_mode is u16 on macOS and u32 on Linux.
        #[allow(clippy::unnecessary_cast)]
        let mode = st.st_mode as u32 & 0o7777;
        if is_dir(&st) {
            let mut git: libc::stat = unsafe { std::mem::zeroed() };
            let dot_git = c".git";
            // SAFETY: valid C string, fd we hold, valid out-pointer.
            let repo = unsafe {
                libc::fstatat(
                    fd.as_raw_fd(),
                    dot_git.as_ptr(),
                    &mut git,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0;
            if repo {
                continue;
            }
            if mode != 0o700 {
                let _ = fchmod(fd.as_raw_fd(), 0o700);
            }
            if depth <= 1 {
                let mut own = walk.limits.share;
                tighten_children(fd.as_raw_fd(), &path, skip, walk, &mut own, depth + 1);
            } else {
                tighten_children(fd.as_raw_fd(), &path, skip, walk, share, depth + 1);
            }
        } else if is_file(&st) && st.st_nlink <= 1 && mode & 0o7077 != 0 {
            let _ = fchmod(fd.as_raw_fd(), mode & 0o700);
        }
    }
}

/// The plain names of `rel`: no `..`, not absolute.
fn plain_components(rel: &Path) -> io::Result<Vec<&OsStr>> {
    let mut names = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(name) => names.push(name),
            Component::CurDir => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a plain relative path", rel.display()),
                ))
            }
        }
    }
    Ok(names)
}

/// The bytes of `path` if it is a regular file ([`crate::fs::open_regular`]:
/// a link at it is not followed, a pipe is refused without waiting), at
/// most `cap` of them: a longer file is an `InvalidData` error.
pub fn read_regular_capped(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    read_to_cap(crate::fs::open_regular(path)?, cap, path)
}

fn read_to_cap(file: fs::File, cap: u64, path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is larger than {cap} bytes", path.display()),
        ));
    }
    Ok(bytes)
}

fn not_plain_file(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is not a plain file", path.display()),
    )
}

fn plain_name(name: &OsStr) -> io::Result<&OsStr> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(n)), None) if n == name => Ok(name),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a plain file name", name.to_string_lossy()),
        )),
    }
}

fn not_plain_folder(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is not a plain folder", path.display()),
    )
}

#[cfg(unix)]
fn set_file_mode(file: &fs::File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_file_mode(_file: &fs::File, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// `.<name>.<unique>.tmp`: a name no other writer is likely to pick (pid,
/// time and a counter). Creating it still refuses anything already there.
fn temp_name(name: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.{}-{nanos:x}-{n}.tmp", std::process::id())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn entries_starting(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| e.path())
            .collect()
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_replaced_file_swaps_a_link_out_and_leaves_its_target_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        let path = tmp.path().join("brief.md");
        symlink(&outside, &path).unwrap();
        replace_file(&path, b"new").unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
        assert!(!fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(mode(&path), 0o600);
        assert!(
            entries_starting(tmp.path(), ".brief.md.").is_empty(),
            "no temp left"
        );
    }

    #[test]
    fn a_new_file_replaces_a_stale_one_and_a_link_with_its_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        let path = tmp.path().join("run.sh");
        symlink(&outside, &path).unwrap();
        write_new_file(&path, b"#!/bin/sh\n", 0o700).unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(mode(&path), 0o700);
        write_new_file(&path, b"again", 0o700).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "again");
    }

    #[test]
    fn a_private_folder_is_0700_and_a_link_there_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("b");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(
            mode(&tmp.path().join("a")),
            0o700,
            "a missing parent is private too"
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let before = mode(&elsewhere);
        let link = tmp.path().join("link");
        symlink(&elsewhere, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        assert_eq!(mode(&elsewhere), before, "the link's target is left alone");
    }

    #[test]
    fn a_private_write_makes_its_missing_folders_0700() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("one").join("two").join("notes.json");
        write_private(&path, b"{}").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&tmp.path().join("one")), 0o700);
        assert_eq!(mode(&tmp.path().join("one").join("two")), 0o700);
    }

    #[test]
    fn a_private_dir_refuses_a_link_at_any_folder_below_its_base() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(base.join("task")).unwrap();
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, base.join("task").join("a2a")).unwrap();
        let err = PrivateDir::open(&base, Path::new("task/a2a/inbox")).unwrap_err();
        assert!(err.to_string().contains("not a plain folder"), "{err}");
        assert!(
            fs::read_dir(&elsewhere).unwrap().next().is_none(),
            "nothing made through the link"
        );
        assert!(PrivateDir::open(&base, Path::new("../x")).is_err());
        let dir = PrivateDir::open(&base, Path::new("task/state")).unwrap();
        assert_eq!(mode(&base.join("task").join("state")), 0o700);
        assert_eq!(dir.path(), base.join("task").join("state"));
    }

    #[test]
    fn a_private_append_creates_0600_tightens_an_old_file_and_refuses_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("logs")).unwrap();
        dir.append("audit.jsonl", b"one\n").unwrap();
        let path = tmp.path().join("logs").join("audit.jsonl");
        assert_eq!(mode(&path), 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        dir.append("audit.jsonl", b"two\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert_eq!(mode(&path), 0o600);

        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        symlink(&outside, tmp.path().join("logs").join("linked.jsonl")).unwrap();
        assert!(dir.append("linked.jsonl", b"x\n").is_err());
        assert!(dir.open_lock("linked.jsonl").is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
        assert!(dir.append("../escape", b"x").is_err());
    }

    #[test]
    fn a_private_dir_keeps_writing_where_it_was_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("a2a")).unwrap();
        // The folder is moved away and a link put in its place.
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::rename(tmp.path().join("a2a"), tmp.path().join("moved")).unwrap();
        symlink(&elsewhere, tmp.path().join("a2a")).unwrap();
        dir.replace("outbox.jsonl", b"x").unwrap();
        dir.create_new("image.png", 0o600).unwrap();
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
        assert_eq!(
            fs::read_to_string(tmp.path().join("moved").join("outbox.jsonl")).unwrap(),
            "x"
        );
        assert!(dir.exists("image.png"));
        assert!(entries_starting(&tmp.path().join("moved"), ".outbox").is_empty());
    }

    #[test]
    fn tightening_a_tree_skips_links_repositories_and_what_it_is_told_to() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state");
        let sub = root.join("factory").join("run");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(root.join("worktrees").join("w")).unwrap();
        fs::create_dir_all(root.join("tasks").join("t").join("repo").join(".git")).unwrap();
        let file = sub.join("run.json");
        let script = sub.join("run.sh");
        let kept = root.join("worktrees").join("w").join("a.txt");
        let in_repo = root.join("tasks").join("t").join("repo").join("README");
        let outside = tmp.path().join("outside.txt");
        for f in [&file, &script, &kept, &in_repo, &outside] {
            fs::write(f, "x").unwrap();
            fs::set_permissions(f, fs::Permissions::from_mode(0o644)).unwrap();
        }
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, sub.join("link")).unwrap();
        let shared = tmp.path().join("shared");
        fs::write(&shared, "x").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&shared, sub.join("hard")).unwrap();
        for d in [&root.join("factory"), &sub] {
            fs::set_permissions(d, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let worktrees = root.join("worktrees");
        assert!(tighten_tree(&root, &|p: &Path| p == worktrees, NO_LIMITS).complete());
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&script), 0o700, "an executable stays executable");
        assert_eq!(mode(&root.join("factory")), 0o700);
        assert_eq!(mode(&sub), 0o700);
        assert_eq!(mode(&kept), 0o644, "a skipped folder is not entered");
        assert_eq!(mode(&in_repo), 0o644, "a repository is not entered");
        assert_eq!(mode(&outside), 0o644, "a link is not followed");
        assert_eq!(mode(&shared), 0o644, "a file with another name is left");
    }

    #[test]
    fn a_write_under_a_base_is_private_and_refuses_links_and_paths_outside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("data");
        let file = base
            .join("tasks")
            .join("t")
            .join("a2a")
            .join("helpers")
            .join("h1.md");
        write_private_under(&base, &file, b"prompt").unwrap();
        append_private_under(
            &base,
            &base.join("tasks").join("t").join("a2a").join("audit.jsonl"),
            b"l\n",
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "prompt");
        assert_eq!(mode(&file), 0o600);
        for dir in ["tasks", "tasks/t", "tasks/t/a2a", "tasks/t/a2a/helpers"] {
            assert_eq!(mode(&base.join(dir)), 0o700, "{dir}");
        }
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, base.join("tasks").join("u")).unwrap();
        let linked = base.join("tasks").join("u").join("pr-feedback.md");
        assert!(write_private_under(&base, &linked, b"x").is_err());
        assert!(append_private_under(&base, &linked, b"x").is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(write_private_under(&base, &tmp.path().join("other.md"), b"x").is_err());
        assert!(!tmp.path().join("other.md").exists());
    }

    #[test]
    fn a_rewrite_in_place_keeps_the_file_and_refuses_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("env")).unwrap();
        dir.append("start.log", b"old output\n").unwrap();
        let held = fs::OpenOptions::new()
            .append(true)
            .open(tmp.path().join("env").join("start.log"))
            .unwrap();
        dir.rewrite_in_place("start.log", b"").unwrap();
        std::io::Write::write_all(&mut &held, b"new\n").unwrap();
        assert_eq!(
            fs::read_to_string(tmp.path().join("env").join("start.log")).unwrap(),
            "new\n"
        );
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        symlink(&outside, tmp.path().join("env").join("report")).unwrap();
        assert!(dir.rewrite_in_place("report", b"x").is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    }

    #[test]
    fn each_top_level_folder_gets_its_own_share_of_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state");
        let (big, small) = (root.join("big"), root.join("small"));
        fs::create_dir_all(&big).unwrap();
        fs::create_dir_all(&small).unwrap();
        for i in 0..10 {
            fs::write(big.join(format!("f{i}")), "x").unwrap();
        }
        let one = small.join("only");
        fs::write(&one, "x").unwrap();
        fs::set_permissions(&one, fs::Permissions::from_mode(0o644)).unwrap();
        // The same one level down: one huge task folder and a small one.
        let (big_task, small_task) = (root.join("tasks/big"), root.join("tasks/small"));
        fs::create_dir_all(&big_task).unwrap();
        fs::create_dir_all(&small_task).unwrap();
        for i in 0..10 {
            fs::write(big_task.join(format!("f{i}")), "x").unwrap();
        }
        let task_file = small_task.join("only");
        fs::write(&task_file, "x").unwrap();
        fs::set_permissions(&task_file, fs::Permissions::from_mode(0o644)).unwrap();
        let walk = tighten_tree(&root, &|_: &Path| false, share(3));
        assert!(walk.share_cut, "the big folder was cut short");
        assert!(!walk.total_cut);
        assert_eq!(mode(&one), 0o600, "the small folder still had its turn");
        assert_eq!(
            mode(&task_file),
            0o600,
            "the small task folder still had its turn"
        );
        // Exactly the limit is a complete walk.
        let exact = tmp.path().join("exact");
        fs::create_dir_all(exact.join("d")).unwrap();
        for i in 0..3 {
            fs::write(exact.join("d").join(format!("f{i}")), "x").unwrap();
        }
        assert!(tighten_tree(&exact, &|_: &Path| false, share(3)).complete());
    }

    fn share(share: usize) -> Limits {
        Limits {
            share,
            total: usize::MAX,
        }
    }

    const NO_LIMITS: Limits = Limits {
        share: usize::MAX,
        total: usize::MAX,
    };

    #[test]
    fn the_whole_walk_stops_at_its_overall_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("state");
        let mut files = Vec::new();
        for d in 0..5 {
            for f in 0..2 {
                let file = root.join(format!("d{d}")).join(format!("f{f}"));
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(&file, "x").unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
                files.push(file);
            }
        }
        // 5 folders and 10 files: 15 entries, of which only 6 are looked at.
        let walk = tighten_tree(
            &root,
            &|_: &Path| false,
            Limits {
                share: 100,
                total: 6,
            },
        );
        assert!(walk.total_cut && !walk.share_cut && !walk.complete());
        let tightened = files.iter().filter(|f| mode(f) == 0o600).count();
        assert!(
            tightened < files.len(),
            "{tightened} of {} files",
            files.len()
        );
        let walk = tighten_tree(
            &root,
            &|_: &Path| false,
            Limits {
                share: 100,
                total: 15,
            },
        );
        assert!(
            walk.complete(),
            "exactly the overall limit is a complete walk"
        );
        assert!(files.iter().all(|f| mode(f) == 0o600));
    }

    #[test]
    fn a_file_with_another_name_is_not_written_or_tightened() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("logs")).unwrap();
        let elsewhere = tmp.path().join("elsewhere.txt");
        fs::write(&elsewhere, "keep").unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&elsewhere, tmp.path().join("logs").join("audit.jsonl")).unwrap();
        assert!(dir.append("audit.jsonl", b"x").is_err());
        assert!(dir.rewrite_in_place("audit.jsonl", b"").is_err());
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "keep");
        assert_eq!(mode(&elsewhere), 0o644);
    }

    #[test]
    fn a_file_replaced_with_a_mode_has_it_from_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("start.sh");
        replace_file_with_mode(&path, b"#!/bin/sh\n", 0o700).unwrap();
        assert_eq!(mode(&path), 0o700);
    }

    #[test]
    fn a_private_folder_is_made_with_its_missing_parents() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("b").join("c");
        ensure_private_dir(&dir).unwrap();
        for d in [tmp.path().join("a"), tmp.path().join("a/b"), dir.clone()] {
            assert_eq!(mode(&d), 0o700, "{}", d.display());
        }
        let one = tmp.path().join("one");
        create_private_dir(&one).unwrap();
        assert_eq!(mode(&one), 0o700);
        assert!(create_private_dir(&one).is_err(), "only a new folder");
    }

    #[test]
    fn opening_an_existing_private_dir_makes_nothing_and_refuses_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        fs::create_dir_all(base.join("task")).unwrap();
        let err = PrivateDir::open_existing(&base, Path::new("task/attachments")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!base.join("task").join("attachments").exists());
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, base.join("task").join("attachments")).unwrap();
        let err = PrivateDir::open_existing(&base, Path::new("task/attachments")).unwrap_err();
        assert!(err.to_string().contains("not a plain folder"), "{err}");
        let task = PrivateDir::open_existing(&base, Path::new("task")).unwrap();
        assert!(task.existing_subdir("attachments").is_err());
        assert!(task.existing_subdir("missing").is_err());
        assert!(!base.join("task").join("missing").exists());
    }

    #[test]
    fn a_capped_read_takes_only_a_plain_file_within_the_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("task")).unwrap();
        let folder = tmp.path().join("task");
        fs::write(folder.join("brief.md"), "hello").unwrap();
        assert_eq!(dir.read_capped("brief.md", 5).unwrap(), b"hello");
        assert_eq!(
            dir.read_capped("brief.md", 4).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "secret").unwrap();
        symlink(&outside, folder.join("linked.md")).unwrap();
        assert!(dir.read_capped("linked.md", 100).is_err());
        fs::hard_link(&outside, folder.join("hard.md")).unwrap();
        assert!(dir.read_capped("hard.md", 100).is_err());
        let fifo = std::ffi::CString::new(folder.join("pipe.md").to_str().unwrap()).unwrap();
        // SAFETY: valid C string.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(
            dir.read_capped("pipe.md", 100).is_err(),
            "a pipe is refused without waiting"
        );
        assert!(dir.read_capped("../outside.txt", 100).is_err());
        assert!(dir.read_capped("missing.md", 100).unwrap_err().kind() == io::ErrorKind::NotFound);
    }

    #[test]
    fn a_private_dir_lists_its_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("attachments")).unwrap();
        fs::write(tmp.path().join("attachments").join("a.png"), "x").unwrap();
        fs::create_dir(tmp.path().join("attachments").join("sub")).unwrap();
        let mut names = dir.names().unwrap();
        names.sort();
        assert_eq!(names, vec![std::ffi::OsString::from("a.png"), "sub".into()]);
    }

    #[test]
    fn a_capped_read_by_path_refuses_a_link_and_a_pipe() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("run.json");
        fs::write(&file, "{}").unwrap();
        assert_eq!(read_regular_capped(&file, 2).unwrap(), b"{}");
        assert!(read_regular_capped(&file, 1).is_err());
        let link = tmp.path().join("link.json");
        symlink(&file, &link).unwrap();
        assert!(read_regular_capped(&link, 100).is_err());
        assert!(crate::fs::open_regular(&link).is_err());
        let pipe = tmp.path().join("pipe.json");
        mkfifo(&pipe);
        assert!(
            read_regular_capped(&pipe, 100).is_err(),
            "a pipe is refused without waiting"
        );
    }

    fn mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn a_pipe_as_the_base_folder_is_refused_without_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let pipe = tmp.path().join("task");
        mkfifo(&pipe);
        let err = PrivateDir::open_existing(&pipe, Path::new(".harness")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
        let file = tmp.path().join("file");
        fs::write(&file, "x").unwrap();
        assert!(PrivateDir::open_existing(&file, Path::new("")).is_err());
    }

    #[test]
    fn a_base_folder_reached_through_a_link_is_followed() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("real")).unwrap();
        symlink(tmp.path().join("real"), tmp.path().join("state")).unwrap();
        let dir = PrivateDir::open(&tmp.path().join("state"), Path::new("tasks")).unwrap();
        dir.replace("a.json", b"{}").unwrap();
        assert!(tmp.path().join("real/tasks/a.json").is_file());
    }

    #[test]
    fn removing_a_tree_removes_links_in_it_and_leaves_their_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "keep").unwrap();
        let base = tmp.path().join("base");
        fs::create_dir_all(base.join("tree/sub")).unwrap();
        fs::write(base.join("tree/sub/a.txt"), "a").unwrap();
        symlink(&outside, base.join("tree/sub/linked")).unwrap();
        symlink(&outside, base.join("tree/linked")).unwrap();
        symlink(&outside, base.join("top-link")).unwrap();
        let dir = PrivateDir::open_existing(&base, Path::new("")).unwrap();
        dir.remove_tree("tree").unwrap();
        dir.remove_tree("top-link").unwrap();
        dir.remove_tree("missing").unwrap();
        assert!(!base.join("tree").exists());
        assert!(fs::symlink_metadata(base.join("top-link")).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "keep"
        );
        assert!(dir.remove_tree("../outside").is_err());
    }

    #[test]
    fn a_listing_leaves_no_folder_open_in_a_child_process() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = PrivateDir::open(tmp.path(), Path::new("d")).unwrap();
        // The copy closedir is handed is gone after the listing; the folder
        // itself is opened close-on-exec.
        use std::os::fd::AsRawFd;
        dir.names().unwrap();
        // SAFETY: fcntl on an fd we hold.
        let flags = unsafe { libc::fcntl(dir.fd.as_raw_fd(), libc::F_GETFD) };
        assert!(flags & libc::FD_CLOEXEC != 0);
    }

    #[test]
    fn making_a_linked_task_folder_private_leaves_the_link_target_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir(tmp.path().join("task")).unwrap();
        symlink(&elsewhere, tmp.path().join("task").join("a2a")).unwrap();
        assert!(ensure_private_dir(&tmp.path().join("task").join("a2a")).is_err());
        assert_eq!(mode(&elsewhere), 0o755);
    }
}
