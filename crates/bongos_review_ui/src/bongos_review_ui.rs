//! Review mode, the views: reviewing a pull request in the editor. This crate holds the actions,
//! the Review tab and its panes, the note blocks of the diff, the writes to GitHub, each asked
//! for first ([`writes`]), the submit dialog ([`submit`]), and the commands that enter and leave
//! a review ([`entry`]); while `review.enabled` is false every action is hidden from the command
//! palette and only says that Review mode is off. The settings, the stores and the object store
//! are in `bongos_review`.

mod actions;
pub mod description;
pub mod diff;
mod diff_notes;
pub mod entry;
pub mod files;
pub mod nav;
pub mod note_blocks;
pub mod open_editor;
pub mod pr_picker;
pub mod refresh;
pub mod session;
pub mod start_dialog;
pub mod strip;
pub mod submit;
pub mod submit_dialog;
pub mod surface;
pub mod thread_blocks;
pub mod threads_list;
pub mod view;
pub mod writes;

pub use actions::{ReviewToast, action_types, init_palette, register, review, task};
pub use files::{FileChosen, FileList, FileListEvent};
pub use strip::{Chip, ReviewArtifactKinds};
pub use surface::{
    HunkSummary, NodeChip, PrFileSummary, RevealError, RevealTarget, ReviewEvent, ReviewSurface,
};
pub use view::ReviewView;

/// Starts Review mode: makes the Review tab restorable. A saved tab restores only while
/// `review.enabled` is true.
pub fn init(cx: &mut gpui::App) {
    workspace::register_serializable_item::<ReviewView>(cx);
    strip::init(cx);
    entry::init(cx);
    pr_picker::init(cx);
    init_palette(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod description_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod entry_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod local_notes_tests;
#[cfg(test)]
mod nav_tests;
#[cfg(test)]
mod note_blocks_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod post_note_tests;
#[cfg(test)]
mod pr_picker_tests;
#[cfg(test)]
mod refresh_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod start_dialog_tests;
#[cfg(test)]
mod store_view_tests;
#[cfg(test)]
mod strip_tests;
#[cfg(test)]
mod submit_tests;
#[cfg(test)]
mod surface_tests;
#[cfg(test)]
mod thread_blocks_tests;
#[cfg(test)]
mod threads_list_tests;
#[cfg(test)]
mod view_tests;
#[cfg(test)]
mod writes_tests;
