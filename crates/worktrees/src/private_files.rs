//! The app's private-file helpers, shared by every crate from
//! [`os_compat::private_fs`]: a folder only the user can enter, a file
//! replaced through a fresh temp file (a link at the target is replaced,
//! never written through), and a file created new with a set mode.

pub use os_compat::private_fs::{
    ensure_private_dir, remove_if_present, replace_file, write_new_file, PrivateDir,
};
