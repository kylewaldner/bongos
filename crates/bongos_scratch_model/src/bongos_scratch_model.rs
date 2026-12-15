//! Data model and on-disk store for scratch notes: note ids, titles, the index file, paths and
//! the note store that keeps them on disk, and the autosave timing machine.

pub mod autosave;
#[cfg(test)]
mod autosave_tests;
mod dates;
#[cfg(test)]
mod dates_tests;
mod index;
mod list;
#[cfg(test)]
mod list_tests;
mod names;
#[cfg(test)]
mod names_tests;
mod note;
mod store;
#[cfg(test)]
mod store_tests;

pub use dates::{format_date, full_timestamp};
pub use index::{Damaged, Fingerprint, Index, IndexEntry, SortChoice, SortKey};
pub use list::{Column, ColumnKey, DateCell, ListModel, Row, rows, sort};
pub use names::{
    NameError, default_from_buffer_name, next_numbered, safe_component, same_name,
    validate_note_name,
};
pub use note::{NoteId, NoteMeta, ScratchClock, ScratchDirs, SystemClock, title_of};
pub use store::{DEFAULT_NAME_PREFIX, LoadReport, NoteNameError, NoteStore, WriteOutcome};
