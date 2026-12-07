//! The one machine built-in environments run on (task environments M5),
//! `<data_dir>/environments/machine.json`.
//!
//! Its own file, not `settings.json` or `prefs.json`: those are rewritten
//! from an older build's struct, which would drop the machine.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::env_root;

/// The folder on the machine when Settings leaves it empty, under the
/// remote home.
pub const DEFAULT_FOLDER: &str = "openorchestra";

/// The Settings fields of the machine. An empty `name`, `user`, `key` or
/// `folder` is unset: ssh's own config and defaults apply, and
/// [`Machine::folder`] is [`DEFAULT_FOLDER`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// What the app shows ("on build-box"); the host when empty.
    #[serde(default)]
    pub name: String,
    /// A host name or a `Host` from `~/.ssh/config`. Required.
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub user: String,
    /// The ssh port; ssh's own when `None`.
    #[serde(default)]
    pub port: Option<u16>,
    /// A private key file, passed to ssh as written (ssh expands `~`).
    #[serde(default)]
    pub key: String,
    /// The folder on the machine: relative to the remote home, or absolute.
    #[serde(default)]
    pub folder: String,
}

/// A Settings field of the machine, for the note under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    Host,
    User,
    Port,
    Key,
    Folder,
}

/// Why a field is refused: the note shown under `field`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

impl FieldError {
    fn new(field: Field, message: &str) -> Self {
        FieldError {
            field,
            message: message.to_string(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FieldError {}

const PORT_NOTE: &str = "The port must be a number from 1 to 65535.";

/// Whether `c` may be in a host: `[A-Za-z0-9._@:-]`.
fn host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | ':' | '-')
}

impl Machine {
    /// `<data_dir>/environments/machine.json`.
    pub fn path(data_dir: &Path) -> PathBuf {
        env_root(data_dir).join("machine.json")
    }

    /// The Port field's text as a port: `None` when empty, an error under
    /// Port unless it is a number from 1 to 65535.
    pub fn parse_port(text: &str) -> Result<Option<u16>, FieldError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        match text.parse::<u16>() {
            Ok(0) | Err(_) => Err(FieldError::new(Field::Port, PORT_NOTE)),
            Ok(port) => Ok(Some(port)),
        }
    }

    /// Every refused field, in the order Settings shows them; empty when
    /// the machine can be saved. The host is required and only
    /// `[A-Za-z0-9._@:-]` (not starting with `-`, which ssh would read as
    /// an option), the port is 1 to 65535, no field has a line break, and
    /// the folder is what the shipped scripts accept ([`folder_ok`]).
    pub fn validate(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        let no_break = |field, value: &str, note: &str, errors: &mut Vec<FieldError>| {
            if value.contains(['\n', '\r']) {
                errors.push(FieldError::new(field, note));
            }
        };
        no_break(
            Field::Name,
            &self.name,
            "The name cannot have a line break.",
            &mut errors,
        );
        if self.host.is_empty() {
            errors.push(FieldError::new(Field::Host, "Enter the SSH host."));
        } else if !self.host.chars().all(host_char) {
            errors.push(FieldError::new(
                Field::Host,
                "The host can only have letters, digits and . _ @ : -",
            ));
        } else if self.host.starts_with('-') {
            errors.push(FieldError::new(Field::Host, "The host cannot start with -"));
        }
        no_break(
            Field::User,
            &self.user,
            "The user cannot have a line break.",
            &mut errors,
        );
        if self.port == Some(0) {
            errors.push(FieldError::new(Field::Port, PORT_NOTE));
        }
        no_break(
            Field::Key,
            &self.key,
            "The key file cannot have a line break.",
            &mut errors,
        );
        if self.folder.contains(['\n', '\r']) {
            errors.push(FieldError::new(Field::Folder, "The folder cannot have a line break."));
        } else if !folder_ok(&self.folder) {
            errors.push(FieldError::new(Field::Folder, FOLDER_NOTE));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// What the app calls the machine: the name, or the host when empty.
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.host
        } else {
            &self.name
        }
    }

    /// The folder on the machine: [`DEFAULT_FOLDER`] when empty.
    pub fn folder(&self) -> &str {
        if self.folder.trim().is_empty() {
            DEFAULT_FOLDER
        } else {
            &self.folder
        }
    }

    /// The user, when set.
    pub fn user(&self) -> Option<&str> {
        Some(self.user.trim()).filter(|u| !u.is_empty())
    }

    /// The key file, when set.
    pub fn key(&self) -> Option<&str> {
        Some(self.key.trim()).filter(|k| !k.is_empty())
    }

    /// The saved machine: `None` when there is none, an error when the file
    /// is there but unreadable or not a machine. No lock: saves are atomic.
    pub fn load(data_dir: &Path) -> io::Result<Option<Self>> {
        let path = Self::path(data_dir);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not readable: {e}", path.display()),
                )
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Save this machine, under the environments lock, atomically. Refused
    /// when it does not [`validate`](Self::validate), and when the file on
    /// disk is unreadable (it is never written over).
    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        if let Err(errors) = self.validate() {
            let notes: Vec<&str> = errors.iter().map(|e| e.message.as_str()).collect();
            return Err(io::Error::new(io::ErrorKind::InvalidInput, notes.join(" ")));
        }
        let _lock = crate::lock(data_dir)?;
        Self::load(data_dir)?;
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        crate::write_atomic(&Self::path(data_dir), &json)
    }

