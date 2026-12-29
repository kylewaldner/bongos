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
//!
//! Under the cache limits setting a cache's `key_toolchain` commands also enter its key: each runs
//! without a shell in the warm repository's clone, with only `PATH` and `HOME`, for at most
//! [`TOOL_TIMEOUT`], and the key and every restore prefix name the toolchain
//! ([`keyed_outcome`]). A command that fails, times out or prints nothing leaves the key empty.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bongos_forge::{CallOptions, Forge, RepoRef, Token};
use bongos_hosted_model::cache_budget::{self as budget, BudgetCache};
use bongos_hosted_model::cache_key::{self, KeyError};
use bongos_hosted_model::generate::{ACTIONS_API_ENV, CLONES_DIR, GITHUB_TOKEN_ENV, keyed_paths};
use bongos_hosted_model::plan::{HostedPlan, KeyedCache, PlanCache};
use bongos_hosted_model::prune;
use bongos_project_profile_model::format::{Cache, CacheBudget};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cache_place::{Kind, StdFs};
use crate::checkouts::GitSetup;

/// What `cache-key` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_KEY_PROCESS: &str =
    "runs as bongos-headless github cache-key --project <checkout> --profile <profile>";

/// What `cache-budget` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_BUDGET_PROCESS: &str =
    "runs as bongos-headless github cache-budget --project <checkout> --profile <profile>";

/// What `cache-prune` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_PRUNE_PROCESS: &str =
    "runs as bongos-headless github cache-prune --project <checkout> --profile <profile>";

/// What `cache-place` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_PLACE_PROCESS: &str = "runs as bongos-headless github cache-place --project <checkout> --profile <profile> --index <n>";

/// What `cache-fit` says when it reaches the read mode: it is a process mode of its own.
pub const CACHE_FIT_PROCESS: &str =
    "runs as bongos-headless github cache-fit --project <checkout> --profile <profile> --index <n>";

/// The variable that names the repository the workflows run in.
pub const REPOSITORY_ENV: &str = "GITHUB_REPOSITORY";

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
    /// A `key_toolchain` command failed, timed out or printed nothing.
    Toolchain { cache: String, command: String },
    /// The clone the `key_toolchain` commands run in is not on the runner, so none was started.
    NoClone { cache: String, clone: PathBuf },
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
            KeyFailure::Toolchain { cache, command } => {
                write!(f, "cache `{cache}`: toolchain `{command}` failed; no key")
            }
            KeyFailure::NoClone { cache, clone } => write!(
                f,
                "cache `{cache}`: the clone `{}` does not exist; no toolchain ran and no key",
                clone.display()
            ),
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KeyedCacheRequest {
    pub name: String,
    pub key_files: Vec<String>,
    pub key_files_in: Vec<String>,
    pub restore: Vec<String>,
    /// The cache's paths as its restore step gives them; only `cache-place` reads them.
    #[serde(default)]
    pub paths: Vec<String>,
    /// The cache's namespace, `bongos.<profile>.<cache>.`.
    #[serde(default)]
    pub namespace: String,
    /// How many saved versions to keep, when declared.
    #[serde(default)]
    pub keep: Option<u32>,
    /// Which of the run's cache budget the cache takes.
    #[serde(default)]
    pub budget: CacheBudget,
    /// The commands whose output enters the key; empty unless the cache limits setting is on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_toolchain: Vec<String>,
    /// The most bytes the cache may take, when declared; `None` unless the cache limits setting
    /// is on. Only `cache-fit` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// What the keys of a profile are computed from, taken from the plan by the engine host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    pub profile: String,
    pub warm: Result<WarmRepository, RepositoryFailure>,
    /// The profile's keyed caches, in plan order.
    pub caches: Vec<KeyedCacheRequest>,
    /// The cache quota in bytes (`[cache] quota_gb`); only `cache-budget` reads it.
    #[serde(default)]
    pub quota_bytes: u64,
    /// The owner's `[cache] write_roots`, set only with the cache limits on
    /// (`github_lanes.cache_limits`); only `cache-place` reads them, and with them `RUNNER_TEMP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_roots: Option<Vec<String>>,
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
                    paths: keyed_paths(plan, cache),
                    namespace: keyed.namespace.clone(),
                    keep: keyed.keep,
                    budget: keyed.budget,
                    key_toolchain: if plan.cache_limits {
                        keyed.key_toolchain.clone()
                    } else {
                        Vec::new()
                    },
                    max_bytes: keyed.max_bytes.filter(|_| plan.cache_limits),
                })
            })
            .collect(),
        quota_bytes: 0,
        write_roots: plan.cache_limits.then(|| plan.cache.write_roots.clone()),
    }
}

