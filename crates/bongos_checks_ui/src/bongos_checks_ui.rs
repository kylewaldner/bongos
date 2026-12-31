//! The views of task checks: the `task` actions of checks and their palette filter, the Checks
//! section of a task's details tab, and the row chip of a held task. The engine, `bongos_checks`,
//! knows none of them; [`init`] registers them against it.

mod actions;
pub mod flaky_view;
pub mod holds;
mod section_source;
mod tree_watch;

pub use actions::{
    ChecksToast, action_types, checks, flaky_action_types, init_palette, register, task,
};
pub use holds::ChecksChips;

/// The views' init: registers the Checks section source and the chip of held tasks. Call after
/// `Part::Checks` started by `engine_parts::init` (`bongos_checks::init`), which creates the engine and the holds they read, and before
/// [`init_palette`].
pub fn init(cx: &mut gpui::App) {
    if let Some(engine) = bongos_checks::ChecksEngine::global(cx) {
        section_source::init(&engine, cx);
    }
    holds::init(cx);
    init_palette(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod flaky_view_tests;
#[cfg(test)]
mod holds_tests;
#[cfg(test)]
mod host_window_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod section_source_tests;
#[cfg(test)]
mod tree_watch_tests;
