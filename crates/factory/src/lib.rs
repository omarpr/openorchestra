//! Software factory: a staged agent workflow described by a YAML blueprint.
//!
//! Headless (no UI dependency), no clock and no randomness.

pub mod blueprint;

pub use blueprint::{Blueprint, BlueprintError, Field, Route, Stage, END};
