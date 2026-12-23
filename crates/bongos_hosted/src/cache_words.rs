//! `github cache-key --profile <profile>`: the keys of a profile's keyed caches, written as the
//! outputs of the workflow step that runs it.
//!
//! The word runs in two places. The engine host loads the plan and answers with a
//! [`KeyRequest`] ([`answer_of`]): the warm repository and each keyed cache's key folders. The
//! calling process then reads the warm repository's tree on its default branch, one `repo_view`
//! for the branch and one `tree` for every blob sha, with the repository's own token (never the
//! Actions token) from its own environment, and writes the step's output file named by its own
//! [`OUTPUT_ENV`] ([`run_answer`]). The host may serve several steps, so it holds neither.
//!
//! The outputs are `key-<n>` and `restore-<n>`, `n` the index of the keyed cache among the
//! profile's keyed caches, written in one append at the end, so a run that dies early leaves no
//! `key-<n>`. A key that cannot be computed (a token not set, a failed or truncated tree, a key
//! folder with no file) is written empty, with an empty restore list, and a log line names the
//! cache and why; a missing file is never hashed as an empty input. A profile with no keyed cache
//! writes nothing, and so does a plan that does not load (the number of keyed caches is not
//! known); both exit 0. No token value reaches the output file or the log.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::Path;

use bongos_forge::{CallOptions, Forge, RepoRef, Token};
use bongos_hosted_model::cache_key::{self, KeyError};
use bongos_hosted_model::plan::{HostedPlan, PlanCache};
use bongos_project_profile_model::format::Cache;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What `cache-key` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_KEY_PROCESS: &str =
    "runs as bongos-headless github cache-key --project <checkout> --profile <profile>";

/// The variable that names the step's output file.
pub const OUTPUT_ENV: &str = "GITHUB_OUTPUT";

/// The prefix of every log line of the word.
const LOG_PREFIX: &str = "github cache-key";

/// Why the profile has no warm repository to read the key files from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepositoryFailure {
    /// The profile has no warm repository and the project does not declare exactly one.
    NoWarmRepository { profile: String },
    /// The warm repository names no declared repository.
    UnknownRepository { repository: String },
}

impl fmt::Display for RepositoryFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RepositoryFailure::NoWarmRepository { profile } => write!(
                f,
                "profile `{profile}` has no warm repository and the project does not declare exactly one"
            ),
            RepositoryFailure::UnknownRepository { repository } => {
                write!(f, "warm repository `{repository}` is not declared")
            }
        }
    }
}

/// Why the key of one keyed cache could not be computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFailure {
    /// No warm repository to read from.
    Repository(RepositoryFailure),
    /// The warm repository's URL is not a GitHub repository.
    NotOnGithub { repository: String },
    /// The warm repository's token variable is unset or empty.
    TokenNotSet {
        variable: String,
        repository: String,
    },
    /// `repo_view` of the warm repository failed.
    DefaultBranch { repository: String, error: String },
    /// `tree` of the warm repository's default branch failed or was truncated.
    Tree { repository: String, error: String },
    /// A key file is missing from the tree, or a key folder holds no file.
    Missing(KeyError),
}

impl fmt::Display for KeyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyFailure::Repository(failure) => failure.fmt(f),
            KeyFailure::NotOnGithub { repository } => {
                write!(f, "warm repository `{repository}` is not on github.com")
            }
            KeyFailure::TokenNotSet {
                variable,
                repository,
            } => write!(
                f,
                "repository token `{variable}` of `{repository}` is not set"
            ),
            KeyFailure::DefaultBranch { repository, error } => write!(
                f,
                "the default branch of `{repository}` could not be read: {error}"
            ),
            KeyFailure::Tree { repository, error } => {
                write!(f, "the tree of `{repository}` could not be read: {error}")
            }
            KeyFailure::Missing(error) => error.fmt(f),
        }
    }
}

/// The declared repository whose tree gives the key files, by its name, clone URL and the
/// variable that holds its token (never the token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmRepository {
    pub name: String,
    pub url: String,
    pub token: String,
}

/// One keyed cache: what enters its key and the prefixes its restore tries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyedCacheRequest {
    pub name: String,
    pub key_files: Vec<String>,
    pub key_files_in: Vec<String>,
    pub restore: Vec<String>,
}

/// What the keys of a profile are computed from, taken from the plan by the engine host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    pub profile: String,
    pub warm: Result<WarmRepository, RepositoryFailure>,
    /// The profile's keyed caches, in plan order.
    pub caches: Vec<KeyedCacheRequest>,
}

/// The key and restore list of one keyed cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeys {
    pub key: String,
    pub restore: Vec<String>,
}

/// One keyed cache of the profile and what its key came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyedOutcome {
    /// The index among the profile's keyed caches, in plan order.
    pub index: usize,
    pub cache: String,
    pub keys: Result<CacheKeys, KeyFailure>,
}

