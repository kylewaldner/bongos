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
//! - [`release`]: the window half of `github: release task`, with [`held_picker`] its list.
//! - [`clear_pause`]: the window half of `github: clear pause`.
//! - [`evidence`]: the window half of `github: show evidence`.
//! - [`actions`]: the actions, their palette filter and their handlers.

pub mod actions;
pub mod cancel;
pub mod clear_pause;
pub mod evidence;
pub mod graph_mark;
pub mod held_picker;
pub mod notify;
pub mod regenerate;
pub mod release;
pub mod render;
pub mod repo_source;
pub mod seam;
pub mod set_up;
pub mod source;
pub mod status_line;

pub use actions::{OFF_MESSAGE, action_types, github, init_palette, register};
pub use bongos_hosted_setup::{git_writes, switch};
pub use notify::register_openers;
pub use source::{Command, HostedSource, produce};

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod cancel_tests;
#[cfg(test)]
mod clear_pause_tests;
#[cfg(test)]
mod evidence_tests;
#[cfg(test)]
mod graph_mark_tests;
#[cfg(test)]
mod notify_tests;
#[cfg(test)]
mod one_session_tests;
#[cfg(test)]
mod regenerate_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod set_up_tests;
#[cfg(test)]
mod source_tests;
#[cfg(test)]
mod status_line_tests;
