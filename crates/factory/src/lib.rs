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

pub use blueprint::{
    Blueprint, BlueprintError, Field, ForemanJob, Permissions, Route, Stage, WorkflowFolder,
    CONFLICT, END,
};
pub use layout::{layout, reruns_for, Edge, EdgeKind, Layout, NodePos, Rerun};
pub use prompt::{launch_line, render_stage_prompt};
pub use result::{parse_result, value_text, StageResult};
pub use review::{
    answers_feedback, item_request, parse_coverage, parse_items, parse_open_questions,
    verify_outcome, OpenQuestion, PlanItem, ProofFile, ReviewAnswer, Risk, VerifyOutcome, Works,
};
pub use run::{
    chain_advance, chain_hold, chain_release, item_branch, outputs_lines, Exchange, ParkedOn, Run,
    RunState, StageAttempt, StallCause, Step, HOLD_CHANGED, HOLD_COULD_NOT_RUN, HOLD_NOT_ATTACHED,
    HOLD_NO_PROOF, HOLD_RISK_HIGH, MAX_ATTEMPTS, MAX_ITEMS, REVERIFY_LAP, STOPPED_REASON,
};
pub use skills::{
    approve_skill, discard_skill, kept_skill, prepare_skills, repo_key, repo_skill,
    save_after_verify, skill_fingerprint, skill_to_review, KeptSkill, PreparedSkills, SkillChange,
    SkillReview, SkillSource,
};
pub use store::{
    keep_prompt, kept_prompt_path, lease_run, load_blueprint_snapshot, load_runs,
    prepare_stage_dir, run_locked_elsewhere, runs_dir, save_blueprint_snapshot, save_run,
    stage_dir, ResultProbe,
};
