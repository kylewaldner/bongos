//! The model of a project profile: the per-machine values of a project (drives, locations,
//! lane sizes, timers, variables and so on) in a `profile.toml`, parsed with line numbers, the
//! token language of its paths, its per-folder validation, the layering of its values over a
//! project's defaults, and the suggestion of a profile for a machine.
//!
//! This crate is plain Rust: no gpui, no store, no file access, no clock.

pub mod catalog;
pub mod classify;
pub mod confirmation;
pub mod format;
pub mod layers;
pub mod machine;
pub mod manifest;
pub mod plan;
pub mod requirements;
pub mod scheduler;
pub mod scope;
pub mod secret_paths;
pub mod tokens;
pub mod uninstall;
pub mod validate;
pub mod warm_install;

pub use catalog::{Machine, MatchScore, suggest};
pub use classify::{ChangeClass, ProfileChange};
pub use format::{Profile, ProfileProblem, parse_profile};
pub use layers::{Layer, Sources, effective};
pub use scope::{LanePattern, ScopeError, Target, VariableScope};
pub use validate::validate;

#[cfg(test)]
mod classify_tests;
#[cfg(test)]
mod confirmation_tests;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod requirements_tests;
#[cfg(test)]
mod scheduler_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod secret_paths_tests;
#[cfg(test)]
mod uninstall_tests;
#[cfg(test)]
mod warm_install_tests;
