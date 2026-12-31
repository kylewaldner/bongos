//! The remote authority systems of a project: the shared state kept as refs on a git remote
//! ([`store::RemoteStore`]), its local cache with the age and source of what it shows
//! ([`cache::Cache`]), whether the remote can be used now and how fast it may be written
//! ([`connection::ConnectionControl`]), the locks shared between engines on that remote
//! ([`locks::RemoteLocks`]), the landing of changes on the remote main under the shared lock
//! ([`landing::LockLanding`]), the detection of forged flips of the authority on that main
//! ([`flip::FlipDetector`]) and the id of this machine's engine ([`engine_id`]), composed into
//! the `github` authority system ([`github::GithubAuthority`]), which [`init`] registers while
//! project authority is on, and the handoffs of a project from the local authority to it
//! ([`handoff::hand_over_to_github`]) and back ([`handoff::hand_over_to_local`]), which the engine
//! host also serves without a window ([`headless`]).

pub mod cache;
pub mod commands;
pub mod connection;
pub mod engine_id;
pub mod flip;
pub mod github;
pub mod handoff;
pub mod headless;
pub mod landing;
pub mod locks;
pub mod pull_request;
pub mod store;
pub mod view;

use std::sync::Arc;

use bongos_project_repo::{AuthoritySettings, ProjectHooks};
use settings::{Settings as _, SettingsStore};

pub use github::AuthorityContext;

/// Registers the `github` system in the authority systems of `hooks` (the project hooks the
/// engine installed, which every project reads) while `project_authority.enabled` is on, and
/// follows the setting: turning it off removes the system (a project naming it then refuses to
/// open), turning it on adds it. Every system opened stays told of the settings (a changed write
/// budget reaches its connection). Answers the [`AuthorityContext`] it made, which holds `hooks`
/// and the opened systems. Needs the authority settings registered
/// (`bongos_project_repo::init`).
pub fn init(hooks: Arc<ProjectHooks>, cx: &mut gpui::App) -> AuthorityContext {
    let context = AuthorityContext::new(hooks);
    let executor = cx.background_executor().clone();
    context.sync_registration(AuthoritySettings::get_global(cx), &executor);
    let followed = context.clone();
    cx.observe_global::<SettingsStore>(move |cx| {
        followed.settings_changed(AuthoritySettings::get_global(cx), &executor);
    })
    .detach();
    context
}

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod engine_id_tests;
#[cfg(test)]
mod flip_tests;
#[cfg(test)]
mod github_tests;
#[cfg(test)]
mod handoff_tests;
#[cfg(test)]
mod handoff_to_local_tests;
#[cfg(test)]
mod headless_tests;
#[cfg(test)]
mod landing_tests;
#[cfg(test)]
mod locks_tests;
#[cfg(test)]
mod pull_request_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod view_tests;
