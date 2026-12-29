//! Scratch notes for bongos: the `scratch` settings, the `scratch` and `scratch_list` actions,
//! the registry of open notes with their autosave, and the note tab. Everything is behind `scratch.enabled`, which is on by default; while it is off the
//! commands are hidden from the palette and only echo that scratch notes are off.

mod actions;
mod delete;
mod list_view;
mod note_view;
mod notes;
mod rename;
mod settings;

use gpui::App;

pub use actions::{OFF_MESSAGE, action_types, init_palette, register, scratch, scratch_list};
pub use bongos_scratch_model::{NoteId, ScratchClock, ScratchDirs, SystemClock};
pub use delete::{DELETE_HOST, NO_NOTE_MESSAGE, delete_prompt};
pub use list_view::{
    LOADING_TEXT, SORT_CHOICES, SORT_HOST, ScratchListEvent, ScratchListView, list_tab,
};
pub use note_view::{NOTES_MODE, NoteView, UNTITLED_NOTE, note_tab, open_note};
pub use notes::{
    BEING_DELETED_MESSAGE, CONFLICT_COPY_MESSAGE, DELETED_MESSAGE, NOT_DELETED_PREFIX,
    NOT_REMOVED_PREFIX, NOT_SAVED_PREFIX, NoteList, RELOADED_MESSAGE, SavedNote, ScratchNotes,
    ScratchNotesEvent, init_notes,
};
pub use rename::{RENAME_HOST, rename_prompt};
pub use settings::{MAX_AUTOSAVE_DELAY, MIN_AUTOSAVE_DELAY, ScratchSettings, clamp_autosave_delay};

/// Registers the settings, declares the prefix argument meaning of each action and installs the
/// palette gate ([`init_palette`]).
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    ScratchSettings::register(cx);
    actions::declare_prefix_meanings(cx);
    note_view::register_restorer(cx);
    init_palette(cx);
}

#[cfg(test)]
mod conflict_tests;
#[cfg(test)]
mod delete_tests;
#[cfg(test)]
mod list_view_tests;
#[cfg(test)]
mod name_tests;
#[cfg(test)]
mod note_view_tests;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod rename_tests;
#[cfg(test)]
mod scratch_tests;
