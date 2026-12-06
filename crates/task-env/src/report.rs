//! The report file (`HARNESS_ENV_FILE`): `key=value` lines the scripts append.

use serde::{Deserialize, Serialize};

/// What the scripts reported. The last value of a key wins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The link to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The backend's identifier for what it created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// One line shown beside the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The environment shows older code than the worktree.
    #[serde(default)]
    pub stale: bool,
    /// Epoch seconds when the backend ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
    /// Nothing is left on the backend.
    #[serde(default)]
    pub gone: bool,
    /// The start script lost its connection to the backend and is retrying.
    #[serde(default)]
    pub disconnected: bool,
}

/// Parse a report file. Unknown keys and lines without `=` are ignored;
/// whitespace around keys and values is trimmed; `stale`, `gone` and
/// `disconnected` are true only for `1`; an `expires` that is not a number is ignored. An empty
/// value clears `url`, `id`, `note` and `expires`.
pub fn parse(text: &str) -> Report {
    let mut r = Report::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let text = (!value.is_empty()).then(|| value.to_string());
        match key.trim() {
            "url" => r.url = text,
            "id" => r.id = text,
            "note" => r.note = text,
            "stale" => r.stale = value == "1",
            "gone" => r.gone = value == "1",
            "disconnected" => r.disconnected = value == "1",
            "expires" => {
                if value.is_empty() {
                    r.expires = None;
                } else if let Ok(at) = value.parse() {
                    r.expires = Some(at);
                }
            }
            _ => {}
        }
    }
    r
}

/// What a report file keeps across Start and Redeploy: only its last `id=`
/// line, so the backend's id survives and everything else (`stale`
/// included) is reported afresh.
pub fn carry_over(text: &str) -> String {
    match parse(text).id {
        Some(id) => format!("id={id}\n"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_read() {
        let r = parse(
            "url=http://x\nid=abc\nnote=warming up\nstale=1\nexpires=1700000000\ngone=1\ndisconnected=1\n",
        );
        assert_eq!(
            r,
            Report {
                url: Some("http://x".into()),
                id: Some("abc".into()),
                note: Some("warming up".into()),
                stale: true,
                expires: Some(1_700_000_000),
                gone: true,
                disconnected: true,
            }
        );
    }

    #[test]
    fn the_last_value_wins() {
        let r = parse("url=a\nstale=1\nurl=b\nstale=0\n");
        assert_eq!(r.url.as_deref(), Some("b"));
        assert!(!r.stale);
    }

    #[test]
    fn an_empty_expires_clears_it_and_junk_keeps_it() {
        assert_eq!(parse("expires=1700000000\nexpires=\n").expires, None);
        assert_eq!(parse("expires=1700000000\nexpires=soon\n").expires, Some(1_700_000_000));
        assert_eq!(parse("expires=\nexpires=1700000001\n").expires, Some(1_700_000_001));
    }

    #[test]
    fn junk_is_ignored_and_values_are_trimmed() {
        let r = parse("hello\n\n  url =  http://y  \ncolor=red\nexpires=soon\ngone=yes\nid=a=b\n");
        assert_eq!(r.url.as_deref(), Some("http://y"));
        assert_eq!(r.id.as_deref(), Some("a=b"), "only the first = splits");
        assert_eq!(r.expires, None);
        assert!(!r.gone, "only 1 is true");
        assert_eq!(parse(""), Report::default());
    }

    #[test]
    fn disconnected_is_true_only_for_1_and_the_last_value_wins() {
        assert!(parse("disconnected=1\n").disconnected);
        assert!(!parse("disconnected=yes\n").disconnected);
        assert!(!parse("disconnected=1\ndisconnected=0\n").disconnected);
        assert!(parse("disconnected=0\ndisconnected=1\n").disconnected);
    }

    #[test]
    fn carry_over_keeps_only_the_last_id() {
        assert_eq!(carry_over("id=a\nurl=x\nstale=1\nid=b\n"), "id=b\n");
        assert_eq!(carry_over("id=a\ndisconnected=1\n"), "id=a\n", "a Redeploy drops disconnected");
        assert_eq!(carry_over("url=x\n"), "");
    }
}
