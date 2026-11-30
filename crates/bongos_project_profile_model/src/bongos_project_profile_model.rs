//! The model of a project profile: the per-machine values of a project (drives, locations,
//! lane sizes, timers, variables and so on) in a `profile.toml`, parsed with line numbers, the
//! token language of its paths, its per-folder validation, the layering of its values over a
//! project's defaults, and the suggestion of a profile for a machine.
//!
//! This crate is plain Rust: no gpui, no store, no file access, no clock.

pub mod catalog;
pub mod format;
pub mod layers;
pub mod tokens;
pub mod validate;

pub use catalog::{Machine, MatchScore, suggest};
pub use format::{Profile, ProfileProblem, parse_profile};
pub use layers::{Layer, Sources, effective};
pub use validate::validate;

#[cfg(test)]
mod model_tests;
