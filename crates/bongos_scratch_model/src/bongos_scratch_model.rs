//! Data model and on-disk store for scratch notes: note ids, titles, the index file, paths and
//! the note store that keeps them on disk, and the autosave timing machine.

pub mod autosave;
#[cfg(test)]
mod autosave_tests;
mod index;
mod note;
mod store;
#[cfg(test)]
mod store_tests;

pub use index::{Damaged, Fingerprint, Index, IndexEntry, SortChoice, SortKey};
pub use note::{NoteId, NoteMeta, ScratchClock, ScratchDirs, SystemClock, title_of};
pub use store::{LoadReport, NoteStore, WriteOutcome};
