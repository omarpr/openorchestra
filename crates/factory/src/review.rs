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

/// One finding of a code review.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Finding {
    /// `blocking` or `nit`.
    pub severity: String,
    pub file: Option<String>,
    #[serde(default, deserialize_with = "lenient_line")]
    pub line: Option<u64>,
    pub problem: String,
    pub fix: Option<String>,
}

/// A line number given as a number or a numeric string; anything else is
/// `None`.
fn lenient_line<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(match value {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// The findings in a `findings` output: a list, or a string holding a JSON
/// list. `None` when it is malformed (not a list, or an entry without a
/// `severity` and a `problem`).
pub fn parse_findings(value: &serde_json::Value) -> Option<Vec<Finding>> {
    let parsed;
    let list = match value {
        serde_json::Value::String(text) => {
            parsed = serde_json::from_str::<serde_json::Value>(text).ok()?;
            parsed.as_array()?
        }
        other => other.as_array()?,
    };
    list.iter()
        .map(|entry| serde_json::from_value::<Finding>(entry.clone()).ok())
        .collect()
}

/// The PR-body section listing the nits among `findings`, or `None` when
/// there are none.
pub fn nits_section(findings: &[Finding]) -> Option<String> {
    let lines: Vec<String> = findings
        .iter()
        .filter(|f| f.severity.trim().eq_ignore_ascii_case("nit"))
        .map(|f| match (&f.file, f.line) {
            (Some(file), Some(line)) => format!("- {file}:{line}: {}", f.problem),
            (Some(file), None) => format!("- {file}: {}", f.problem),
            _ => format!("- {}", f.problem),
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(format!("## Review notes\n\n{}", lines.join("\n")))
    }
}

/// One item of a plan: a piece of the idea that is one reviewable PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub title: String,
    pub goal: String,
    pub done_when: String,
    pub files: Vec<String>,
}

/// A list output, or a string holding a JSON list.
fn json_list(value: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    match value {
        serde_json::Value::String(text) => match serde_json::from_str(text).ok()? {
            serde_json::Value::Array(list) => Some(list),
            _ => None,
        },
        serde_json::Value::Array(list) => Some(list.clone()),
        _ => None,
    }
}

/// The non-blank, trimmed string at `key` of `entry`.
fn text_at(entry: &serde_json::Value, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The items in an `items` output, in build order: a list, or a string
/// holding a JSON list, of `{"title", "goal", "done_when", "files"
/// (optional)}`. `None` when it is malformed (not a list, or an entry
/// without a non-blank title, goal or done_when).
pub fn parse_items(value: &serde_json::Value) -> Option<Vec<PlanItem>> {
    json_list(value)?
        .iter()
        .map(|entry| {
            let files = entry
                .get("files")
                .and_then(|v| v.as_array())
                .map(|files| {
                    files
                        .iter()
                        .map(crate::result::value_text)
                        .map(|f| f.trim().to_string())
                        .filter(|f| !f.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            Some(PlanItem {
                title: text_at(entry, "title")?,
                goal: text_at(entry, "goal")?,
                done_when: text_at(entry, "done_when")?,
                files,
            })
        })
        .collect()
}

/// The coverage in a `coverage` output: a list, or a string holding a JSON
/// list, of `{"requirement", "items"}`, `items` being the 1-based numbers
/// of the items that deliver the requirement (numbers or numeric strings;
/// missing or `[]` when no item does). `None` when it is malformed.
pub fn parse_coverage(value: &serde_json::Value) -> Option<Vec<(String, Vec<u32>)>> {
    json_list(value)?
        .iter()
        .map(|entry| {
            let requirement = text_at(entry, "requirement")?;
            let items = match entry.get("items") {
                None | Some(serde_json::Value::Null) => Vec::new(),
                Some(serde_json::Value::Array(list)) => list
                    .iter()
                    .map(|n| {
                        let k = match n {
                            serde_json::Value::Number(n) => n.as_u64(),
                            serde_json::Value::String(s) => s.trim().parse().ok(),
                            _ => None,
                        }?;
                        u32::try_from(k).ok().filter(|k| *k >= 1)
                    })
                    .collect::<Option<Vec<u32>>>()?,
                Some(_) => return None,
            };
            Some((requirement, items))
        })
        .collect()
}

/// An item run's `request`: the item's title, goal and done-when.
pub fn item_request(item: &PlanItem) -> String {
    format!(
        "{}\n\nGoal: {}\nDone when: {}",
        item.title, item.goal, item.done_when
    )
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

    #[test]
    fn findings_parse_from_a_list_or_a_string() {
        let v = serde_json::json!([
            {"severity":"blocking","file":"src/a.rs","line":12,"problem":"Panics on empty","fix":"Guard it"},
            {"severity":"nit","problem":"Name is vague"}
        ]);
        let fs = parse_findings(&v).unwrap();
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].file.as_deref(), Some("src/a.rs"));
        assert_eq!(fs[0].line, Some(12));
        assert_eq!(fs[1].file, None);
        assert_eq!(
            parse_findings(&serde_json::json!(v.to_string())).unwrap(),
            fs
        );
        assert_eq!(parse_findings(&serde_json::json!("[]")), Some(vec![]));
        assert_eq!(parse_findings(&serde_json::json!("nope")), None);
        assert_eq!(
            parse_findings(&serde_json::json!([{"severity":"nit"}])),
            None
        );
    }

    fn finding(severity: &str, file: Option<&str>, line: Option<u64>, problem: &str) -> Finding {
        Finding {
            severity: severity.into(),
            file: file.map(str::to_string),
            line,
            problem: problem.into(),
            fix: None,
        }
    }

    #[test]
    fn nits_section_lists_only_nits() {
        let fs = [
            finding("blocking", Some("a.rs"), Some(1), "Bad"),
            finding("nit", Some("b.rs"), Some(7), "Rename"),
            finding("nit", Some("c.rs"), None, "Comment"),
            finding("nit", None, None, "General"),
        ];
        assert_eq!(
            nits_section(&fs).unwrap(),
            "## Review notes\n\n- b.rs:7: Rename\n- c.rs: Comment\n- General"
        );
    }

    #[test]
    fn no_nits_no_section() {
        assert_eq!(nits_section(&[]), None);
        assert_eq!(
            nits_section(&[finding("blocking", None, None, "Bad")]),
            None
        );
    }

    #[test]
    fn parse_items_and_coverage() {
        let v = serde_json::json!([
            {"title":"Export model","goal":"Rows as CSV","done_when":"A test writes a CSV","files":["src/csv.rs"," "]},
            {"title":"Menu entry","goal":"File > Export","done_when":"The menu exports"}
        ]);
        let items = parse_items(&v).unwrap();
        assert_eq!(
            items,
            vec![
                PlanItem {
                    title: "Export model".into(),
                    goal: "Rows as CSV".into(),
                    done_when: "A test writes a CSV".into(),
                    files: vec!["src/csv.rs".into()],
                },
                PlanItem {
                    title: "Menu entry".into(),
                    goal: "File > Export".into(),
                    done_when: "The menu exports".into(),
                    files: vec![],
                },
            ]
        );
        assert_eq!(
            parse_items(&serde_json::json!(v.to_string())).unwrap(),
            items
        );
        assert_eq!(parse_items(&serde_json::json!("[]")), Some(vec![]));
        for bad in [
            serde_json::json!({"title": "x"}),
            serde_json::json!([{"title":"x","goal":"y"}]),
            serde_json::json!([{"title":" ","goal":"y","done_when":"z"}]),
            serde_json::json!(["x"]),
            serde_json::json!("not json"),
        ] {
            assert_eq!(parse_items(&bad), None, "{bad}");
        }
        assert_eq!(
            item_request(&items[0]),
            "Export model\n\nGoal: Rows as CSV\nDone when: A test writes a CSV"
        );

        let c = serde_json::json!([
            {"requirement":"CSV has a header","items":[1]},
            {"requirement":"Menu entry","items":[1, "2"]},
            {"requirement":"Undo","items":[]},
            {"requirement":"Docs"}
        ]);
        let cov = parse_coverage(&c).unwrap();
        assert_eq!(
            cov,
            vec![
                ("CSV has a header".to_string(), vec![1]),
                ("Menu entry".to_string(), vec![1, 2]),
                ("Undo".to_string(), vec![]),
                ("Docs".to_string(), vec![]),
            ]
        );
        assert_eq!(
            parse_coverage(&serde_json::json!(c.to_string())).unwrap(),
            cov
        );
        for bad in [
            serde_json::json!({"requirement": "x"}),
            serde_json::json!([{"items": [1]}]),
            serde_json::json!([{"requirement":"x","items":["one"]}]),
            serde_json::json!([{"requirement":"x","items":[0]}]),
            serde_json::json!([{"requirement":"x","items":2}]),
            serde_json::json!("nope"),
        ] {
            assert_eq!(parse_coverage(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_finding_line_may_be_a_numeric_string_and_bad_lines_are_none() {
        let v = serde_json::json!([
            {"severity":"nit","line":"12","problem":"a"},
            {"severity":"nit","line":"x","problem":"b"},
            {"severity":"nit","line":-3,"problem":"c"},
            {"severity":"nit","line":null,"problem":"d"}
        ]);
        let lines: Vec<_> = parse_findings(&v).unwrap().iter().map(|f| f.line).collect();
        assert_eq!(lines, [Some(12), None, None, None]);
    }
}