/// The engine host's answer to `cache-key`, `cache-budget` and `cache-prune`: `{"request":
/// <KeyRequest>}` for a loaded plan (`quota_gb` is `[cache] quota_gb`), or `{"plan_error": <why>}`
/// when the plan did not load.
pub fn answer_of(plan: Result<&HostedPlan, &String>, profile: &str, quota_gb: u32) -> Value {
    match plan {
        Ok(plan) => match serde_json::to_value(KeyRequest {
            quota_bytes: budget::quota_bytes(quota_gb),
            ..key_request(plan, profile)
        }) {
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
    keys_from_forge_with(forge, request, env, None)
}

/// [`keys_from_forge`] with `tools` running the caches' `key_toolchain` commands
/// ([`keyed_outcome`]). With no `tools`, a cache that has such commands has no key.
pub fn keys_from_forge_with(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    tools: Option<&Toolchain<'_>>,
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
        .map(|(index, cache)| keyed_outcome(&request.profile, index, cache, &blobs, tools))
        .collect()
}

/// The key and restore list of `cache`, the `index`-th keyed cache of `profile`, from the blob
/// shas of one tree by path; the lane's `cache-key` and the warm job both compute keys with it.
/// A cache with `key_toolchain` commands runs each through `tools` after its key files are found,
/// and the outputs enter the key and narrow the restore list
/// ([`cache_key::key_with_tools`], [`cache_key::toolchain_restore`]); a command that fails, times
/// out or prints nothing, or no `tools`, gives no key.
pub fn keyed_outcome(
    profile: &str,
    index: usize,
    cache: &KeyedCacheRequest,
    blobs: &BTreeMap<String, String>,
    tools: Option<&Toolchain<'_>>,
) -> KeyedOutcome {
    let model = Cache {
        name: cache.name.clone(),
        key_files: cache.key_files.clone(),
        key_files_in: cache.key_files_in.clone(),
        ..Cache::default()
    };
    let keys = cache_key::key_files(&model, blobs)
        .map_err(KeyFailure::Missing)
        .and_then(|files| {
            let outputs = toolchain_outputs(tools, cache)?;
            Ok(CacheKeys {
                key: cache_key::key_with_tools(profile, &cache.name, files, &outputs),
                restore: cache_key::toolchain_restore(
                    &cache_key::namespace(profile, &cache.name),
                    &cache.restore,
                    &outputs,
                ),
            })
        });
    KeyedOutcome {
        index,
        cache: cache.name.clone(),
        keys,
    }
}

/// How long one `key_toolchain` command may run before it is killed and the cache has no key.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(30);

/// The most bytes of a `key_toolchain` command's standard output that enter its hash.
pub const TOOL_OUTPUT_MAX: usize = 64 * 1024;

/// How long the word waits between looks at a running `key_toolchain` command.
const TOOL_POLL: Duration = Duration::from_millis(20);

/// The only variables of this process a `key_toolchain` command receives.
pub const TOOL_ENV: [&str; 2] = ["PATH", "HOME"];

/// One `key_toolchain` command as it is started: its words (split on whitespace, no shell), its
/// working directory and its whole environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// A started `key_toolchain` command.
pub trait ToolProcess {
    /// Its captured standard output once it has exited 0, why it failed once it has exited
    /// otherwise, or `None` while it runs.
    fn finished(&mut self) -> Option<Result<Vec<u8>, String>>;
    /// Ends it.
    fn kill(&mut self);
}

/// Starts `key_toolchain` commands: [`ProcessToolRunner`], or a fake in tests.
pub trait ToolRunner {
    fn start(&self, command: &ToolCommand) -> Result<Box<dyn ToolProcess>, String>;
    /// Whether `path` is a directory, so a command is never started in a missing one.
    fn is_dir(&self, path: &Path) -> bool;
}

/// The time a `key_toolchain` command is waited on with: [`SystemToolClock`], or a fake in tests.
pub trait ToolClock {
    fn now(&self) -> Instant;
    /// Waits `pause` before the next look.
    fn pause(&self, pause: Duration);
}

/// The system clock: `Instant::now` and a thread sleep.
pub struct SystemToolClock;

impl ToolClock for SystemToolClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

/// Runs a `key_toolchain` command as a process with only the given environment, no standard
/// input and its standard error discarded, keeping the first [`TOOL_OUTPUT_MAX`] bytes of its
/// standard output.
pub struct ProcessToolRunner;

struct RunningTool {
    child: smol::process::Child,
    output: mpsc::Receiver<Result<Vec<u8>, String>>,
    read: Option<Result<Vec<u8>, String>>,
}

async fn read_capped(
    mut stdout: impl smol::io::AsyncRead + Unpin,
    max: usize,
) -> Result<Vec<u8>, String> {
    use smol::io::AsyncReadExt as _;
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = stdout
            .read(&mut buffer)
            .await
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Ok(kept);
        }
        // Past the limit the output is read and dropped, so the command never blocks on a pipe.
        let room = max - kept.len();
        kept.extend_from_slice(&buffer[..read.min(room)]);
    }
}

impl ToolRunner for ProcessToolRunner {
    fn start(&self, command: &ToolCommand) -> Result<Box<dyn ToolProcess>, String> {
        let mut child = smol::process::Command::new(&command.program)
            .args(&command.args)
            .env_clear()
            .envs(command.env.iter().map(|(name, value)| (name, value)))
            .current_dir(&command.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| error.to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "no standard output".to_string())?;
        let (send, output) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(smol::block_on(read_capped(stdout, TOOL_OUTPUT_MAX)));
        });
        Ok(Box::new(RunningTool {
            child,
            output,
            read: None,
        }))
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
}