/// The keyed caches of `profile` in `plan`, in plan order.
pub fn keyed_caches<'a>(plan: &'a HostedPlan, profile: &str) -> Vec<&'a PlanCache> {
    plan.caches
        .iter()
        .filter(|cache| cache.profile == profile && cache.keyed.is_some())
        .collect()
}

/// The declared repository whose tree gives `profile`'s key files: its warm run's repository,
/// else the only declared repository.
pub fn warm_repository(
    plan: &HostedPlan,
    profile: &str,
) -> Result<WarmRepository, RepositoryFailure> {
    let found = match plan.warm.iter().find(|warm| warm.profile == profile) {
        Some(warm) => plan
            .repositories
            .iter()
            .find(|repository| repository.name == warm.repository)
            .ok_or_else(|| RepositoryFailure::UnknownRepository {
                repository: warm.repository.clone(),
            })?,
        None => match plan.repositories.as_slice() {
            [only] => only,
            _ => {
                return Err(RepositoryFailure::NoWarmRepository {
                    profile: profile.to_string(),
                });
            }
        },
    };
    Ok(WarmRepository {
        name: found.name.clone(),
        url: found.url.clone(),
        token: found.token.clone(),
    })
}

/// What the keys of `profile` in `plan` are computed from.
pub fn key_request(plan: &HostedPlan, profile: &str) -> KeyRequest {
    KeyRequest {
        profile: profile.to_string(),
        warm: warm_repository(plan, profile),
        caches: keyed_caches(plan, profile)
            .into_iter()
            .filter_map(|cache| {
                let keyed = cache.keyed.as_ref()?;
                Some(KeyedCacheRequest {
                    name: cache.name.clone(),
                    key_files: keyed.key_files.clone(),
                    key_files_in: keyed.key_files_in.clone(),
                    restore: keyed.restore.clone(),
                })
            })
            .collect(),
    }
}

/// The engine host's answer to `cache-key`: `{"request": <KeyRequest>}` for a loaded plan, or
/// `{"plan_error": <why>}` when the plan did not load.
pub fn answer_of(plan: Result<&HostedPlan, &String>, profile: &str) -> Value {
    match plan {
        Ok(plan) => match serde_json::to_value(key_request(plan, profile)) {
            Ok(request) => json!({ "request": request }),
            Err(error) => json!({ "plan_error": error.to_string() }),
        },
        Err(error) => json!({ "plan_error": error }),
    }
}

/// The warm repository's slug and the call options with its token.
fn repository_call(
    repository: &WarmRepository,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(RepoRef, CallOptions), KeyFailure> {
    let slug = cache_key::github_repo(&repository.url).ok_or_else(|| KeyFailure::NotOnGithub {
        repository: repository.name.clone(),
    })?;
    let token = env(&repository.token)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| KeyFailure::TokenNotSet {
            variable: repository.token.clone(),
            repository: repository.name.clone(),
        })?;
    Ok((slug, CallOptions::with_token(Token::new(token))))
}

/// The keys of every keyed cache of `request`, read through `forge` from the warm repository's
/// default branch with its token, which `env` looks up by its variable: one `repo_view`, then
/// one `tree` for every cache. A failed call is the failure of every key; no key is computed
/// from a partial tree.
pub fn keys_from_forge(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<KeyedOutcome> {
    let caches = &request.caches;
    if caches.is_empty() {
        return Vec::new();
    }
    let all_fail = |failure: KeyFailure| {
        caches
            .iter()
            .enumerate()
            .map(|(index, cache)| KeyedOutcome {
                index,
                cache: cache.name.clone(),
                keys: Err(failure.clone()),
            })
            .collect()
    };
    let repository = match &request.warm {
        Ok(repository) => repository,
        Err(failure) => return all_fail(KeyFailure::Repository(failure.clone())),
    };
    let (slug, call) = match repository_call(repository, env) {
        Ok(found) => found,
        Err(failure) => return all_fail(failure),
    };
    let branch = match forge.repo_view(&call, &slug) {
        Ok(info) => info.default_branch,
        Err(error) => {
            return all_fail(KeyFailure::DefaultBranch {
                repository: repository.name.clone(),
                error: error.to_string(),
            });
        }
    };
    let blobs: BTreeMap<String, String> = match forge.tree(&call, &slug, &branch) {
        Ok(tree) => tree.into_iter().map(|blob| (blob.path, blob.sha)).collect(),
        Err(error) => {
            return all_fail(KeyFailure::Tree {
                repository: repository.name.clone(),
                error: error.to_string(),
            });
        }
    };
    caches
        .iter()
        .enumerate()
        .map(|(index, cache)| {
            let model = Cache {
                name: cache.name.clone(),
                key_files: cache.key_files.clone(),
                key_files_in: cache.key_files_in.clone(),
                ..Cache::default()
            };
            let keys = cache_key::cache_key(&request.profile, &model, &blobs)
                .map(|key| CacheKeys {
                    key,
                    restore: cache.restore.clone(),
                })
                .map_err(KeyFailure::Missing);
            KeyedOutcome {
                index,
                cache: cache.name.clone(),
                keys,
            }
        })
        .collect()
}

/// A delimiter for the multi-line values of the output file, random so no value can end it.
pub fn output_delimiter() -> String {
    format!("bongos_{:032x}", rand::random::<u128>())
}

fn heredoc(out: &mut String, name: &str, lines: &[String], delimiter: &str) {
    // A delimiter that a value holds as a line would end the value early: lengthen it.
    let mut delimiter = delimiter.to_string();
    while lines.iter().any(|line| line.contains(&delimiter)) {
        delimiter.push('_');
    }
    out.push_str(&format!("{name}<<{delimiter}\n"));
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&delimiter);
    out.push('\n');
}

