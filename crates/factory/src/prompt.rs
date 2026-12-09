//! Renders the Markdown prompt an agent receives for one stage attempt.

use crate::blueprint::Blueprint;
use crate::run::{Run, StageAttempt};
use std::path::Path;

/// The inputs every attempt of an item run gets besides its stage's own,
/// with the description its prompt shows.
const ITEM_INPUTS: [(&str, &str); 3] = [
    (
        "item",
        "the one item of the plan this run builds: its title, goal and done-when.",
    ),
    ("idea", "the original request the plan was made for."),
    (
        "base",
        "the branch this item's pull request is based on; diff against it.",
    ),
];

pub fn render_stage_prompt(
    bp: &Blueprint,
    run: &Run,
    attempt: &StageAttempt,
    result_path: &Path,
) -> String {
    let stage = bp.stage(&attempt.stage);
    let mut out = format!(
        "# openOrchestra factory: {} stage\n\nRun {}, attempt {}. Work only on this stage; later stages run in fresh sessions.\n\nDo not push, and do not open or edit pull requests; openOrchestra does that.\n\n",
        attempt.stage, run.id, attempt.attempt
    );
    if let Some(stage) = stage {
        out.push_str(stage.prompt.trim_end());
        out.push_str("\n\n");
    }

    out.push_str("## Inputs\n");
    let declared = stage.map(|s| s.inputs.as_slice()).unwrap_or_default();
    for f in declared {
        let value = attempt
            .inputs
            .get(&f.name)
            .map(String::as_str)
            .unwrap_or("");
        out.push_str(&format!(
            "\n### {}\n\n*{}*\n\n{}\n",
            f.name, f.description, value
        ));
    }
    // An item run's own inputs, which no stage declares.
    for (name, description) in ITEM_INPUTS {
        if declared.iter().any(|f| f.name == name) {
            continue;
        }
        if let Some(value) = attempt.inputs.get(name) {
            out.push_str(&format!("\n### {name}\n\n*{description}*\n\n{value}\n"));
        }
    }
    if let Some(note) = attempt.inputs.get("note") {
        out.push_str(&format!("\n### note\n\n{note}\n"));
    }

    let question_guidance = if bp.question_stage.as_deref() == Some(&attempt.stage) {
        "Return a concrete answer with `done`, or use `fail` if you cannot answer within the brief. openOrchestra returns the answer to the asking stage."
    } else if bp.question_stage.is_some() {
        "Use `ask` for a decision needed before moving on, including any unresolved choices you would otherwise leave in `open_questions`. Include the relevant options. openOrchestra sends the question to a second agent and restarts this stage with its answer in the note."
    } else {
        "Use \"ask\" only when you cannot go on without the requester's decision."
    };
    out.push_str(&format!(
        r#"
## When you finish

When this stage is done, write your result as JSON to:

    {}

Write the file once, when you are finished. openOrchestra reads it to start the next stage. Use one of these shapes:

    {{"status": "done", "next": "<stage>", "outputs": {{<one key per output below>}}}}
    {{"status": "ask", "question": "<what you need from the requester>"}}
    {{"status": "fail", "reason": "<why this stage cannot be done>"}}

{question_guidance}
"#,
        result_path.display()
    ));

    let outputs = stage.map(|s| s.outputs.as_slice()).unwrap_or_default();
    out.push_str("\nOutputs:\n");
    for f in outputs {
        out.push_str(&format!("- {}: {}\n", f.name, f.description));
    }

    let routes = stage.map(|s| s.to.as_slice()).unwrap_or_default();
    if routes.len() > 1 {
        out.push_str("\nChoose \"next\" from:\n");
        for r in routes {
            let name = &r.stage;
            match &r.when {
                Some(w) => out.push_str(&format!("- {name}: {w}\n")),
                None => out.push_str(&format!("- {name}\n")),
            }
        }
    } else {
        out.push_str("\n\"next\" may be left out.\n");
    }
    out
}