impl ToolProcess for RunningTool {
    fn finished(&mut self) -> Option<Result<Vec<u8>, String>> {
        if self.read.is_none() {
            match self.output.try_recv() {
                Ok(read) => self.read = Some(read),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.read = Some(Err("the output was lost".to_string()))
                }
            }
        }
        let status = match self.child.try_status() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(error) => return Some(Err(error.to_string())),
        };
        let read = self.read.take()?;
        Some(if status.success() {
            read
        } else {
            Err(format!("exited with {status}"))
        })
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

/// What runs a cache's `key_toolchain` commands: the runner, the clock its timeout is measured
/// on, the environment of every command ([`Toolchain::env_of`]) and the clone they run in.
pub struct Toolchain<'a> {
    pub runner: &'a dyn ToolRunner,
    pub clock: &'a dyn ToolClock,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

impl Toolchain<'_> {
    /// The [`TOOL_ENV`] variables `env` holds, and nothing else: never a token.
    pub fn env_of(env: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
        TOOL_ENV
            .iter()
            .filter_map(|name| env(name).map(|value| (name.to_string(), value)))
            .collect()
    }

    /// The SHA-256 of `command`'s output, or `None` when it cannot start, fails, outlives
    /// [`TOOL_TIMEOUT`] on the clock (it is then killed) or prints nothing.
    fn output_sha(&self, words: &[&str]) -> Option<String> {
        let (program, args) = words.split_first()?;
        let mut process = self
            .runner
            .start(&ToolCommand {
                program: program.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                cwd: self.cwd.clone(),
                env: self.env.clone(),
            })
            .ok()?;
        let deadline = self.clock.now() + TOOL_TIMEOUT;
        loop {
            if let Some(result) = process.finished() {
                let output = result.ok()?;
                if output.iter().all(u8::is_ascii_whitespace) {
                    return None;
                }
                return Some(cache_key::output_sha(&output));
            }
            if self.clock.now() >= deadline {
                process.kill();
                return None;
            }
            self.clock.pause(TOOL_POLL);
        }
    }
}

/// The `(command, output sha)` pairs of `cache`'s `key_toolchain` commands, each command's words
/// joined by one space; the first that gives no output is the failure. A clone that is not a
/// directory runs none and is the failure.
fn toolchain_outputs(
    tools: Option<&Toolchain<'_>>,
    cache: &KeyedCacheRequest,
) -> Result<Vec<(String, String)>, KeyFailure> {
    if let Some(tools) = tools
        && !cache.key_toolchain.is_empty()
        && !tools.runner.is_dir(&tools.cwd)
    {
        return Err(KeyFailure::NoClone {
            cache: cache.name.clone(),
            clone: tools.cwd.clone(),
        });
    }
    let mut outputs = Vec::new();
    for command in &cache.key_toolchain {
        let words: Vec<&str> = command.split_whitespace().collect();
        let text = words.join(" ");
        let failed = || KeyFailure::Toolchain {
            cache: cache.name.clone(),
            command: text.clone(),
        };
        let sha = tools
            .and_then(|tools| tools.output_sha(&words))
            .ok_or_else(failed)?;
        outputs.push((text, sha));
    }
    Ok(outputs)
}

/// The warm repository's clone on a runner, where `key_toolchain` commands run: the warm job's
/// clone under [`CLONES_DIR`] with this process's `HOME`.
///
/// The lane's `cache-key` step runs before `github job` prepares its clones, so [`run_cache_key`]
/// clones or fetches this one itself ([`prepare_clone`]) when a cache has `key_toolchain`
/// commands; [`run_cache_key_with`] reads the directory as it is.
pub fn runner_clone(request: &KeyRequest, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let repository = request.warm.as_ref().ok()?;
    let home = env("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(format!(
        "{}/{}",
        CLONES_DIR.replace("{home}", &home),
        repository.name
    )))
}

/// The [`Toolchain`] that runs `request`'s `key_toolchain` commands in the warm repository's clone
/// ([`runner_clone`]) with only [`TOOL_ENV`] of `env`; none when the clone's place is not known.
pub fn toolchain_of<'a>(
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    runner: &'a dyn ToolRunner,
    clock: &'a dyn ToolClock,
) -> Option<Toolchain<'a>> {
    runner_clone(request, env).map(|cwd| Toolchain {
        runner,
        clock,
        env: Toolchain::env_of(env),
        cwd,
    })
}

/// Clones or fetches the warm repository's clone ([`runner_clone`]) when some cache has
/// `key_toolchain` commands, so they run on the tip: the lane runs `cache-key` before `github job`
/// prepares its clones, and a fresh runner has none (a reused one an older commit). The clone is
/// the one `github job` then fetches again. Nothing runs for a request with no such command.
fn prepare_clone(request: &KeyRequest, env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let headless = std::env::current_exe()
        .map_err(|error| format!("the warm clone was not prepared: {error}"))?;
    let lookup = |name: &str| std::env::var_os(name);
    prepare_clone_with(request, env, &headless, &GitSetup::new(&lookup))
}

