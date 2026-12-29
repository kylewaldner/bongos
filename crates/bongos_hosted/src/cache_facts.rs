//! What `bongos profile verify` shows of each keyed cache: the key it has now and how many entries
//! the workflow host holds under its name.
//!
//! The keys come from [`cache_words::keys_from_forge_with`], the computation `github cache-key` and the
//! warm job use, over the same [`KeyRequest`], repository token and `RepoRef`: there is no second
//! key computation. The entries come from one `caches_list` of the workflow repository with the
//! Actions credential ([`cache_words::actions_options`]); cache calls stay on the workflow
//! repository, the code repository is read with its own token and never falls back to another. A
//! forge with no tree call gives every cache `Unavailable`. No token value reaches a message.

use bongos_forge::{Forge, RepoRef};

use crate::cache_words::{self, KeyFailure, KeyRequest, ToolClock, ToolRunner};

/// What one keyed cache came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FactResult {
    /// The key the cache has now and how many entries the host holds under its namespace.
    Found { key: String, entries: usize },
    /// A key file is missing: the message names the file and the cache.
    MissingFile(String),
    /// Nothing could be read for this cache; the message says why.
    Unavailable(String),
}

/// One keyed cache of the request and its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheFactRow {
    pub cache: String,
    pub result: FactResult,
}

/// The facts of every keyed cache of `request`, in plan order. `workflow` is the repository the
/// workflows run in (where the cache entries live); `env` looks up the tokens by variable name.
pub fn cache_facts(
    forge: &dyn Forge,
    request: &KeyRequest,
    workflow: Option<&RepoRef>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<CacheFactRow> {
    cache_facts_with(forge, request, workflow, env, None)
}

/// [`cache_facts`] with `tools`, a runner and clock for the caches' `key_toolchain` commands as
/// `cache-key` runs them, so a toolchain cache shows the key a lane would use. With none, which
/// is what [`cache_facts`] gives (it reads on the developer's machine, where no profile command
/// may run), no command runs and a cache with such commands is `Unavailable`: its key is not
/// known here.
pub fn cache_facts_with(
    forge: &dyn Forge,
    request: &KeyRequest,
    workflow: Option<&RepoRef>,
    env: &dyn Fn(&str) -> Option<String>,
    tools: Option<(&dyn ToolRunner, &dyn ToolClock)>,
) -> Vec<CacheFactRow> {
    let secrets: Vec<String> = request
        .warm
        .as_ref()
        .ok()
        .and_then(|repository| env(&repository.token))
        .into_iter()
        .chain(env(bongos_hosted_model::generate::ACTIONS_API_ENV))
        .chain(env(bongos_hosted_model::generate::GITHUB_TOKEN_ENV))
        .filter(|value| !value.is_empty())
        .collect();
    let redactor =
        bongos_redact::Redactor::new(secrets.into_iter().map(bongos_redact::SecretValue::new))
            .with_marker("<redacted>");
    let call = cache_words::actions_options(env);
    let tools =
        tools.and_then(|(runner, clock)| cache_words::toolchain_of(request, env, runner, clock));
    let run_here = tools.is_some();
    cache_words::keys_from_forge_with(forge, request, env, tools.as_ref())
        .into_iter()
        .map(|outcome| {
            let result = match outcome.keys {
                Err(KeyFailure::Missing(error)) => {
                    FactResult::MissingFile(redactor.redact_str(&error.to_string()).into_owned())
                }
                Err(KeyFailure::Toolchain { cache, .. }) if !run_here => FactResult::Unavailable(
                    format!("cache `{cache}`: toolchain not run here; the key is not known"),
                ),
                Err(other) => {
                    FactResult::Unavailable(redactor.redact_str(&other.to_string()).into_owned())
                }
                Ok(keys) => {
                    let namespace = request
                        .caches
                        .get(outcome.index)
                        .map(|cache| cache.namespace.as_str())
                        .unwrap_or_default();
                    match workflow {
                        None => FactResult::Unavailable(
                            "the repository the workflows run in is not known".to_string(),
                        ),
                        Some(slug) => match forge.caches_list(&call, slug, namespace) {
                            Ok(entries) => FactResult::Found {
                                key: keys.key,
                                entries: entries.len(),
                            },
                            Err(error) => FactResult::Unavailable(
                                redactor
                                    .redact_str(&format!(
                                        "the entries of cache `{}` could not be listed: {error}",
                                        outcome.cache
                                    ))
                                    .into_owned(),
                            ),
                        },
                    }
                }
            };
            CacheFactRow {
                cache: outcome.cache,
                result,
            }
        })
        .collect()
}
