//! Software factory: a staged agent workflow described by a YAML blueprint.
//!
//! Headless (no UI dependency), no clock and no randomness.

pub mod blueprint;
pub mod edit;
pub mod layout;
pub mod prompt;
pub mod result;
pub mod review;
pub mod run;
pub mod skills;
pub mod store;
pub mod workflow_file;

/// The workflow format as an agent needs it to edit a workflow's files.
pub const CHAT_REFERENCE: &str = include_str!("chat_reference.md");

pub use blueprint::{
    Blueprint, BlueprintError, Field, ForemanJob, Permissions, Route, Stage, WorkflowFolder,
    CONFLICT, END, STAGE_AGENTS,
};
pub use layout::{layout, reruns_for, tuck_fix_stages, Edge, EdgeKind, Layout, NodePos, Rerun};
pub use prompt::{launch_line, render_stage_prompt};
pub use result::{parse_result, value_text, StageResult};
pub use review::{
    answers_feedback, item_request, parse_coverage, parse_items, parse_open_questions,
    verify_outcome, OpenQuestion, PlanItem, ProofFile, ReviewAnswer, Risk, VerifyOutcome, Works,
};
pub use run::{
    chain_advance, chain_hold, chain_release, item_branch, outputs_lines, AgentSwitch, Exchange, ParkedOn, Run,
    RunState, StageAttempt, StallCause, Step, HOLD_CHANGED, HOLD_COULD_NOT_RUN, HOLD_NOT_ATTACHED,
    HOLD_NO_PROOF, HOLD_RISK_HIGH, HOLD_WORKFLOWS, MAX_ATTEMPTS, MAX_ITEMS, REVERIFY_LAP, STOPPED_REASON, ENDED_REASON,
    LIMIT_SWITCH_MINUTES,
};
pub use skills::{
    approve_skill, approved_fingerprint, approved_snapshot, discard_skill, kept_skill, prepare_bundled_skills, prepare_skills, repo_key, repo_skill,
    save_after_verify, shown_skill, skill_diff, skill_fingerprint, skill_to_review, verify_skill, KeptSkill, PreparedSkills,
    ShownSkill, SkillChange, SkillDiff, SkillReview, SkillSource,
};
pub use store::{
    existing_runs_dir, keep_prompt, kept_prompt_path, lease_run, load_blueprint_snapshot, load_runs,
    prepare_stage_dir, run_locked_elsewhere, run_saved, runs_dir, save_blueprint_snapshot, save_run,
    write_stage_file,
    stage_dir, ResultProbe, RunLease,
};
pub use workflow_file::{
    check_prompt_count, read_workflow_file, MAX_PROMPT_FILES, MAX_WORKFLOW_BYTES,
    MAX_WORKFLOW_FILE_BYTES,
};

#[cfg(test)]
mod chat_reference_tests {
    use super::CHAT_REFERENCE;

    /// The `<name>` of every validator message function in `src`: a
    /// top-level `fn problem_<name>` or `fn <name>_problem`. Only code before
    /// the file's `#[cfg(test)]` module is read (so test helpers such as
    /// `split_problem_of` never count), and only lines that begin with `fn`
    /// (after any `pub` prefix), so string literals and comments never count.
    fn problem_names(src: &str) -> Vec<String> {
        let code = src.split("#[cfg(test)]").next().unwrap_or(src);
        code.lines()
            .filter_map(|line| {
                let line = line.trim_start();
                let line = line.strip_prefix("pub(crate) ").unwrap_or(line);
                let line = line.strip_prefix("pub ").unwrap_or(line);
                let rest = line.strip_prefix("fn ")?;
                let end = rest.find(['(', '<'])?;
                let ident = &rest[..end];
                ident
                    .strip_prefix("problem_")
                    .or_else(|| ident.strip_suffix("_problem"))
                    .map(str::to_string)
            })
            .collect()
    }

    fn covered() -> Vec<String> {
        CHAT_REFERENCE
            .lines()
            .filter_map(|l| l.trim().strip_prefix("<!-- covers:"))
            .filter_map(|l| l.strip_suffix("-->"))
            .flat_map(|l| l.split(',').map(|n| n.trim().to_string()))
            .collect()
    }

    #[test]
    fn reference_covers_every_problem() {
        let mut names = problem_names(include_str!("blueprint.rs"));
        names.extend(problem_names(include_str!("edit.rs")));
        assert!(names.len() >= 5, "scanner found too few: {names:?}");
        let covered = covered();
        let missing: Vec<_> = names.iter().filter(|n| !covered.contains(n)).collect();
        assert!(missing.is_empty(), "not in the covers line: {missing:?}");
    }

    #[test]
    fn reference_mentions_file_prompts() {
        assert!(CHAT_REFERENCE.contains("file: stages/"));
    }
}
