//! `github cache-key --profile <profile>`: the keys of a profile's keyed caches, written as the
//! outputs of the workflow step that runs it.
//!
//! The keys come from the warm repository's tree on its default branch: one `repo_view` for the
//! branch, then one `file_view` per key file for its blob sha, each with the warm repository's
//! own token (never the Actions token). The outputs are `key-<n>` and `restore-<n>`, `n` the
//! index of the keyed cache among the profile's keyed caches, written to the step's output file
//! in one append at the end, so a run that dies early leaves no `key-<n>`.
//!
//! The word always exits 0. A key that cannot be computed (a token not set, a failed call, a
//! missing key file) is written empty, with an empty restore list, and a log line names the cache
//! and why; a missing file is never hashed as an empty input. A profile with no keyed cache
//! writes nothing. No token value reaches the output file or the log.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::Path;

use bongos_forge::{CallOptions, Forge, ForgeError, RepoRef, Token};
use bongos_hosted_model::cache_key::{self, KeyError};
use bongos_hosted_model::plan::{HostedPlan, PlanCache, PlanRepository};
use bongos_project_profile_model::format::Cache;

/// What `cache-key` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_KEY_PROCESS: &str =
    "runs as bongos-headless github cache-key --project <checkout> --profile <profile>";

/// The variable that names the step's output file.
pub const OUTPUT_ENV: &str = "GITHUB_OUTPUT";

/// The prefix of every log line of the word.
const LOG_PREFIX: &str = "github cache-key";

/// Why the key of one keyed cache could not be computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyFailure {
    /// The profile has no warm repository and the project does not declare exactly one.
    NoWarmRepository { profile: String },
    /// The warm repository names no declared repository.
    UnknownRepository { repository: String },
    /// The warm repository's URL is not a GitHub repository.
    NotOnGithub { repository: String },
    /// The warm repository's token variable is unset or empty.
    TokenNotSet {
        variable: String,
        repository: String,
    },
    /// `repo_view` of the warm repository failed.
    DefaultBranch { repository: String, error: String },
    /// `file_view` of a key file failed with something other than not found.
    FileRead {
        cache: String,
        file: String,
        error: String,
    },
    /// A key folder: the contents API does not list a folder's files with their blob shas.
    KeyFolder { cache: String, folder: String },
    /// A key file is missing from the tree.
    Missing(KeyError),
}

impl fmt::Display for KeyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyFailure::NoWarmRepository { profile } => write!(
                f,
                "profile `{profile}` has no warm repository and the project does not declare exactly one"
            ),
            KeyFailure::UnknownRepository { repository } => {
                write!(f, "warm repository `{repository}` is not declared")
            }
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
            KeyFailure::FileRead { cache, file, error } => write!(
                f,
                "cache `{cache}`: key file `{file}` could not be read: {error}"
            ),
            KeyFailure::KeyFolder { cache, folder } => write!(
                f,
                "cache `{cache}`: key folder `{folder}` cannot be listed through the contents API"
            ),
            KeyFailure::Missing(error) => error.fmt(f),
        }
    }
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
pub fn warm_repository<'a>(
    plan: &'a HostedPlan,
    profile: &str,
) -> Result<&'a PlanRepository, KeyFailure> {
    match plan.warm.iter().find(|warm| warm.profile == profile) {
        Some(warm) => plan
            .repositories
            .iter()
            .find(|repository| repository.name == warm.repository)
            .ok_or_else(|| KeyFailure::UnknownRepository {
                repository: warm.repository.clone(),
            }),
        None => match plan.repositories.as_slice() {
            [only] => Ok(only),
            _ => Err(KeyFailure::NoWarmRepository {
                profile: profile.to_string(),
            }),
        },
    }
}

/// The warm repository's slug and the call options with its token.
fn repository_call(
    repository: &PlanRepository,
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

/// The keys of every keyed cache of `profile`, read through `forge` from the warm repository's
/// default branch with its token, which `env` looks up by its variable. A failure of one step is
/// the failure of every key it touches; no key is computed from a partial tree.
pub fn keys_from_forge(
    forge: &dyn Forge,
    plan: &HostedPlan,
    profile: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<KeyedOutcome> {
    let caches = keyed_caches(plan, profile);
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
    let repository = match warm_repository(plan, profile) {
        Ok(repository) => repository,
        Err(failure) => return all_fail(failure),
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

    // Each path is read once, whichever caches name it.
    let mut read: BTreeMap<String, Result<Option<String>, String>> = BTreeMap::new();
    caches
        .iter()
        .enumerate()
        .map(|(index, cache)| {
            let keyed = cache.keyed.as_ref().expect("keyed caches only");
            let keys = (|| {
                if let Some(folder) = keyed.key_files_in.first() {
                    return Err(KeyFailure::KeyFolder {
                        cache: cache.name.clone(),
                        folder: folder.clone(),
                    });
                }
                let mut blobs = BTreeMap::new();
                for file in &keyed.key_files {
                    let found = read.entry(file.clone()).or_insert_with(|| {
                        match forge.file_view(&call, &slug, file, &branch) {
                            Ok(content) => Ok(Some(content.sha)),
                            Err(ForgeError::NotFound) => Ok(None),
                            Err(error) => Err(error.to_string()),
                        }
                    });
                    match found {
                        Ok(Some(sha)) => {
                            blobs.insert(file.clone(), sha.clone());
                        }
                        Ok(None) => {}
                        Err(error) => {
                            return Err(KeyFailure::FileRead {
                                cache: cache.name.clone(),
                                file: file.clone(),
                                error: error.clone(),
                            });
                        }
                    }
                }
                let model = Cache {
                    name: cache.name.clone(),
                    key_files: keyed.key_files.clone(),
                    ..Cache::default()
                };
                let key =
                    cache_key::cache_key(profile, &model, &blobs).map_err(KeyFailure::Missing)?;
                Ok(CacheKeys {
                    key,
                    restore: keyed.restore.clone(),
                })
            })();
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

/// The word: the keys of `profile`, then one append of the outputs to the file `env` names as
/// [`OUTPUT_ENV`]. Returns the exit code, always 0; `log` receives the job's lines, with the
/// warm repository's token value replaced wherever it would appear.
pub fn run_cache_key(
    forge: &dyn Forge,
    plan: &HostedPlan,
    profile: &str,
    env: &dyn Fn(&str) -> Option<String>,
    delimiter: &str,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let secret = warm_repository(plan, profile)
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
    let outcomes = keys_from_forge(forge, plan, profile, env);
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
