//! Incremental search (isearch) on top of the editor. This crate holds the `isearch` actions and
//! the session, which hosts a search in the minibuffer and moves the editor's cursor with every change of the string, and
//! its keystroke interceptor, which ends the session on a key that is not the session's and runs
//! that key in the editor. The display shows the matches near the visible text as highlights and
//! opens the folds that hide the match the cursor is on. The search state and its text logic live
//! in `bongos_isearch_model`.

pub mod actions;
mod commands;
pub mod display;
pub mod intercept;
mod occur;
pub mod seams;
pub mod session;

#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod counter_tests;
#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod intercept_tests;
#[cfg(test)]
mod large_file_tests;
#[cfg(test)]
mod occur_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod seams_tests;
#[cfg(test)]
mod session_tests;

use gpui::App;

/// The action namespace of the isearch commands.
pub const NAMESPACE: &str = "isearch";

/// Registers the starters on every editor and the in-session commands on every workspace.
pub fn init(cx: &mut App) {
    session::init(cx);
}
