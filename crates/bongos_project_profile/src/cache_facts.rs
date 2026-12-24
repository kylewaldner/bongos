//! What verify learns of the keyed caches of the active profile from the host: the key a cache has
//! now and how many entries the workflow host holds under its name.
//!
//! The crate defines the seam ([`CacheFacts`]); the process that serves the command line
//! implements it over the provider and installs it ([`set`]), so this crate reads the provider
//! through nothing but the trait. With no seam installed (offline, no `github.toml`) a keyed
//! cache's row is skipped, never failed.

use std::sync::Arc;

use bongos_hosted_model::cache_key::is_keyed;
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::format::CacheSave;
use gpui::{App, Global, Task};

use crate::verify::{RequirementResult, Status};

/// What a keyed cache came to on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheOutcome {
    /// The key the cache has now and how many entries the host holds under its name.
    Found { key: String, entries: usize },
    /// A key file is missing from the warm repository: the message names the file and the cache.
    MissingFile(String),
    /// The host could not be read for this cache; the message says why.
    Unavailable(String),
}

/// One keyed cache and what it came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheFact {
    pub cache: String,
    pub outcome: CacheOutcome,
}

/// Reads the keyed caches of a profile from the host.
pub trait CacheFacts: Send + Sync {
    /// The facts of every keyed cache of `profile` in `project`, in profile order.
    fn read(&self, project: &str, profile: &str, cx: &mut App) -> Task<Vec<CacheFact>>;
}

struct Installed(Arc<dyn CacheFacts>);

impl Global for Installed {}

/// Installs the reader of cache facts of this process.
pub fn set(facts: Arc<dyn CacheFacts>, cx: &mut App) {
    cx.set_global(Installed(facts));
}

/// Starts reading the facts of the keyed caches of `profile`; `None` when no reader is installed.
pub fn start(project: &str, profile: &str, cx: &mut App) -> Option<Task<Vec<CacheFact>>> {
    let facts = cx.try_global::<Installed>()?.0.clone();
    Some(facts.read(project, profile, cx))
}

/// The names of the keyed caches of `profile`.
pub fn keyed_names(profile: &Profile) -> Vec<String> {
    profile
        .cache
        .iter()
        .filter(|cache| is_keyed(cache))
        .map(|cache| cache.name.clone())
        .collect()
}

/// Why a keyed cache is skipped when nothing was read.
pub const NO_FACTS: &str = "the host was not read (offline, or no github.toml)";

/// The rows of the caches of `profile`: a `cache:<name>` row for each keyed cache (from `facts`,
/// `None` when nothing was read) and an advisory row for each unkeyed cache that several lane
/// kinds save.
pub fn cache_results(profile: &Profile, facts: Option<&[CacheFact]>) -> Vec<RequirementResult> {
    let mut out = Vec::new();
    for cache in &profile.cache {
        let id = format!("cache:{}", cache.name);
        if is_keyed(cache) {
            let outcome = facts.and_then(|facts| {
                facts
                    .iter()
                    .find(|fact| fact.cache == cache.name)
                    .map(|fact| &fact.outcome)
            });
            let status = match outcome {
                Some(CacheOutcome::Found { key, entries }) => Status::Ok {
                    note: Some(format!("key `{key}`, `{entries}` entries on the host")),
                },
                Some(CacheOutcome::MissingFile(message)) => Status::Failed {
                    message: message.clone(),
                    hint: Some("commit the key file to the warm repository".to_string()),
                },
                Some(CacheOutcome::Unavailable(why)) => Status::Skipped {
                    because: why.clone(),
                },
                None => Status::Skipped {
                    because: NO_FACTS.to_string(),
                },
            };
            out.push(RequirementResult {
                id,
                advisory: false,
                status,
            });
        } else if let CacheSave::Kinds(kinds) = &cache.save
            && kinds.len() > 1
        {
            out.push(RequirementResult {
                id,
                advisory: true,
                status: Status::Failed {
                    message: format!(
                        "cache `{}` is saved by {} lane kinds ({}) with no key",
                        cache.name,
                        kinds.len(),
                        kinds.join(", ")
                    ),
                    hint: Some(
                        "set key_files_in and writer = \"warm\": a keyed cache is written by \
                         the warm job only"
                            .to_string(),
                    ),
                },
            });
        }
    }
    out
}