/// [`prepare_clone`] with `headless` as the credential helper's binary and `setup` running git.
/// A clone that is there is fetched and then moved to the tip of the default branch
/// ([`crate::checkouts::prepare_at_tip_with`]), which the key files come from, so the commands
/// read that tip's files.
pub(crate) fn prepare_clone_with(
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    headless: &Path,
    setup: &GitSetup<'_>,
) -> Result<(), String> {
    if request
        .caches
        .iter()
        .all(|cache| cache.key_toolchain.is_empty())
    {
        return Ok(());
    }
    let (Ok(repository), Some(clone)) = (&request.warm, runner_clone(request, env)) else {
        return Ok(());
    };
    // `<state dir>/repositories/<name>`.
    let Some(state_dir) = clone.parent().and_then(Path::parent) else {
        return Ok(());
    };
    let repositories = [crate::checkouts::Repository {
        name: repository.name.clone(),
        url: repository.url.clone(),
        token_variable: repository.token.clone(),
        keep: Vec::new(),
    }];
    smol::block_on(crate::checkouts::prepare_at_tip_with(
        state_dir,
        headless,
        &repositories,
        setup,
    ))
    .map(|_| ())
    .map_err(|error| format!("the warm clone was not prepared: {error}"))
}

/// `text` with the warm repository's token value replaced by `<redacted>`.
pub(crate) fn redact_token(
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    text: String,
) -> String {
    let secret = request
        .warm
        .as_ref()
        .ok()
        .and_then(|repository| env(&repository.token))
        .filter(|value| !value.is_empty());
    bongos_redact::Redactor::new(secret.map(bongos_redact::SecretValue::new))
        .with_marker("<redacted>")
        .redact_str(&text)
        .into_owned()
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
    if let Err(text) = prepare_clone(request, env) {
        log(&format!(
            "{LOG_PREFIX}: {}",
            redact_token(request, env, text)
        ));
    }
    run_cache_key_with(
        forge,
        request,
        env,
        &ProcessToolRunner,
        &SystemToolClock,
        delimiter,
        log,
    )
}

/// [`run_cache_key`] with `runner` and `clock` running the caches' `key_toolchain` commands in
/// the warm repository's clone ([`runner_clone`]), with only [`TOOL_ENV`] of `env`. A cache
/// without such commands runs none; when the clone is not a directory, none runs and every cache
/// with such commands has no key.
pub fn run_cache_key_with(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    runner: &dyn ToolRunner,
    clock: &dyn ToolClock,
    delimiter: &str,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let tools = toolchain_of(request, env, runner, clock);
    let secret = request
        .warm
        .as_ref()
        .ok()
        .and_then(|repository| env(&repository.token))
        .filter(|value| !value.is_empty());
    let redactor = bongos_redact::Redactor::new(secret.map(bongos_redact::SecretValue::new))
        .with_marker("<redacted>");
    let mut say = |line: String| {
        log(&redactor.redact_str(&line));
    };
    let profile = &request.profile;
    let outcomes = keys_from_forge_with(forge, request, env, tools.as_ref());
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
    run_answer_with("cache-key", answer, log, |request, log| {
        run_cache_key(forge, request, env, delimiter, log)
    })
}

/// [`run_answer`] for `cache-budget`.
pub fn run_budget_answer(
    forge: &dyn Forge,
    answer: &Value,
    env: &dyn Fn(&str) -> Option<String>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_answer_with("cache-budget", answer, log, |request, log| {
        run_cache_budget(forge, request, env, log)
    })
}

/// [`run_answer`] for `cache-prune`.
pub fn run_prune_answer(
    forge: &dyn Forge,
    answer: &Value,
    env: &dyn Fn(&str) -> Option<String>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_answer_with("cache-prune", answer, log, |request, log| {
        run_cache_prune(forge, request, env, log)
    })
}

/// [`run_answer`] for `cache-fit`: the `index`-th keyed cache measured with `fs`.
pub fn run_fit_answer(
    forge: &dyn Forge,
    answer: &Value,
    index: usize,
    env: &dyn Fn(&str) -> Option<String>,
    fs: &dyn SizeFs,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_answer_with("cache-fit", answer, log, |request, log| {
        run_cache_fit(forge, request, index, env, fs, log)
    })
}

pub(crate) fn run_answer_with(
    word: &str,
    answer: &Value,
    log: &mut dyn FnMut(&str),
    run: impl FnOnce(&KeyRequest, &mut dyn FnMut(&str)) -> i32,
) -> i32 {
    let prefix = format!("github {word}");
    let nothing = if word == "cache-key" {
        "nothing written"
    } else {
        "nothing done"
    };
    if let Some(error) = answer.get("plan_error") {
        let error = error
            .as_str()
            .map_or_else(|| error.to_string(), str::to_string);
        log(&format!(
            "{prefix}: the plan could not be loaded, so nothing is known and nothing was done: {error}"
        ));
        return 0;
    }
    match answer
        .get("request")
        .cloned()
        .map(serde_json::from_value::<KeyRequest>)
    {
        Some(Ok(request)) => run(&request, log),
        Some(Err(error)) => {
            log(&format!(
                "{prefix}: the engine host's answer cannot be read ({error}); {nothing}; use the same bongos version as the host"
            ));
            0
        }
        None => {
            log(&format!(
                "{prefix}: the engine host sent no key request; {nothing}; use the same bongos version as the host"
            ));
            0
        }
    }
}

