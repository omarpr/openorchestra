//! The environment's name: `HARNESS_ENV_NAME`, also its folder's name.

use sha2::{Digest, Sha256};

/// Longest name handed out: fits the tighter remote resource name limits.
pub const MAX_LEN: usize = 48;

/// `oo-<task-slug>-<repo>`, lowercased, anything outside `[a-z0-9-]` made
/// `-`, dashes collapsed and trimmed, at most [`MAX_LEN`] characters (a
/// longer one is cut to 41 plus `-` and 6 hex of the full name's SHA-256),
/// with `-2`, `-3`… added while the name is in `taken`.
pub fn env_name(task_slug: &str, repo: &str, taken: &[String]) -> String {
    let full = sanitize(&format!("oo-{task_slug}-{repo}"));
    let base = if full.len() > MAX_LEN {
        let hash = Sha256::digest(full.as_bytes());
        let hex: String = hash.iter().take(3).map(|b| format!("{b:02x}")).collect();
        format!("{}-{hex}", full[..41].trim_end_matches('-'))
    } else {
        full
    };
    if !taken.iter().any(|t| t == &base) {
        return base;
    }
    (2..)
        .map(|n| {
            let suffix = format!("-{n}");
            let keep = MAX_LEN.saturating_sub(suffix.len()).min(base.len());
            format!("{}{suffix}", base[..keep].trim_end_matches('-'))
        })
        .find(|candidate| !taken.iter().any(|t| t == candidate))
        .expect("an unused suffix")
}

/// Whether `name` is one [`env_name`] could have handed out: non-empty, at
/// most [`MAX_LEN`] characters of `[a-z0-9-]`, not starting or ending with
/// `-`. A record's name becomes a folder under `environments/` (and is
/// removed with it), so a damaged record never names a path outside it.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_LEN
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn sanitize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() { c } else { '-' };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_the_task_and_repo_made_safe() {
        assert_eq!(env_name("fix-login", "web", &[]), "oo-fix-login-web");
        assert_eq!(env_name("Fix Login!", "My_App", &[]), "oo-fix-login-my-app");
        assert_eq!(env_name("a--b", "--c--", &[]), "oo-a-b-c");
    }

    #[test]
    fn a_long_name_is_cut_with_a_stable_hash() {
        let slug = "a-very-long-task-slug-that-goes-on-and-on-forever";
        let name = env_name(slug, "web", &[]);
        assert_eq!(name.len(), MAX_LEN, "{name}");
        assert!(name.starts_with("oo-a-very-long-task-slug"), "{name}");
        assert_eq!(name, env_name(slug, "web", &[]), "stable");
        assert_ne!(name, env_name(slug, "api", &[]), "the hash tells repos apart");
        assert!(name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn only_a_name_env_name_could_give_is_valid() {
        assert!(valid_name("oo-t-web"));
        assert!(valid_name(&env_name("a-very-long-task-slug-that-goes-on-and-on-forever", "web", &[])));
        for bad in ["", ".", "..", "../x", "a/b", "/abs", "-a", "a-", "A", "a b", "a\\b"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        assert!(!valid_name(&"a".repeat(MAX_LEN + 1)));
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let taken = vec!["oo-t-web".to_string(), "oo-t-web-2".to_string()];
        assert_eq!(env_name("t", "web", &taken), "oo-t-web-3");
        let long = env_name("a-very-long-task-slug-that-goes-on-and-on-forever", "web", &[]);
        let next = env_name("a-very-long-task-slug-that-goes-on-and-on-forever", "web", &[long]);
        assert!(next.len() <= MAX_LEN && next.ends_with("-2"), "{next}");
    }
}
