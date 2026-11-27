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
pub mod store;

pub use blueprint::{
    Blueprint, BlueprintError, Field, ForemanJob, Route, Stage, WorkflowFolder, END,
};
pub use layout::{layout, reruns_for, Edge, EdgeKind, Layout, NodePos, Rerun};
pub use prompt::{launch_line, render_stage_prompt};
pub use result::{parse_result, value_text, StageResult};
pub use review::{answers_feedback, parse_open_questions, OpenQuestion, ReviewAnswer};
pub use run::{
    outputs_lines, Exchange, Run, RunState, StageAttempt, StallCause, Step, MAX_ATTEMPTS,
    STOPPED_REASON,
};
pub use store::{
    keep_prompt, kept_prompt_path, lease_run, load_blueprint_snapshot, load_runs,
    prepare_stage_dir, run_locked_elsewhere, runs_dir, save_blueprint_snapshot, save_run,
    stage_dir, ResultProbe,
};
