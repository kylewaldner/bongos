//! Pure data model for scratch notes: note ids, titles, the index file and paths.

mod index;
mod note;

pub use index::{Damaged, Fingerprint, Index, IndexEntry, SortChoice, SortKey};
pub use note::{NoteId, NoteMeta, ScratchClock, ScratchDirs, SystemClock, title_of};
