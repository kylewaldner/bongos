//! The reader of cache facts of the engine host: `bongos profile verify` shows the key and the
//! entry count of each keyed cache from here ([`bongos_project_profile::cache_facts`] is the
//! seam, [`bongos_hosted::cache_facts`] reads the provider).
//!
//! The plan is the project's hosted plan at the commit it shows, as every `github` word reads it;
//! tokens come from this process's environment. A plan that does not load (no `github.toml`, keyed
//! caches off) or a project that is not open gives no facts, so each keyed row is skipped.

use std::sync::Arc;

use bongos_forge::GhForge;
use bongos_hosted::cache_facts::{FactResult, cache_facts};
use bongos_hosted::cache_words::key_request;
use bongos_lanes::github_host::{load, workflow_repository};
use bongos_project_profile::cache_facts::{CacheFact, CacheFacts, CacheOutcome};
use bongos_work::project_repos::OpenProjectRepos;
use gpui::{App, Task};

/// Reads cache facts through `gh`, for the project repositories this process has open.
pub struct HostCacheFacts;

impl CacheFacts for HostCacheFacts {
    fn read(&self, project: &str, profile: &str, cx: &mut App) -> Task<Vec<CacheFact>> {
        let repo = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project);
        let profile = profile.to_string();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |_cx| {
            let Some(repo) = repo else {
                return Vec::new();
            };
            let loaded = match load(&repo, true).await {
                Ok(loaded) => loaded,
                Err(error) => {
                    log::info!("cache facts: the hosted plan did not load: {error:#}");
                    return Vec::new();
                }
            };
            let request = key_request(&loaded.plan, &profile);
            let workflow = workflow_repository(&loaded);
            executor
                .spawn(async move {
                    cache_facts(&GhForge::new(), &request, workflow.as_ref(), &|name| {
                        std::env::var(name).ok()
                    })
                })
                .await
                .into_iter()
                .map(|row| CacheFact {
                    cache: row.cache,
                    outcome: match row.result {
                        FactResult::Found { key, entries } => CacheOutcome::Found { key, entries },
                        FactResult::MissingFile(text) => CacheOutcome::MissingFile(text),
                        FactResult::Unavailable(text) => CacheOutcome::Unavailable(text),
                    },
                })
                .collect()
        })
    }
}

/// Installs the reader in this process.
pub fn init(cx: &mut App) {
    bongos_project_profile::cache_facts::set(Arc::new(HostCacheFacts), cx);
}
