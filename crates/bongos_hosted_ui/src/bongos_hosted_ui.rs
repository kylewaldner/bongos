//! The window commands of GitHub-hosted lanes: `github: requirements`, `github: status` and
//! `github: sync`. Each opens a read-only buffer, and each is hidden from the command palette
//! and refuses to act while `github_lanes.enabled` is false.
//!
//! - [`render`]: the buffers' text, pure functions of plain data.
//! - [`source`]: what the commands read, behind a trait, and the choice of what a command shows
//!   (the refusal under local authority, else its buffer).
//! - [`repo_source`]: the source over a project repository and the forge.
//! - [`set_up`]: the window half of `github: set up`.
//! - [`regenerate`]: the window half of `github: regenerate workflows`.
//! - [`switch`]: the window half of `github: switch`.
//! - [`cancel`]: the window half of `github: cancel run`.
//! - [`actions`]: the actions, their palette filter and their handlers.

pub mod actions;
pub mod cancel;
pub mod git_writes;
pub mod graph_mark;
pub mod regenerate;
pub mod render;
pub mod repo_source;
pub mod set_up;
pub mod source;
pub mod switch;

pub use actions::{OFF_MESSAGE, action_types, github, init_palette, register};
pub use source::{Command, HostedSource, produce};

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod cancel_tests;
#[cfg(test)]
mod git_writes_tests;
#[cfg(test)]
mod graph_mark_tests;
#[cfg(test)]
mod regenerate_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod set_up_tests;
#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod switch_tests;
