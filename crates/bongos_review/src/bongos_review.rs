//! Review mode: reviewing a pull request in the editor. This crate holds the settings, the
//! actions, the GitHub CLI runner, the git object store of a review, the store of review
//! sessions with their fetch cache and the snapshots it writes for chat sessions, and the view
//! state of each review task; while `review.enabled` is false every action is hidden from
//! the command palette and only says that Review mode is off.

mod actions;
pub mod gh;
pub mod objects;
mod settings;
pub mod snapshots;
pub mod state;
pub mod store;

pub use actions::{ReviewToast, action_types, init_palette, register, review, task};
pub use gh::{GhCli, GhStatusChanged, GhStatusModel, gh_client, set_gh_client, track};
pub use settings::ReviewSettings;
pub use state::{OpenFile, ViewState, ViewStateStore};
pub use store::{
    HeadMoved, PrData, PrSession, PrSessionEvent, Refreshed, ReviewStore, ReviewStoreEvent,
};

/// Starts Review mode. Nothing needs starting yet.
pub fn init(_cx: &mut gpui::App) {}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod gh_tests;
#[cfg(test)]
mod objects_tests;
#[cfg(test)]
mod snapshots_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod store_tests;
