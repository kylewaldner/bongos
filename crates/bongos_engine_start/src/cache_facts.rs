//! The reader of cache facts of the engine host: `bongos profile verify` shows the key and the
//! entry count of each keyed cache from here ([`bongos_project_profile::cache_facts`] is the
//! seam, [`bongos_hosted::cache_facts`] reads the provider).
//!
//! The plan is the project's hosted plan at the commit it shows, as every `github` word reads it;
//! tokens come from this process's environment. The project is the one this process has open, or,
//! in the read mode that serves `profile verify`, the project of the read. A plan that does not
//! load (no `github.toml`, keyed caches off) or a project that is neither gives no facts, so each
//! keyed row is skipped.

use std::sync::Arc;

use bongos_engine_host::ReadProject;
use bongos_forge::GhForge;
use bongos_hosted::cache_facts::{FactResult, cache_facts};
use bongos_hosted::cache_words::key_request;
use bongos_lanes::github_host::{cache_limits, job_budget, load, workflow_repository};
use bongos_lanes::read_modes::read_only_repo;
use bongos_project_profile::cache_facts::{CacheFact, CacheFacts, CacheOutcome};
use bongos_project_repo::ProjectRepo;
use bongos_work::project_repos::OpenProjectRepos;
use gpui::{App, Task};

/// Reads cache facts through `gh`, for the project repositories this process has open.
pub struct HostCacheFacts;

impl CacheFacts for HostCacheFacts {
    fn read(&self, project: &str, profile: &str, cx: &mut App) -> Task<Vec<CacheFact>> {
        let repo = project_repo(project, cx);
        let profile = profile.to_string();
        let executor = cx.background_executor().clone();
        let budget = job_budget(cx);
        let cache_limits = cache_limits(cx);
        cx.spawn(async move |_cx| {
            let Some(repo) = repo else {
                return Vec::new();
            };
            let loaded = match load(&repo, true, budget, cache_limits).await {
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

/// The repository of `project`: the one this process has open, else, in a read mode (which opens
/// no project, see [`ReadProject`]), the read project's repository with its store read only.
fn project_repo(project: &str, cx: &App) -> Option<ProjectRepo> {
    let open = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project);
    if open.is_some() {
        return open;
    }
    let location = ReadProject::get(cx).filter(|location| location.id == project)?;
    match read_only_repo(&location) {
        Ok(repo) => Some(repo),
        Err(error) => {
            log::info!("cache facts: the project could not be read: {error:#}");
            None
        }
    }
}

/// Installs the reader in this process.
pub fn init(cx: &mut App) {
    bongos_project_profile::cache_facts::set(Arc::new(HostCacheFacts), cx);
}
