//! The open questions a stage hands its reviewer, and the answers the
//! reviewer gives back.

use serde::{Deserialize, Serialize};

/// One decision a stage could not make itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenQuestion {
    pub question: String,
    pub options: Vec<String>,
    pub recommended: Option<String>,
    pub why: Option<String>,
}

/// The reviewer's answer to one open question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewAnswer {
    pub question: String,
    pub answer: String,
    /// The answer is the stage's recommendation.
    pub recommended: bool,
}

/// The questions in an `open_questions` output: a list, or a string
/// holding a JSON list. `None` when it is malformed (not a list, or an
/// entry without a non-blank `question`).
pub fn parse_open_questions(value: &serde_json::Value) -> Option<Vec<OpenQuestion>> {
    let parsed;
    let list = match value {
        serde_json::Value::String(text) => {
            parsed = serde_json::from_str::<serde_json::Value>(text).ok()?;
            parsed.as_array()?
        }
        other => other.as_array()?,
    };
    list.iter().map(open_question).collect()
}

fn open_question(entry: &serde_json::Value) -> Option<OpenQuestion> {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let options = entry
        .get("options")
        .and_then(|v| v.as_array())
        .map(|options| {
            options
                .iter()
                .map(crate::result::value_text)
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Some(OpenQuestion {
        question: text("question")?,
        options,
        recommended: text("recommended"),
        why: text("why"),
    })
}

/// The feedback that hands `answers` (and the reviewer's `note`, when there
/// is one) back to the stage.
pub fn answers_feedback(answers: &[ReviewAnswer], note: Option<&str>) -> String {
    let mut out = "Answers to your open questions:".to_string();
    for a in answers {
        out.push_str(&format!("\n- {}: {}", a.question, a.answer));
    }
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        out.push_str("\n\n");
        out.push_str(note);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_questions_from_a_list_or_a_string() {
        let v = serde_json::json!([{"question":"Which menu?","options":["View","File"],"recommended":"View","why":"It holds toggles"}]);
        let qs = parse_open_questions(&v).unwrap();
        assert_eq!(
            qs,
            vec![OpenQuestion {
                question: "Which menu?".into(),
                options: vec!["View".into(), "File".into()],
                recommended: Some("View".into()),
                why: Some("It holds toggles".into()),
            }]
        );
        assert_eq!(
            parse_open_questions(&serde_json::json!(v.to_string()))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(parse_open_questions(&serde_json::json!([])), Some(vec![]));
        assert_eq!(parse_open_questions(&serde_json::json!("[]")), Some(vec![]));
    }

    #[test]
    fn options_are_optional_and_blank_recommended_or_why_is_none() {
        let v = serde_json::json!([{"question":"Name?","recommended":"  ","why":""}]);
        assert_eq!(
            parse_open_questions(&v),
            Some(vec![OpenQuestion {
                question: "Name?".into(),
                options: vec![],
                recommended: None,
                why: None,
            }])
        );
    }

    #[test]
    fn malformed_open_questions_are_none() {
        for v in [
            serde_json::json!({"q": 1}),
            serde_json::json!([{"options": []}]),
            serde_json::json!([{"question": "  "}]),
            serde_json::json!(["Which menu?"]),
            serde_json::json!("not json"),
            serde_json::json!(3),
        ] {
            assert_eq!(parse_open_questions(&v), None, "{v}");
        }
    }

    fn answer(q: &str, a: &str, recommended: bool) -> ReviewAnswer {
        ReviewAnswer {
            question: q.into(),
            answer: a.into(),
            recommended,
        }
    }

    #[test]
    fn answers_feedback_lists_each_answer_then_the_note() {
        let answers = [answer("Which menu?", "File", false)];
        assert_eq!(
            answers_feedback(&answers, Some("also rename it")),
            "Answers to your open questions:\n- Which menu?: File\n\nalso rename it"
        );
        let two = [
            answer("Which menu?", "File", false),
            answer("Icon?", "None", true),
        ];
        assert_eq!(
            answers_feedback(&two, None),
            "Answers to your open questions:\n- Which menu?: File\n- Icon?: None"
        );
        assert_eq!(
            answers_feedback(&answers, Some("  ")),
            "Answers to your open questions:\n- Which menu?: File"
        );
    }
}
