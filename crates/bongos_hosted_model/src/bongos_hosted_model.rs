//! The settings of GitHub-hosted lanes: `definitions/github/github.toml` parsed with line numbers,
//! and their validation.
//!
//! [`HostedSettings::parse`] reads the text, refuses unknown keys, wrong types and negative or
//! oversized numbers, then runs [`HostedSettings::validate`], so a successful parse is a valid
//! value. `validate` can be called on its own for a value built or edited in code.
//!
//! Every provider limit is a value of the file (`provider_job_limit_minutes`, `account_jobs`);
//! this crate only holds their defaults. Nothing here defaults a name: the workflow host, the
//! release source and every token (secret) name stay `None` until the file sets them.

pub mod acted;
pub mod actions;
pub mod alerts;
pub mod budget;
pub mod cache_budget;
pub mod cache_key;
pub mod cache_paths;
pub mod changed;
pub mod dispatch;
pub mod fan;
pub mod generate;
pub mod github_request;
pub mod healing;
pub mod note;
pub mod parts;
pub mod plan;
pub mod platform;
pub mod prune;
pub mod requirements;
pub mod setup;
pub mod tokens;
pub mod warm;

mod settings;

#[cfg(test)]
mod acted_tests;
#[cfg(test)]
mod alerts_tests;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod cache_key_tests;
#[cfg(test)]
mod cache_paths_tests;
#[cfg(test)]
mod changed_tests;
#[cfg(test)]
mod fan_tests;
#[cfg(test)]
mod github_request_tests;
#[cfg(test)]
mod healing_tests;
#[cfg(test)]
mod parts_tests;
#[cfg(test)]
mod prune_tests;
#[cfg(test)]
mod requirements_tests;
#[cfg(test)]
mod setup_tests;
#[cfg(test)]
mod tokens_tests;
#[cfg(test)]
mod warm_tests;

pub use platform::Platform;
pub use settings::*;