/// The call options with the Actions credential alone (see [`actions_call`]).
pub fn actions_options(env: &dyn Fn(&str) -> Option<String>) -> CallOptions {
    [ACTIONS_API_ENV, GITHUB_TOKEN_ENV]
        .iter()
        .find_map(|name| env(name).filter(|value| !value.is_empty()))
        .map(|token| CallOptions::with_token(Token::new(token)))
        .unwrap_or_default()
}

/// The repository the workflows run in and the call options with the Actions credential: the
/// actions token the workflow passes, else the job's own token, else the provider's own sign-in
/// (the same order as the dispatcher's calls).
pub fn actions_call(
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(RepoRef, CallOptions), String> {
    let slug = env(REPOSITORY_ENV)
        .and_then(|slug| RepoRef::parse(&slug))
        .ok_or_else(|| {
            format!("the repository the workflows run in is not known ({REPOSITORY_ENV})")
        })?;
    let call = actions_options(env);
    Ok((slug, call))
}

/// A line sink that replaces the values of the credentials `env` holds.
fn redacting<'a>(
    env: &'a dyn Fn(&str) -> Option<String>,
    request: &KeyRequest,
    log: &'a mut dyn FnMut(&str),
    prefix: &'a str,
) -> impl FnMut(String) + 'a {
    let mut secrets: Vec<String> = Vec::new();
    if let Ok(repository) = &request.warm {
        secrets.extend(env(&repository.token));
    }
    secrets.extend(
        [ACTIONS_API_ENV, GITHUB_TOKEN_ENV]
            .iter()
            .filter_map(|name| env(name)),
    );
    secrets.retain(|value| !value.is_empty());
    let redactor =
        bongos_redact::Redactor::new(secrets.into_iter().map(bongos_redact::SecretValue::new))
            .with_marker("<redacted>");
    move |line: String| {
        log(&redactor.redact_str(&format!("{prefix}: {line}")));
    }
}

/// `github cache-budget`: one append of `save-<n>=true|false` for each keyed cache of `request`
/// to the file `env` names as [`OUTPUT_ENV`], from [`budget::decide`] over the repository's
/// cache usage and the size of each cache's newest entry. A usage that cannot be read is no
/// usage (first caches save, last caches do not); a cache whose list failed has no newest size.
/// Always 0.
pub fn run_cache_budget(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let mut say = redacting(env, request, log, "github cache-budget");
    if request.caches.is_empty() {
        say(format!(
            "profile `{}` has no keyed cache; nothing written",
            request.profile
        ));
        return 0;
    }
    let target = actions_call(env);
    let (usage, newest): (Option<_>, Vec<Option<u64>>) = match &target {
        Ok((slug, call)) => {
            let usage = match forge.cache_usage(call, slug) {
                Ok(usage) => Some(usage),
                Err(error) => {
                    say(format!("the cache usage could not be read: {error}"));
                    None
                }
            };
            let newest = request
                .caches
                .iter()
                .map(
                    |cache| match forge.caches_list(call, slug, &cache.namespace) {
                        Ok(entries) => budget::newest_size(&entries),
                        Err(error) => {
                            say(format!(
                                "cache `{}`: the entries could not be listed: {error}",
                                cache.name
                            ));
                            None
                        }
                    },
                )
                .collect();
            (usage, newest)
        }
        Err(error) => {
            say(error.clone());
            (None, vec![None; request.caches.len()])
        }
    };
    let caches: Vec<BudgetCache> = request
        .caches
        .iter()
        .zip(&newest)
        .map(|(cache, newest_size)| BudgetCache {
            budget: cache.budget,
            newest_size: *newest_size,
        })
        .collect();
    let saves = budget::decide(usage, request.quota_bytes, &caches);
    let mut text = String::new();
    for (index, (cache, save)) in request.caches.iter().zip(&saves).enumerate() {
        text.push_str(&format!("save-{index}={save}\n"));
        say(format!("cache `{}`: save-{index} {save}", cache.name));
    }
    match env(OUTPUT_ENV).filter(|path| !path.is_empty()) {
        Some(path) => {
            if let Err(error) = append_output(Path::new(&path), &text) {
                say(format!("the output file could not be written: {error}"));
            }
        }
        None => say(format!("{OUTPUT_ENV} is not set; no output written")),
    }
    0
}

/// `github cache-prune`: for each keyed cache of `request`, lists the entries under its
/// namespace, plans with [`prune::plan`] (protecting the current keys, read as `cache-key` reads
/// them) and deletes by id. A key that cannot be computed leaves that cache untouched; a failed
/// list deletes nothing; a failed delete is logged and left for the next run; a delete that
/// finds the entry gone counts as deleted. Always 0.
pub fn run_cache_prune(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_cache_prune_with(
        forge,
        request,
        env,
        &ProcessToolRunner,
        &SystemToolClock,
        log,
    )
}

