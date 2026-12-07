//! The built-in remote backend (task environments M5): the app-shipped start
//! and stop scripts, and the `OO_REMOTE_*` values that tell them which
//! machine, folder and compose files to use.
//!
//! The values go into the record's `env` with the `HARNESS_*` ones, so the
//! stop copy, a relaunch and an older build all reach the machine the
//! environment started on, whatever Settings says later.

use std::path::Path;

use crate::compose::ComposePlan;
use crate::files::Script;
use crate::machine::{Machine, DEFAULT_FOLDER};

/// The start script: sends the worktree to the machine, runs the compose
/// stack there under the environment's name and tunnels its port.
pub const REMOTE_START: &str = include_str!("builtin/remote-start.sh");

/// The stop script: removes the stack, its volumes and both folders from
/// the machine, and exits 0 only once a check finds nothing left.
pub const REMOTE_STOP: &str = include_str!("builtin/remote-stop.sh");

/// [`REMOTE_START`] as the start script M1 runs.
pub fn start_script() -> Script {
    Script {
        file_name: "remote-start.sh".into(),
        bytes: REMOTE_START.as_bytes().to_vec(),
    }
}

/// [`REMOTE_STOP`] as the stop script M1 copies at Start.
pub fn stop_script() -> Script {
    Script {
        file_name: "remote-stop.sh".into(),
        bytes: REMOTE_STOP.as_bytes().to_vec(),
    }
}

