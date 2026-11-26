//! The result a stage's agent writes when it finishes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum StageResult {
    Done {
        #[serde(default)]
        next: Option<String>,
        #[serde(default)]
        outputs: BTreeMap<String, serde_json::Value>,
    },
    Ask {
        question: String,
    },
    Fail {
        reason: String,
    },
}

/// Parse the text of a result file.
pub fn parse_result(text: &str) -> Result<StageResult, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// A string as-is; anything else as pretty JSON.
pub fn value_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_result_reads_the_three_shapes() {
        assert_eq!(
            parse_result(r#"{"status":"done","next":"spec","outputs":{"goal":"change","n":3}}"#),
            Ok(StageResult::Done {
                next: Some("spec".into()),
                outputs: BTreeMap::from([
                    ("goal".to_string(), serde_json::json!("change")),
                    ("n".to_string(), serde_json::json!(3)),
                ]),
            })
        );
        assert_eq!(
            parse_result(r#"{"status":"done"}"#),
            Ok(StageResult::Done {
                next: None,
                outputs: BTreeMap::new()
            })
        );
        assert_eq!(
            parse_result(r#"{"status":"ask","question":"Which menu?"}"#),
            Ok(StageResult::Ask {
                question: "Which menu?".into()
            })
        );
        assert_eq!(
            parse_result(r#"{"status":"fail","reason":"no repo"}"#),
            Ok(StageResult::Fail {
                reason: "no repo".into()
            })
        );
    }

    #[test]
    fn parse_result_rejects_unknown_status() {
        assert!(parse_result(r#"{"status":"maybe"}"#).is_err());
        assert!(parse_result("not json").is_err());
    }

    #[test]
    fn value_text_keeps_strings_and_pretty_prints_the_rest() {
        assert_eq!(value_text(&serde_json::json!("hi")), "hi");
        assert_eq!(value_text(&serde_json::json!(3)), "3");
        assert!(value_text(&serde_json::json!({"a": 1})).contains("\"a\": 1"));
    }
}
