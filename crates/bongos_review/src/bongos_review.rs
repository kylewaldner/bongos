//! Review mode, the engine: reviewing a pull request in the editor. This crate holds the
//! settings, the GitHub CLI runner, the git object store of a review, the store of review
//! sessions with their fetch cache and the snapshots it writes for chat sessions, the view state
//! of each review task and the notes file of a pull request. The views, the actions and the
//! writes to GitHub are in `bongos_review_ui`.

pub mod collapse;
pub mod gh;
pub mod notes_file;
pub mod notes_relocation;
pub mod objects;
mod settings;
pub mod snapshots;
pub mod state;
pub mod store;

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

#[cfg(any(test, feature = "test-support"))]
pub mod objects_fixture;
#[cfg(any(test, feature = "test-support"))]
pub mod store_fixture;

#[cfg(test)]
mod collapse_tests;
#[cfg(test)]
mod gh_tests;
#[cfg(test)]
mod notes_file_tests;
#[cfg(test)]
mod objects_tests;
#[cfg(test)]
mod snapshots_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod store_tests;