/// [`run_cache_prune`] with `runner` and `clock` running the caches' `key_toolchain` commands as
/// `cache-key` runs them ([`run_cache_key_with`]), so the current keys it protects are the ones
/// the lane restored and will save under.
pub fn run_cache_prune_with(
    forge: &dyn Forge,
    request: &KeyRequest,
    env: &dyn Fn(&str) -> Option<String>,
    runner: &dyn ToolRunner,
    clock: &dyn ToolClock,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let tools = toolchain_of(request, env, runner, clock);
    let outcomes = keys_from_forge_with(forge, request, env, tools.as_ref());
    let mut say = redacting(env, request, log, "github cache-prune");
    if request.caches.is_empty() {
        say(format!(
            "profile `{}` has no keyed cache; nothing pruned",
            request.profile
        ));
        return 0;
    }
    let (slug, call) = match actions_call(env) {
        Ok(target) => target,
        Err(error) => {
            say(format!("{error}; nothing pruned"));
            return 0;
        }
    };
    for (cache, outcome) in request.caches.iter().zip(&outcomes) {
        let current = match &outcome.keys {
            Ok(keys) => keys.key.clone(),
            Err(failure) => {
                say(format!(
                    "cache `{}`: the current key is not known ({failure}); nothing pruned",
                    cache.name
                ));
                continue;
            }
        };
        let entries = match forge.caches_list(&call, &slug, &cache.namespace) {
            Ok(entries) => entries,
            Err(error) => {
                say(format!(
                    "cache `{}`: the entries could not be listed ({error}); nothing pruned",
                    cache.name
                ));
                continue;
            }
        };
        let declared = PlanCache {
            profile: request.profile.clone(),
            name: cache.name.clone(),
            paths: Vec::new(),
            key_files: cache.key_files.clone(),
            key_env: Vec::new(),
            kinds: Vec::new(),
            saved_by: Vec::new(),
            keyed: Some(KeyedCache {
                namespace: cache.namespace.clone(),
                key_files: cache.key_files.clone(),
                key_files_in: cache.key_files_in.clone(),
                restore: cache.restore.clone(),
                writer: None,
                keep: cache.keep,
                budget: cache.budget,
                key_toolchain: cache.key_toolchain.clone(),
                max_bytes: cache.max_bytes,
            }),
        };
        let doomed = prune::plan(&entries, &[declared], &[current]);
        let mut deleted = 0usize;
        for id in &doomed {
            match forge.cache_delete(&call, &slug, *id) {
                Ok(()) => deleted += 1,
                Err(bongos_forge::ForgeError::NotFound) => {
                    deleted += 1;
                    say(format!(
                        "cache `{}`: entry {id} was already deleted",
                        cache.name
                    ));
                }
                Err(error) => say(format!(
                    "cache `{}`: entry {id} could not be deleted ({error}); the next run prunes again",
                    cache.name
                )),
            }
        }
        say(format!(
            "cache `{}`: {} listed, {deleted} deleted, {} kept",
            cache.name,
            entries.len(),
            entries.len() - deleted.min(entries.len())
        ));
    }
    0
}

/// What `cache-fit` reads of the file system, never following a symlink, so a test can use a fake.
pub trait SizeFs {
    /// What `path` is, a symlink itself not followed, and its length in bytes (a file's size).
    fn entry(&self, path: &Path) -> io::Result<(Kind, u64)>;
    /// The paths of the entries of the folder `path`.
    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>>;
}

impl SizeFs for StdFs {
    fn entry(&self, path: &Path) -> io::Result<(Kind, u64)> {
        let metadata = std::fs::symlink_metadata(path)?;
        let kind = metadata.file_type();
        Ok(if kind.is_symlink() {
            (Kind::Symlink, 0)
        } else if kind.is_dir() {
            (Kind::Directory, 0)
        } else {
            (Kind::File, metadata.len())
        })
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect()
    }
}

/// The size of a cache's paths, as far as [`measure`] counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measured {
    /// The bytes of every file under the paths: at most the cap.
    Under(u64),
    /// More than the cap; counting stopped there.
    Over,
}

/// The bytes of the files under `paths`, walked without following a symlink (a symlink counts
/// nothing), counting stopped as soon as the total passes `cap`. A path that does not exist, or
/// an entry that cannot be read, counts nothing.
pub fn measure(paths: &[PathBuf], cap: u64, fs: &dyn SizeFs) -> Measured {
    let mut total: u64 = 0;
    let mut pending: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    while let Some(path) = pending.pop() {
        match fs.entry(&path) {
            Ok((Kind::File, bytes)) => {
                total = total.saturating_add(bytes);
                if total > cap {
                    return Measured::Over;
                }
            }
            Ok((Kind::Directory, _)) => {
                if let Ok(children) = fs.read_dir(&path) {
                    pending.extend(children);
                }
            }
            Ok((Kind::Symlink, _)) | Err(_) => {}
        }
    }
    Measured::Under(total)
}

