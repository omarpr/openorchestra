//! The per-task key file older builds wrote (`credentials.json`).
//!
//! Brokers used to authenticate with one key per task, kept in
//! `<a2a_dir>/credentials.json` and baked into helper scripts. Endpoints now
//! take the asking agent's own `oo` token ([`crate::TokenCheck`]), so the key
//! is worthless; the file is deleted when a broker starts so no copy of it
//! lingers on disk.

use std::fs;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "credentials.json";

/// Where an older build kept a task's broker key.
pub(crate) fn legacy_key_path(a2a_dir: &Path) -> PathBuf {
    a2a_dir.join(FILE_NAME)
}

/// Delete the old key file, if any. A link is removed, never followed.
pub(crate) fn remove_legacy_key(a2a_dir: &Path) {
    let path = legacy_key_path(a2a_dir);
    if fs::symlink_metadata(&path).is_ok() {
        if let Err(e) = fs::remove_file(&path) {
            eprintln!("[a2a-broker] could not delete {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_is_quiet_when_there_is_nothing() {
        let dir = tempfile::tempdir().unwrap();
        remove_legacy_key(dir.path());
        fs::write(legacy_key_path(dir.path()), "{}").unwrap();
        remove_legacy_key(dir.path());
        assert!(!legacy_key_path(dir.path()).exists());
    }
}