/// The `OO_REMOTE_*` values for running `plan` on `machine`. An unset
/// optional field (user, port, key) is an empty value. `OO_REMOTE_NAME` is
/// the name the app shows and `OO_REMOTE_FOLDER` the folder actually used
/// ([`Machine::folder`]). `OO_REMOTE_KNOWN_HOSTS` is the app's own
/// `known_hosts` path, which the scripts quote for ssh as
/// [`Machine::ssh_args`] does.
pub fn remote_env(machine: &Machine, plan: &ComposePlan, data_dir: &Path) -> Vec<(String, String)> {
    let pairs = [
        ("OO_REMOTE_NAME", machine.display_name().to_string()),
        ("OO_REMOTE_HOST", machine.host.clone()),
        (
            "OO_REMOTE_USER",
            machine.user().unwrap_or_default().to_string(),
        ),
        (
            "OO_REMOTE_PORT",
            machine.port.map(|p| p.to_string()).unwrap_or_default(),
        ),
        (
            "OO_REMOTE_KEY",
            machine.key().unwrap_or_default().to_string(),
        ),
        ("OO_REMOTE_FOLDER", machine.folder().to_string()),
        (
            "OO_REMOTE_KNOWN_HOSTS",
            Machine::known_hosts(data_dir)
                .to_string_lossy()
                .into_owned(),
        ),
        ("OO_REMOTE_COMPOSE_FILES", plan.files.join("\n")),
        ("OO_REMOTE_SERVICE", plan.service.clone()),
        ("OO_REMOTE_TARGET_PORT", plan.target.to_string()),
    ];
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// The machine an open record's `env` carries (from [`remote_env`]), for
/// the consent dialog and Redeploy. `None` when the record has no
/// `OO_REMOTE_HOST`: it is not a built-in environment.
///
/// The result is normalized: a name equal to the host and the default
/// folder come back empty (both mean the same to [`Machine`]), and a port
/// that is not a number comes back unset. It is not validated.
pub fn machine_from_env(env: &[(String, String)]) -> Option<Machine> {
    let get = |key: &str| {
        env.iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    let host = get("OO_REMOTE_HOST")?;
    let name = get("OO_REMOTE_NAME")
        .filter(|n| n != &host)
        .unwrap_or_default();
    let folder = get("OO_REMOTE_FOLDER")
        .filter(|f| f != DEFAULT_FOLDER)
        .unwrap_or_default();
    Some(Machine {
        name,
        user: get("OO_REMOTE_USER").unwrap_or_default(),
        port: get("OO_REMOTE_PORT").and_then(|p| p.trim().parse().ok()),
        key: get("OO_REMOTE_KEY").unwrap_or_default(),
        folder,
        host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> ComposePlan {
        ComposePlan {
            files: vec!["compose.yaml".into(), "compose.override.yaml".into()],
            service: "web".into(),
            target: 3000,
            override_yaml: String::new(),
            warnings: Vec::new(),
        }
    }

    fn get<'a>(env: &'a [(String, String)], key: &str) -> &'a str {
        &env.iter().find(|(k, _)| k == key).unwrap().1
    }

    #[test]
    fn the_scripts_are_named_and_carry_their_text() {
        assert_eq!(start_script().file_name, "remote-start.sh");
        assert_eq!(stop_script().file_name, "remote-stop.sh");
        assert_eq!(start_script().bytes, REMOTE_START.as_bytes());
        assert_eq!(stop_script().bytes, REMOTE_STOP.as_bytes());
        assert!(REMOTE_START.starts_with("#!/usr/bin/env bash"));
        assert!(REMOTE_STOP.starts_with("#!/usr/bin/env bash"));
    }

    #[test]
    fn remote_env_names_every_value_and_leaves_unset_ones_empty() {
        let data = Path::new("/data");
        let m = Machine {
            host: "build-box.local".into(),
            ..Machine::default()
        };
        let env = remote_env(&m, &plan(), data);
        let keys: Vec<_> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "OO_REMOTE_NAME",
                "OO_REMOTE_HOST",
                "OO_REMOTE_USER",
                "OO_REMOTE_PORT",
                "OO_REMOTE_KEY",
                "OO_REMOTE_FOLDER",
                "OO_REMOTE_KNOWN_HOSTS",
                "OO_REMOTE_COMPOSE_FILES",
                "OO_REMOTE_SERVICE",
                "OO_REMOTE_TARGET_PORT"
            ]
        );
        assert_eq!(
            get(&env, "OO_REMOTE_NAME"),
            "build-box.local",
            "the host when unnamed"
        );
        assert_eq!(get(&env, "OO_REMOTE_USER"), "");
        assert_eq!(get(&env, "OO_REMOTE_PORT"), "");
        assert_eq!(get(&env, "OO_REMOTE_KEY"), "");
        assert_eq!(get(&env, "OO_REMOTE_FOLDER"), "openorchestra");
        assert_eq!(
            Path::new(get(&env, "OO_REMOTE_KNOWN_HOSTS")),
            Machine::known_hosts(data)
        );
        assert_eq!(
            get(&env, "OO_REMOTE_COMPOSE_FILES"),
            "compose.yaml\ncompose.override.yaml"
        );
        assert_eq!(get(&env, "OO_REMOTE_SERVICE"), "web");
        assert_eq!(get(&env, "OO_REMOTE_TARGET_PORT"), "3000");
    }

    #[test]
    fn remote_env_reads_back_as_the_same_machine() {
        let data = Path::new("/data");
        let full = Machine {
            name: "build-box".into(),
            host: "build-box.local".into(),
            user: "omar".into(),
            port: Some(2222),
            key: "~/.ssh/id_ed25519".into(),
            folder: "/srv/oo".into(),
        };
        let bare = Machine {
            host: "box".into(),
            ..Machine::default()
        };
        for m in [full, bare] {
            let back = machine_from_env(&remote_env(&m, &plan(), data)).unwrap();
            assert_eq!(back, m);
            assert_eq!(back.ssh_args(data), m.ssh_args(data));
        }
        // Normalized: the shown name and the folder used, not the fields.
        let named_as_host = Machine {
            name: "box".into(),
            host: "box".into(),
            folder: "openorchestra".into(),
            ..Machine::default()
        };
        let back = machine_from_env(&remote_env(&named_as_host, &plan(), data)).unwrap();
        assert_eq!((back.name.as_str(), back.folder.as_str()), ("", ""));
        assert_eq!(back.display_name(), "box");
        assert_eq!(back.folder(), "openorchestra");
    }

    #[test]
    fn a_record_without_a_host_is_not_built_in() {
        assert_eq!(machine_from_env(&[]), None);
        let scripts = vec![("HARNESS_ENV_NAME".to_string(), "oo-t-web".to_string())];
        assert_eq!(machine_from_env(&scripts), None);
        let junk_port = vec![
            ("OO_REMOTE_HOST".to_string(), "box".to_string()),
            ("OO_REMOTE_PORT".to_string(), "x".to_string()),
        ];
        let m = machine_from_env(&junk_port).unwrap();
        assert_eq!((m.host.as_str(), m.port), ("box", None));
    }
}