    /// Remove the saved machine, under the environments lock. Missing is
    /// not an error. An unreadable file is removed too, so a broken file
    /// never leaves Settings stuck.
    pub fn remove(data_dir: &Path) -> io::Result<()> {
        let _lock = crate::lock(data_dir)?;
        match std::fs::remove_file(Self::path(data_dir)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// `<data_dir>/environments/known_hosts`: the host keys the app
    /// recorded on first connection.
    pub fn known_hosts(data_dir: &Path) -> PathBuf {
        env_root(data_dir).join("known_hosts")
    }

    /// The ssh options every connection to the machine uses (Test
    /// connection, and the start and stop scripts build the same list), as
    /// argv items with no shell quoting. The host goes after them.
    ///
    /// `UserKnownHostsFile` is one item holding two files: the app's
    /// [`known_hosts`](Self::known_hosts) (double-quoted for ssh when its
    /// path has a space, a quote or a backslash) and `~/.ssh/known_hosts`,
    /// which ssh expands itself.
    pub fn ssh_args(&self, data_dir: &Path) -> Vec<String> {
        let mut args: Vec<String> = [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let known = Self::known_hosts(data_dir).to_string_lossy().into_owned();
        args.push(format!(
            "UserKnownHostsFile={} ~/.ssh/known_hosts",
            ssh_config_word(&known)
        ));
        if let Some(port) = self.port {
            args.extend(["-p".to_string(), port.to_string()]);
        }
        if let Some(user) = self.user() {
            args.extend(["-l".to_string(), user.to_string()]);
        }
        if let Some(key) = self.key() {
            args.extend(["-i".to_string(), key.to_string()]);
            args.extend(["-o".to_string(), "IdentitiesOnly=yes".to_string()]);
        }
        args
    }
}

/// `word` as one argument of an ssh config line: as is, or double-quoted
/// (with `"` and `\` escaped) when it has a space, a quote or a backslash.
fn ssh_config_word(word: &str) -> String {
    if !word.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
        return word.to_string();
    }
    let mut quoted = String::from("\"");
    for c in word.chars() {
        if matches!(c, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// The Folder field's note when it has characters the scripts refuse.
const FOLDER_NOTE: &str =
    "The folder can only have letters, digits and . _ / - and cannot start with -";

/// Whether the shipped scripts accept `folder` (they check it again): empty
/// (the default), or `[A-Za-z0-9._/-]` not starting with `-`, after a
/// leading `~` or `~/` that means the home on the machine.
fn folder_ok(folder: &str) -> bool {
    let rest = match folder {
        "~" => return true,
        f => f.strip_prefix("~/").unwrap_or(f),
    };
    rest.is_empty()
        || (!rest.starts_with('-')
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(host: &str) -> Machine {
        Machine {
            host: host.to_string(),
            ..Machine::default()
        }
    }

    fn fields(m: &Machine) -> Vec<Field> {
        m.validate()
            .err()
            .unwrap_or_default()
            .iter()
            .map(|e| e.field)
            .collect()
    }

    #[test]
    fn the_host_is_required_and_limited_to_ssh_host_characters() {
        assert_eq!(fields(&machine("build-box.local")), vec![]);
        assert_eq!(fields(&machine("omar@10.0.0.5")), vec![]);
        assert_eq!(fields(&machine("fe80::1")), vec![]);
        assert_eq!(fields(&machine("my_box-2")), vec![]);
        let empty = machine("").validate().unwrap_err();
        assert_eq!(
            empty,
            vec![FieldError::new(Field::Host, "Enter the SSH host.")]
        );
        for bad in ["build box", "box;rm", "box\n", "$(x)", "box/1", "a=b"] {
            let errors = machine(bad).validate().unwrap_err();
            assert_eq!(errors.len(), 1, "{bad:?}");
            assert_eq!(errors[0].field, Field::Host);
            assert_eq!(
                errors[0].message,
                "The host can only have letters, digits and . _ @ : -"
            );
        }
        let dash = machine("-oProxyCommand").validate().unwrap_err();
        assert_eq!(
            dash,
            vec![FieldError::new(Field::Host, "The host cannot start with -")]
        );
    }

    #[test]
    fn the_port_is_1_to_65535() {
        assert_eq!(Machine::parse_port(""), Ok(None));
        assert_eq!(Machine::parse_port("  "), Ok(None));
        assert_eq!(Machine::parse_port("22"), Ok(Some(22)));
        assert_eq!(Machine::parse_port(" 2222 "), Ok(Some(2222)));
        assert_eq!(Machine::parse_port("65535"), Ok(Some(65535)));
        for bad in ["0", "65536", "-1", "22a", "99999999999"] {
            let e = Machine::parse_port(bad).unwrap_err();
            assert_eq!(e.field, Field::Port, "{bad}");
            assert_eq!(e.message, "The port must be a number from 1 to 65535.");
        }
        let zero = Machine {
            port: Some(0),
            ..machine("box")
        };
        assert_eq!(fields(&zero), vec![Field::Port]);
        let ok = Machine {
            port: Some(1),
            ..machine("box")
        };
        assert_eq!(fields(&ok), vec![]);
    }

    #[test]
    fn no_field_has_a_line_break_and_every_error_is_listed() {
        let m = Machine {
            name: "a\nb".into(),
            host: String::new(),
            user: "u\r".into(),
            port: Some(0),
            key: "k\n".into(),
            folder: "dir\nrm -rf".into(),
        };
        let errors = m.validate().unwrap_err();
        let got: Vec<(Field, &str)> = errors
            .iter()
            .map(|e| (e.field, e.message.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Field::Name, "The name cannot have a line break."),
                (Field::Host, "Enter the SSH host."),
                (Field::User, "The user cannot have a line break."),
                (Field::Port, "The port must be a number from 1 to 65535."),
                (Field::Key, "The key file cannot have a line break."),
                (Field::Folder, "The folder cannot have a line break."),
            ]
        );
        // The scripts' own rule: nothing a shell or rsync could misread.
        for bad in ["my envs", "-rf", "~/-x", "a;b", "$HOME/x", "a*"] {
            let m = Machine { folder: bad.into(), ..machine("box") };
            assert_eq!(fields(&m), vec![Field::Folder], "{bad}");
        }
        for good in ["", "~", "~/envs", "/srv/oo", "envs/oo-1", "./x"] {
            let m = Machine { folder: good.into(), ..machine("box") };
            assert_eq!(fields(&m), vec![], "{good}");
        }
    }

    #[test]
    fn empty_fields_fall_back_to_their_defaults() {
        let m = machine("build-box.local");
        assert_eq!(m.display_name(), "build-box.local");
        assert_eq!(m.folder(), "openorchestra");
        assert_eq!(m.user(), None);
        assert_eq!(m.key(), None);
        let blank = Machine {
            user: " ".into(),
            key: " ".into(),
            ..m.clone()
        };
        assert_eq!((blank.user(), blank.key()), (None, None));
        let named = Machine {
            name: "build-box".into(),
            user: "omar".into(),
            key: "~/.ssh/id_ed25519".into(),
            folder: "/srv/oo".into(),
            ..m
        };
        assert_eq!(named.display_name(), "build-box");
        assert_eq!(named.folder(), "/srv/oo");
        assert_eq!(named.user(), Some("omar"));
        assert_eq!(named.key(), Some("~/.ssh/id_ed25519"));
    }

    #[test]
    fn a_saved_machine_loads_back_and_remove_forgets_it() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), None);
        let m = Machine {
            name: "build-box".into(),
            host: "build-box.local".into(),
            user: "omar".into(),
            port: Some(2222),
            key: "~/.ssh/id_ed25519".into(),
            folder: String::new(),
        };
        m.save(tmp.path()).unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), Some(m.clone()));
        let changed = Machine { port: None, ..m };
        changed.save(tmp.path()).unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), Some(changed));
        Machine::remove(tmp.path()).unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), None);
        Machine::remove(tmp.path()).unwrap();
    }

    #[test]
    fn save_takes_the_environments_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let held = crate::lock(tmp.path()).unwrap();
        let err = machine("box").save(tmp.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(Machine::load(tmp.path()).unwrap(), None);
        drop(held);
        machine("box").save(tmp.path()).unwrap();
    }

    #[test]
    fn an_invalid_machine_is_not_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let err = machine("").save(tmp.path()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!Machine::path(tmp.path()).exists());
    }

    #[test]
    fn an_unreadable_file_is_an_error_and_is_not_written_over() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        let path = Machine::path(tmp.path());
        let broken = b"{\"host\": \"box\", \"port\": 70000}\n\xff";
        std::fs::write(&path, broken).unwrap();
        assert!(Machine::load(tmp.path()).is_err());
        assert!(machine("other").save(tmp.path()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), broken);
        Machine::remove(tmp.path()).unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), None);
    }

    #[test]
    fn a_file_with_missing_or_unknown_fields_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(env_root(tmp.path())).unwrap();
        std::fs::write(Machine::path(tmp.path()), r#"{"host":"box","later":[1]}"#).unwrap();
        assert_eq!(Machine::load(tmp.path()).unwrap(), Some(machine("box")));
    }

    #[test]
    fn ssh_args_carry_the_shared_options_and_only_the_set_fields() {
        let data = Path::new("/Users/me/.openorchestra");
        let known = ssh_config_word(&Machine::known_hosts(data).to_string_lossy());
        let known = format!("UserKnownHostsFile={known} ~/.ssh/known_hosts");
        #[cfg(unix)]
        assert_eq!(
            known,
            "UserKnownHostsFile=/Users/me/.openorchestra/environments/known_hosts ~/.ssh/known_hosts"
        );
        let base = [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            known.as_str(),
        ];
        let m = machine("box");
        assert_eq!(m.ssh_args(data), base);

        let with = |extra: &[&str]| -> Vec<String> {
            base.iter().chain(extra).map(|s| s.to_string()).collect()
        };
        let port = Machine {
            port: Some(2222),
            ..machine("box")
        };
        assert_eq!(port.ssh_args(data), with(&["-p", "2222"]));
        let user = Machine {
            user: "omar".into(),
            ..machine("box")
        };
        assert_eq!(user.ssh_args(data), with(&["-l", "omar"]));
        let key = Machine {
            key: "~/.ssh/id_ed25519".into(),
            ..machine("box")
        };
        assert_eq!(
            key.ssh_args(data),
            with(&["-i", "~/.ssh/id_ed25519", "-o", "IdentitiesOnly=yes"])
        );
        let all = Machine {
            name: "build-box".into(),
            user: "omar".into(),
            port: Some(22),
            key: "/k/id".into(),
            folder: "x".into(),
            ..machine("box")
        };
        assert_eq!(
            all.ssh_args(data),
            with(&[
                "-p",
                "22",
                "-l",
                "omar",
                "-i",
                "/k/id",
                "-o",
                "IdentitiesOnly=yes"
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_known_hosts_path_with_a_space_is_quoted_for_ssh() {
        assert_eq!(
            Machine::known_hosts(Path::new("/d")),
            Path::new("/d/environments/known_hosts")
        );
        let args = machine("box").ssh_args(Path::new("/Users/me/App Data"));
        assert_eq!(
            args[11],
            r#"UserKnownHostsFile="/Users/me/App Data/environments/known_hosts" ~/.ssh/known_hosts"#
        );
        assert_eq!(ssh_config_word(r#"a "b\c"#), r#""a \"b\\c""#);
        assert_eq!(ssh_config_word("plain"), "plain");
    }
}
