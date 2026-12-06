//! `oo` against the real `oo-hub` server (a fake host behind it): the hello
//! proof, the Host header and the exit codes agree on both sides.

use std::sync::{Arc, Mutex};

use oo_cli::{run_with_env, Env};
use oo_hub::{
    AgentInfo, Delivery, Hub, HubConfig, HubHost, Identity, Role, SpawnRequest, Target, TaskInfo,
    TaskMember,
};
use serde_json::Value;

struct Host {
    no_tmux: Mutex<bool>,
}

fn agent(name: &str, tab: &str) -> AgentInfo {
    AgentInfo {
        name: name.into(),
        kind: "claude".into(),
        repo: name.into(),
        tab_id: tab.into(),
        worktree_id: format!("wt-{name}"),
        busy: false,
        helper_of: None,
    }
}

impl HubHost for Host {
    fn agents(&self, task_id: &str) -> Vec<AgentInfo> {
        if task_id == "task-a" {
            vec![agent("api", "tab-api"), agent("web", "tab-web")]
        } else {
            Vec::new()
        }
    }
    fn tasks(&self) -> Vec<TaskInfo> {
        vec![TaskInfo {
            created_at: "1".into(),
            name: "Alpha".into(),
            slug: "alpha".into(),
            task_id: "task-a".into(),
            repos: vec!["api".into(), "web".into()],
            members: ["api", "web"]
                .iter()
                .map(|r| TaskMember {
                    repo: r.to_string(),
                    worktree_id: format!("wt-{r}"),
                })
                .collect(),
        }]
    }
    fn deliver(&self, _to: &Target, _line: &str) -> Delivery {
        if *self.no_tmux.lock().unwrap() {
            Delivery::Unavailable("Agent collaboration needs tmux".into())
        } else {
            Delivery::Delivered
        }
    }
    fn request_spawn(&self, _req: &SpawnRequest) {}
    fn open_helper(&self, _req: &SpawnRequest, _tab: &str) -> Result<(), String> {
        Ok(())
    }
    fn live_helpers(&self, _task_id: &str) -> usize {
        0
    }
    fn agent_idle(&self, _tab_id: &str) -> bool {
        false
    }
}

fn oo(env: &Env, args: &[&str]) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = std::iter::once("oo").chain(args.iter().copied());
    let code = run_with_env(argv, env, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn works_against_the_real_hub() {
    let dir = tempfile::tempdir().unwrap();
    let hub_dir = dir.path().join("oo");
    let host = Arc::new(Host {
        no_tmux: Mutex::new(false),
    });
    let hub = Hub::start_with(
        &hub_dir,
        &dir.path().join("data"),
        host.clone(),
        HubConfig {
            long_poll: std::time::Duration::from_millis(200),
            ..HubConfig::default()
        },
    )
    .unwrap();
    let token = hub
        .mint(Identity {
            task_id: "task-a".into(),
            worktree_id: "wt-api".into(),
            tab_id: "tab-api".into(),
            role: Role::Agent,
        })
        .unwrap();
    let env = Env {
        oo_dir: Some(hub_dir.clone()),
        token: Some(token),
    };

    let (code, out, err) = oo(&env, &["agents", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["agents"][0]["name"], "api");
    assert_eq!(v["agents"][0]["you"], true);

    let (code, out, _) = oo(&env, &["tasks"]);
    assert_eq!(code, 0);
    assert!(out.contains("Alpha") && out.contains("alpha"), "{out}");

    // Nobody answers within the (shortened) long-poll: 4, with the id.
    let (code, out, err) = oo(&env, &["ask", "web", "ready?"]);
    assert_eq!(code, 4, "{err}");
    assert!(
        out.contains("the reply will be typed into your terminal"),
        "{out}"
    );

    // Unknown agent: 404 is 1. Asking yourself: 400 is 2.
    assert_eq!(oo(&env, &["ask", "nobody", "hi"]).0, 1);
    assert_eq!(oo(&env, &["ask", "api", "hi"]).0, 2);

    // No tmux: the hub's message reaches the agent, exit 5.
    *host.no_tmux.lock().unwrap() = true;
    let (code, _, err) = oo(&env, &["ask", "web", "hi"]);
    assert_eq!(code, 5);
    assert!(err.contains("Agent collaboration needs tmux"), "{err}");

    // A revoked tab's token: no identity.
    hub.revoke_tab("tab-api");
    let (code, _, err) = oo(&env, &["agents"]);
    assert_eq!(code, 5);
    assert!(err.contains("no agent identity"), "{err}");

    // The app quit: hub.json is gone.
    hub.shutdown();
    let (code, _, err) = oo(&env, &["agents"]);
    assert_eq!(code, 5);
    assert!(err.contains("isn't running"), "{err}");
}