/// A cache path as this runner names it: `{home}` or a leading `~` is `home`, a relative path is
/// under `base`. An exclusion (`!path`) or an empty path is `None`.
fn runner_path(path: &str, home: &str, base: &str) -> Option<PathBuf> {
    let path = path.trim();
    if path.is_empty() || path.starts_with('!') {
        return None;
    }
    let home = home.trim_end_matches('/');
    let mut expanded = path.to_string();
    for lead in ["{home}", "~"] {
        if let Some(rest) = path.strip_prefix(lead)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            expanded = format!("{home}{rest}");
            break;
        }
    }
    let expanded = expanded.replace("{home}", home);
    if expanded.starts_with('/') {
        Some(PathBuf::from(expanded))
    } else {
        Some(Path::new(base).join(expanded))
    }
}

/// `github cache-fit --index <n>`: whether the `index`-th keyed cache of `request` fits, as one
/// append of `fit-<n>=true|false` to the file `env` names as [`OUTPUT_ENV`]. The cache's paths are
/// measured ([`measure`]) against its cap ([`budget::cap_bytes`]); a cache over it is not saved.
/// Under it, the oldest entries of the profile's declared caches are deleted ([`budget::evict`];
/// never a current key, read as `cache-prune` reads them) until the usage and this cache's size
/// fall under 90% of the quota. Still too big after that, a `last` cache is not saved and a
/// `first` one is. A usage, list or current key that cannot be read deletes nothing, and the cap
/// alone answers. A failed delete is logged and left for the next run; a delete that finds the
/// entry gone counts as deleted. Nothing is written when the cache or `HOME` is not known, which
/// the save reads as fit. Always 0.
pub fn run_cache_fit(
    forge: &dyn Forge,
    request: &KeyRequest,
    index: usize,
    env: &dyn Fn(&str) -> Option<String>,
    fs: &dyn SizeFs,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_cache_fit_with(
        forge,
        request,
        index,
        env,
        fs,
        &ProcessToolRunner,
        &SystemToolClock,
        log,
    )
}

/// [`run_cache_fit`] with `runner` and `clock` running the caches' `key_toolchain` commands as
/// `cache-key` runs them ([`run_cache_key_with`]), so the current keys it never evicts are the
/// ones the lane restored and will save under.
#[allow(clippy::too_many_arguments)]
pub fn run_cache_fit_with(
    forge: &dyn Forge,
    request: &KeyRequest,
    index: usize,
    env: &dyn Fn(&str) -> Option<String>,
    fs: &dyn SizeFs,
    runner: &dyn ToolRunner,
    clock: &dyn ToolClock,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let mut say = redacting(env, request, log, "github cache-fit");
    let Some(cache) = request.caches.get(index) else {
        say(format!(
            "profile `{}` has {} keyed caches, no index {index}; nothing written",
            request.profile,
            request.caches.len()
        ));
        return 0;
    };
    let Some(home) = env("HOME").filter(|home| home.starts_with('/')) else {
        say("HOME is not set to an absolute path; nothing measured, nothing written".into());
        return 0;
    };
    let base = env("GITHUB_WORKSPACE")
        .filter(|path| path.starts_with('/'))
        .or_else(|| env("PWD").filter(|path| path.starts_with('/')))
        .unwrap_or_else(|| home.clone());
    let quota_gb = u32::try_from(request.quota_bytes / budget::BYTES_PER_GB).unwrap_or(u32::MAX);
    let cap = budget::cap_bytes(cache.max_bytes, quota_gb);
    let paths: Vec<PathBuf> = cache
        .paths
        .iter()
        .filter_map(|path| runner_path(path, &home, &base))
        .collect();
    let fit = match measure(&paths, cap, fs) {
        Measured::Over => {
            say(format!(
                "cache `{}`: over max_bytes ({cap} bytes); not saved",
                cache.name
            ));
            false
        }
        Measured::Under(size) => {
            let tools = toolchain_of(request, env, runner, clock);
            fit_after_eviction(forge, request, cache, size, env, tools.as_ref(), &mut say)
        }
    };
    match env(OUTPUT_ENV).filter(|path| !path.is_empty()) {
        Some(path) => {
            if let Err(error) = append_output(Path::new(&path), &format!("fit-{index}={fit}\n")) {
                say(format!("the output file could not be written: {error}"));
            }
        }
        None => say(format!("{OUTPUT_ENV} is not set; no output written")),
    }
    0
}

/// `YYYY-MM-DDTHH:MM:SS.<digits>Z` as the 20-character `YYYY-MM-DDTHH:MM:SSZ` that
/// [`budget::evict`] orders by; any other text is returned unchanged.
pub(crate) fn whole_seconds(created_at: &str) -> String {
    let bytes = created_at.as_bytes();
    let fractional = bytes.len() >= 22
        && bytes[19] == b'.'
        && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)
        && bytes[bytes.len() - 1] == b'Z'
        && created_at.is_char_boundary(19);
    if fractional {
        format!("{}Z", &created_at[..19])
    } else {
        created_at.to_string()
    }
}