/// The text the word appends to the output file: `key-<n>=<key>` and the `restore-<n>` list,
/// one prefix per line, inside `delimiter`. A failed key is written empty with an empty list.
pub fn render_outputs(outcomes: &[KeyedOutcome], delimiter: &str) -> String {
    let mut out = String::new();
    for outcome in outcomes {
        let (key, restore) = match &outcome.keys {
            Ok(keys) => (keys.key.as_str(), keys.restore.as_slice()),
            Err(_) => ("", &[][..]),
        };
        out.push_str(&format!("key-{}={key}\n", outcome.index));
        heredoc(
            &mut out,
            &format!("restore-{}", outcome.index),
            restore,
            delimiter,
        );
    }
    out
}

/// Appends `text` to the file at `path` in one write.
pub fn append_output(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(text.as_bytes())
}

/// The keys of `request`, then one append of the outputs to the file `env` names as
/// [`OUTPUT_ENV`]. Returns the exit code, always 0; `log` receives the job's lines, with the
/// warm repository's token value replaced wherever it would appear.
pub fn run_cache_key(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    delimiter: &str,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let secret = request
        .warm
        .as_ref()
        .ok()
        .and_then(|repository| env(&repository.token))
        .filter(|value| !value.is_empty());
    let mut say = |line: String| {
        let line = match &secret {
            Some(secret) => line.replace(secret.as_str(), "<redacted>"),
            None => line,
        };
        log(&line);
    };
    let profile = &request.profile;
    let outcomes = keys_from_forge(forge, request, env);
    if outcomes.is_empty() {
        say(format!(
            "{LOG_PREFIX}: profile `{profile}` has no keyed cache; nothing written"
        ));
        return 0;
    }
    for outcome in &outcomes {
        match &outcome.keys {
            Ok(keys) => say(format!(
                "{LOG_PREFIX}: cache `{}`: key-{} {}",
                outcome.cache, outcome.index, keys.key
            )),
            Err(failure) => say(format!(
                "{LOG_PREFIX}: cache `{}`: key-{} is empty: {failure}",
                outcome.cache, outcome.index
            )),
        }
    }
    let text = render_outputs(&outcomes, delimiter);
    match env(OUTPUT_ENV).filter(|path| !path.is_empty()) {
        Some(path) => {
            if let Err(error) = append_output(Path::new(&path), &text) {
                say(format!(
                    "{LOG_PREFIX}: the output file could not be written: {error}"
                ));
            }
        }
        None => say(format!(
            "{LOG_PREFIX}: {OUTPUT_ENV} is not set; no output written"
        )),
    }
    0
}

/// The calling process's half: the engine host's `answer` ([`answer_of`]), then
/// [`run_cache_key`] with this process's `env`. A plan that did not load, or an answer this
/// version cannot read, logs a line, writes nothing and exits 0, so the step goes on without
/// the cache.
pub fn run_answer(
    forge: &dyn Forge,
    answer: &Value,
    env: &dyn Fn(&str) -> Option<String>,
    delimiter: &str,
    log: &mut dyn FnMut(&str),
) -> i32 {
    if let Some(error) = answer.get("plan_error") {
        let error = error
            .as_str()
            .map_or_else(|| error.to_string(), str::to_string);
        log(&format!(
            "{LOG_PREFIX}: the plan could not be loaded, so no key is known and nothing was written: {error}"
        ));
        return 0;
    }
    match answer
        .get("request")
        .cloned()
        .map(serde_json::from_value::<KeyRequest>)
    {
        Some(Ok(request)) => run_cache_key(forge, &request, env, delimiter, log),
        Some(Err(error)) => {
            log(&format!(
                "{LOG_PREFIX}: the engine host's answer cannot be read ({error}); nothing written; use the same bongos version as the host"
            ));
            0
        }
        None => {
            log(&format!(
                "{LOG_PREFIX}: the engine host sent no key request; nothing written; use the same bongos version as the host"
            ));
            0
        }
    }
}

/// The profile of `--profile <profile>` in the arguments after `cache-key`.
pub fn parse_profile(args: &[String]) -> Result<String, String> {
    let mut profile = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--profile" => profile = rest.next().cloned(),
            other => {
                return Err(format!(
                    "github cache-key: unknown argument {other}; try --profile <profile>"
                ));
            }
        }
    }
    profile
        .filter(|profile| !profile.trim().is_empty())
        .ok_or_else(|| "github cache-key needs --profile <profile>".to_string())
}
