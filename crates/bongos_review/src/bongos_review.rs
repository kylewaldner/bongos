//! Review mode: reviewing a pull request in the editor. This crate holds the settings, the
//! actions, the GitHub CLI runner, the git object store of a review, the store of review
//! sessions with their fetch cache and the snapshots it writes for chat sessions, the view
//! state of each review task, the notes file of a pull request and the note blocks of the diff,
//! the writes to GitHub, each asked for first ([`writes`]), the submit dialog ([`submit`]), and the commands that enter and leave a review ([`entry`]); while `review.enabled` is false
//! every action is hidden from the command palette and only says that Review mode is off.

mod actions;
pub mod collapse;
pub mod description;
pub mod diff;
mod diff_notes;
pub mod entry;
pub mod files;
pub mod gh;
pub mod nav;
pub mod note_blocks;
pub mod notes_file;
pub mod notes_relocation;
pub mod objects;
pub mod open_editor;
pub mod pr_picker;
pub mod refresh;
mod settings;
pub mod snapshots;
pub mod start_dialog;
pub mod state;
pub mod store;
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
pub use gh::{GhCli, GhStatusChanged, GhStatusModel, gh_client, set_gh_client, track};
pub use notes_file::{
    NotesFile, NotesFileError, NotesFileEvent, PostingReconciled, PrevHeadMarker, Relocated,
    RelocationSources, ReviewRefPrevHead, SideTexts,
};
pub use settings::ReviewSettings;
pub use state::{ArtifactProvenance, OpenFile, ViewState, ViewStateStore};
pub use store::{
    HeadMoved, PrData, PrSession, PrSessionEvent, Refreshed, ReviewStore, ReviewStoreEvent,
};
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
mod collapse_tests;
#[cfg(test)]
mod description_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod entry_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod gh_tests;
#[cfg(test)]
mod local_notes_tests;
#[cfg(test)]
mod nav_tests;
#[cfg(test)]
mod note_blocks_tests;
#[cfg(test)]
mod notes_file_tests;
#[cfg(test)]
mod objects_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod post_note_tests;
#[cfg(test)]
mod pr_picker_tests;
#[cfg(test)]
mod refresh_tests;
#[cfg(test)]
mod snapshots_tests;
#[cfg(test)]
mod start_dialog_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod store_tests;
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