/// Whether `cache`, `size` bytes and under its cap, saves once the oldest entries are evicted.
fn fit_after_eviction(
    forge: &dyn Forge,
    request: &KeyRequest,
    cache: &KeyedCacheRequest,
    size: u64,
    env: &dyn Fn(&str) -> Option<String>,
    tools: Option<&Toolchain<'_>>,
    say: &mut dyn FnMut(String),
) -> bool {
    let name = &cache.name;
    let mut cap_alone = |why: String| {
        say(format!(
            "cache `{name}`: {why}; nothing evicted, under its cap it saves"
        ));
        true
    };
    if request.quota_bytes == 0 {
        return cap_alone("the quota is 0".into());
    }
    let (slug, call) = match actions_call(env) {
        Ok(target) => target,
        Err(error) => return cap_alone(error),
    };
    let mut protect = Vec::new();
    for outcome in keys_from_forge_with(forge, request, env, tools) {
        match outcome.keys {
            Ok(keys) => protect.push(keys.key),
            Err(failure) => {
                return cap_alone(format!(
                    "the current key of cache `{}` is not known ({failure})",
                    outcome.cache
                ));
            }
        }
    }
    let used = match forge.cache_usage(&call, &slug) {
        Ok(usage) => usage.active_caches_size_in_bytes,
        Err(error) => return cap_alone(format!("the cache usage could not be read ({error})")),
    };
    let mut entries: Vec<budget::EvictEntry> = Vec::new();
    for declared in &request.caches {
        if declared.namespace.is_empty() {
            return cap_alone(format!("cache `{}` names no namespace", declared.name));
        }
        match forge.caches_list(&call, &slug, &declared.namespace) {
            Ok(listed) => {
                for entry in listed {
                    if entries.iter().all(|known| known.id != entry.id) {
                        entries.push(budget::EvictEntry {
                            id: entry.id,
                            key: entry.key,
                            created_at: whole_seconds(&entry.created_at),
                            bytes: entry.size_in_bytes,
                            declared: true,
                        });
                    }
                }
            }
            Err(error) => {
                return cap_alone(format!(
                    "the entries of cache `{}` could not be listed ({error})",
                    declared.name
                ));
            }
        }
    }
    let doomed = budget::evict(&entries, used, request.quota_bytes, size, &protect);
    let mut freed: u64 = 0;
    for id in &doomed {
        let bytes = entries
            .iter()
            .find(|entry| entry.id == *id)
            .map_or(0, |entry| entry.bytes);
        match forge.cache_delete(&call, &slug, *id) {
            Ok(()) => freed = freed.saturating_add(bytes),
            Err(bongos_forge::ForgeError::NotFound) => {
                freed = freed.saturating_add(bytes);
                say(format!("cache `{name}`: entry {id} was already deleted"));
            }
            Err(error) => say(format!(
                "cache `{name}`: entry {id} could not be deleted ({error}); the next run evicts again"
            )),
        }
    }
    let after = u128::from(used.saturating_sub(freed)) + u128::from(size);
    if after * 10 < u128::from(request.quota_bytes) * 9 {
        say(format!(
            "cache `{name}`: {size} bytes fit after evicting {} entries ({freed} bytes)",
            doomed.len()
        ));
        return true;
    }
    match cache.budget {
        CacheBudget::First => {
            say(format!(
                "cache `{name}`: {size} bytes do not fit under 90% of the quota after evicting {} entries; a first cache saves",
                doomed.len()
            ));
            true
        }
        CacheBudget::Last => {
            say(format!(
                "cache `{name}`: {size} bytes do not fit under 90% of the quota after evicting {} entries; not saved",
                doomed.len()
            ));
            false
        }
    }
}

/// `--profile <profile> --index <n>` of the arguments after the word `cache-place` or
/// `cache-fit`.
pub fn parse_profile_index_of(word: &str, args: &[String]) -> Result<(String, usize), String> {
    let mut profile = None;
    let mut index = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--profile" => profile = rest.next().cloned(),
            "--index" => {
                let value = rest.next().cloned().unwrap_or_default();
                index = Some(value.parse::<usize>().map_err(|_| {
                    format!("github {word}: --index needs a number, not `{value}`")
                })?);
            }
            other => {
                return Err(format!(
                    "github {word}: unknown argument {other}; try --profile <profile> --index <n>"
                ));
            }
        }
    }
    let profile = profile
        .filter(|profile| !profile.trim().is_empty())
        .ok_or_else(|| format!("github {word} needs --profile <profile>"))?;
    let index = index.ok_or_else(|| format!("github {word} needs --index <n>"))?;
    Ok((profile, index))
}

/// The profile of `--profile <profile>` in the arguments after `cache-key`.
pub fn parse_profile(args: &[String]) -> Result<String, String> {
    parse_profile_of("cache-key", args)
}

/// The profile of `--profile <profile>` in the arguments after the word `cache-key`,
/// `cache-budget` or `cache-prune`.
pub fn parse_profile_of(word: &str, args: &[String]) -> Result<String, String> {
    let mut profile = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--profile" => profile = rest.next().cloned(),
            other => {
                return Err(format!(
                    "github {word}: unknown argument {other}; try --profile <profile>"
                ));
            }
        }
    }
    profile
        .filter(|profile| !profile.trim().is_empty())
        .ok_or_else(|| format!("github {word} needs --profile <profile>"))
}
