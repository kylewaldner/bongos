//! The model of a scope's notes: what kinds of note there are, the link records that stand in
//! for documents kept elsewhere, scanning a task directory's `notes/` folder, the rows of a notes
//! picker, how a modified time reads, and resolving a path reference. It has no UI dependency and
//! never reads the clock: every time it formats is passed in.

pub mod dates;
pub mod link;
pub mod ops;
pub mod refs;
pub mod rows;
pub mod scan;

pub use dates::format_modified;
pub use link::{LinkKind, NoteLink, TITLE_PENDING_KEY, infer_kind};
pub use ops::{
    add_link, copy_note_as, create_named_note, create_note, rename_title, replace_url_title,
    set_default, taken_note_names,
};
pub use refs::{Resolution, resolve};
pub use rows::{PrefixChoice, Row, Scope, ScopeListing, rows};
pub use scan::{
    Entry, Listing, NoteKind, entry_from_text, is_hidden, is_note_name, scan, sidecar_name,
};

#[cfg(test)]
mod dates_tests;

#[cfg(test)]
mod link_tests;

#[cfg(test)]
mod ops_tests;

#[cfg(test)]
mod ops_named_tests;

#[cfg(test)]
mod refs_tests;

#[cfg(test)]
mod rows_tests;

#[cfg(test)]
mod scan_tests;
