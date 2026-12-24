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

use bongos_project_repo::{AuthoritySettings, AuthoritySystems};
use settings::{Settings as _, SettingsStore};

/// Registers the `github` system in the app's [`AuthoritySystems`] while
/// `project_authority.enabled` is on, and follows the setting: turning it off removes the system
/// (a project naming it then refuses to open), turning it on adds it. Every system opened stays
/// told of the settings (a changed write budget reaches its connection). Needs the authority
/// settings registered (`bongos_project_repo::init`).
pub fn init(cx: &mut gpui::App) {
    let executor = cx.background_executor().clone();
    github::sync_registration(
        AuthoritySystems::global(),
        AuthoritySettings::get_global(cx),
        &executor,
    );
    cx.observe_global::<SettingsStore>(move |cx| {
        let settings = AuthoritySettings::get_global(cx);
        github::sync_registration(AuthoritySystems::global(), settings, &executor);
        github::OpenedSystems::global().settings_changed(settings);
    })
    .detach();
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