pub fn launch_line(prompt_path: &Path) -> String {
    format!(
        "Read and follow the openOrchestra factory instructions in {}.",
        prompt_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const T: &str = "2026-11-26T10:00:00Z";

    fn start(stage_name: &str) -> (Blueprint, Run) {
        let bp = Blueprint::builtin();
        let (mut run, _) = Run::start("r1", "t1", "Add CSV export", &bp, BTreeMap::new(), T);
        if stage_name != "triage" {
            run.attempts.last_mut().unwrap().stage = stage_name.to_string();
        }
        (bp, run)
    }

    #[test]
    fn triage_prompt_lists_inputs_outputs_routes_and_the_result_path() {
        let (bp, run) = start("triage");
        let path = PathBuf::from("/wt/.harness/factory/r1/triage-1/result.json");
        let p = render_stage_prompt(&bp, &run, run.current().unwrap(), &path);
        let first = bp.stage("triage").unwrap().prompt.lines().next().unwrap();
        for want in [
            "# openOrchestra factory: triage stage",
            "Run r1, attempt 1. Work only on this stage; later stages run in fresh sessions.",
            first,
            "## Inputs",
            "### request",
            "Add CSV export",
            "## When you finish",
            "    /wt/.harness/factory/r1/triage-1/result.json",
            "Outputs:",
            "- goal: answer, change, or unclear.",
            "Choose \"next\" from:",
            "- spec: A spec is needed",
            "Use \"ask\" only when you cannot go on without the requester's decision.",
        ] {
            assert!(p.contains(want), "missing {want:?} in:\n{p}");
        }
        assert!(!p.contains("may be left out"));
        assert!(!p.contains("### note"));
    }

    #[test]
    fn single_route_stage_says_next_may_be_left_out() {
        let (bp, run) = start("implement");
        let p = render_stage_prompt(
            &bp,
            &run,
            run.current().unwrap(),
            Path::new("/x/result.json"),
        );
        assert!(p.contains("\"next\" may be left out."), "{p}");
        assert!(!p.contains("Choose \"next\" from:"));
    }

    #[test]
    fn note_input_is_rendered_when_present() {
        let (bp, mut run) = start("triage");
        run.attempts
            .last_mut()
            .unwrap()
            .inputs
            .insert("note".into(), "Please keep it small".into());
        let p = render_stage_prompt(
            &bp,
            &run,
            run.current().unwrap(),
            Path::new("/x/result.json"),
        );
        assert!(p.contains("### note"), "{p}");
        assert!(p.contains("Please keep it small"));
    }

    #[test]
    fn an_item_runs_prompt_shows_its_item_idea_and_base() {
        let (bp, mut run) = start("implement");
        let inputs = &mut run.attempts.last_mut().unwrap().inputs;
        inputs.insert("item".into(), "Part 2: the export button".into());
        inputs.insert("idea".into(), "Add CSV export everywhere".into());
        inputs.insert("base".into(), "feat/csv-1".into());
        let p = render_stage_prompt(
            &bp,
            &run,
            run.current().unwrap(),
            Path::new("/x/result.json"),
        );
        for want in [
            "### item",
            "Part 2: the export button",
            "### idea",
            "Add CSV export everywhere",
            "### base",
            "feat/csv-1",
        ] {
            assert!(p.contains(want), "missing {want:?} in:\n{p}");
        }
        // A run that is not an item shows none of them.
        let (bp, run) = start("implement");
        let p = render_stage_prompt(
            &bp,
            &run,
            run.current().unwrap(),
            Path::new("/x/result.json"),
        );
        for absent in ["### item", "### idea", "### base"] {
            assert!(!p.contains(absent), "{absent:?} in:\n{p}");
        }
    }

    #[test]
    fn header_is_verbatim_and_forbids_pushing() {
        // Every stage, a user blueprint's too: the app pushes and opens the PR.
        for stage in ["triage", "spec", "implement"] {
            let (bp, run) = start(stage);
            let p = render_stage_prompt(
                &bp,
                &run,
                run.current().unwrap(),
                Path::new("/x/result.json"),
            );
            let expected = [
                format!("# openOrchestra factory: {stage} stage"),
                String::new(),
                "Run r1, attempt 1. Work only on this stage; later stages run in fresh sessions."
                    .to_string(),
                String::new(),
                "Do not push, and do not open or edit pull requests; openOrchestra does that."
                    .to_string(),
                String::new(),
            ]
            .join("\n");
            assert!(p.starts_with(&expected), "{p}");
        }
    }

    #[test]
    fn finish_contract_is_verbatim() {
        let (bp, run) = start("triage");
        let p = render_stage_prompt(
            &bp,
            &run,
            run.current().unwrap(),
            Path::new("/wt/r1/result.json"),
        );
        let expected = [
            "When this stage is done, write your result as JSON to:",
            "",
            "    /wt/r1/result.json",
            "",
            "Write the file once, when you are finished. openOrchestra reads it to start the next stage. Use one of these shapes:",
            "",
            r#"    {"status": "done", "next": "<stage>", "outputs": {<one key per output below>}}"#,
            r#"    {"status": "ask", "question": "<what you need from the requester>"}"#,
            r#"    {"status": "fail", "reason": "<why this stage cannot be done>"}"#,
            "",
            r#"Use "ask" only when you cannot go on without the requester's decision."#,
        ]
        .join("\n");
        assert!(p.contains(&expected), "{p}");
    }

    #[test]
    fn launch_line_is_exact() {
        assert_eq!(
            launch_line(Path::new("/a/prompt.md")),
            "Read and follow the openOrchestra factory instructions in /a/prompt.md."
        );
    }
}
