//! `github warm --profile <profile> --phase checkout|build`: the warm job of a profile's keyed
//! caches, run on a GitHub Actions runner.
//!
//! The word runs in two places, like `github cache-key` ([`crate::cache_words`]). The engine host
//! loads the plan and answers with a [`WarmRequest`] ([`answer_of`]): the profile's `[warm]` run,
//! its warm repository (name, URL and the variable of its token, never the token), its keyed
//! caches and the names of every secret of the plan. The calling process does the rest with its
//! own environment, since the host may serve several steps and holds neither the token nor the
//! step's output file ([`run_answer`]).
//!
//! Phase `checkout` clones (or fetches) the warm repository under
//! `<state dir>/repositories/<name>` with [`crate::checkouts`] (a leftover directory is reused
//! only when it is a valid clone, else removed and cloned again), moves it to the tip of the
//! remote's default branch, and computes every keyed cache's key from the commit's own blob shas
//! with the functions `cache-key` uses, so the same tree gives the same keys. The outputs
//! `key-<n>` and `restore-<n>` (formatted as `cache-key` writes them), `key-set` and `commit` are
//! appended to the file named by [`OUTPUT_ENV`] in one write, once every key is known: a failed
//! clone or fetch, or a key file missing from the tree, fails the phase with nothing written.
//!
//! Phase `build` runs the `[warm] run` command with `sh -c` in that clone, with an environment
//! built from nothing ([`build_env`]): a fixed list of the runner's base variables, never a
//! secret of the plan nor a git credential or configuration variable, then the `[warm] env`
//! entries. A command that does not exit 0 fails the phase with its exit status and the tail of
//! its output. The phase sets no timeout of its own, and the word does not enforce
//! [`WarmRun::minutes`]: the workflow generator emits it as the step's `timeout-minutes`, and that
//! timeout bounds the phase. Before the command runs, the clone's `credential.helper` (written by
//! the checkout phase) is replaced with an empty entry, so the build has no git credential.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use bongos_confine::safe_git::SafeGit;
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_project_profile_model::format::Cache;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cache_words::{self, CacheKeys, KeyFailure, KeyRequest, KeyedOutcome, OUTPUT_ENV};
use crate::checkouts::{self, GitSetup, Repository};

/// What `warm` says when it reaches the read mode: it is a process mode of its own.
pub const WARM_PROCESS: &str = "runs as bongos-headless github warm --project <checkout> --profile <profile> --phase checkout|build";

/// The prefix of every log line of the word.
const LOG_PREFIX: &str = "github warm";

/// The folder of the state directory that holds the build phase's output.
pub const WARM_LOGS_DIR: &str = "warm";

/// How many lines of the build's output a failure quotes.
pub const TAIL_LINES: usize = 40;

/// The runner's base variables the build phase passes on, when set. Nothing else of this
/// process's environment reaches the build command.
pub const BASE_VARIABLES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "SHELL",
    "CI",
    "GITHUB_ACTIONS",
    "GITHUB_WORKSPACE",
    "RUNNER_OS",
    "RUNNER_ARCH",
    "RUNNER_NAME",
    "RUNNER_TEMP",
    "RUNNER_TOOL_CACHE",
    "RUNNER_WORKSPACE",
    "RUNNER_ENVIRONMENT",
    "RUNNER_DEBUG",
];

/// The phases of the warm job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Clone the warm repository and write the keys.
    Checkout,
    /// Run the `[warm] run` command in the clone.
    Build,
}

impl Phase {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "checkout" => Some(Phase::Checkout),
            "build" => Some(Phase::Build),
            _ => None,
        }
    }
}

/// The profile's `[warm]` run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmRun {
    pub run: String,
    pub env: BTreeMap<String, String>,
    /// Carried for the workflow generator to emit as `timeout-minutes`; the word does not
    /// enforce it.
    pub minutes: Option<u32>,
}

/// What the warm job of a profile works from, taken from the plan by the engine host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmRequest {
    /// The warm repository and the keyed caches, as `cache-key` reads them.
    pub keys: KeyRequest,
    /// The profile's `[warm]` run; `None` when the profile declares none.
    pub run: Option<WarmRun>,
    /// The names of every secret of the plan, repository tokens included: none of them reaches
    /// the build command.
    pub secrets: Vec<String>,
}

/// The names of every secret of `plan`: its secrets and each repository's token variables.
pub fn secret_names(plan: &HostedPlan) -> Vec<String> {
    let mut names: BTreeSet<String> = plan
        .secrets
        .iter()
        .map(|secret| secret.name.clone())
        .collect();
    for repository in &plan.repositories {
        names.insert(repository.token.clone());
        if let Some(read) = &repository.read_token {
            names.insert(read.clone());
        }
    }
    names.into_iter().filter(|name| !name.is_empty()).collect()
}

/// What the warm job of `profile` in `plan` works from.
pub fn warm_request(plan: &HostedPlan, profile: &str) -> WarmRequest {
    WarmRequest {
        keys: cache_words::key_request(plan, profile),
        run: plan
            .warm
            .iter()
            .find(|warm| warm.profile == profile)
            .map(|warm| WarmRun {
                run: warm.run.clone(),
                env: warm.env.clone(),
                minutes: warm.minutes,
            }),
        secrets: secret_names(plan),
    }
}

/// The engine host's answer to `warm`: `{"request": <WarmRequest>}` for a loaded plan, or
/// `{"plan_error": <why>}` when the plan did not load.
pub fn answer_of(plan: Result<&HostedPlan, &String>, profile: &str) -> Value {
    match plan {
        Ok(plan) => match serde_json::to_value(warm_request(plan, profile)) {
            Ok(request) => json!({ "request": request }),
            Err(error) => json!({ "plan_error": error.to_string() }),
        },
        Err(error) => json!({ "plan_error": error }),
    }
}

/// The profile and phase of `--profile <profile> --phase checkout|build` in the arguments after
/// `warm`.
pub fn parse_args(args: &[String]) -> Result<(String, Phase), String> {
    let mut profile = None;
    let mut phase = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--profile" => profile = rest.next().cloned(),
            "--phase" => {
                let value = rest.next().cloned().unwrap_or_default();
                phase = Some(Phase::parse(&value).ok_or_else(|| {
                    format!("github warm: --phase {value:?} is not a phase; try checkout or build")
                })?);
            }
            other => {
                return Err(format!(
                    "github warm: unknown argument {other}; try --profile <profile> --phase checkout|build"
                ));
            }
        }
    }
    let profile = profile
        .filter(|profile| !profile.trim().is_empty())
        .ok_or_else(|| "github warm needs --profile <profile>".to_string())?;
    let phase = phase.ok_or_else(|| "github warm needs --phase checkout|build".to_string())?;
    Ok((profile, phase))
}

/// The environment of the build command, from nothing: the entries of `base` whose names are
/// [`BASE_VARIABLES`], then `warm_env`. A name of `secrets`, and any git credential or
/// configuration variable (`GIT_*`), is dropped from both.
pub fn build_env(
    base: &[(String, String)],
    warm_env: &BTreeMap<String, String>,
    secrets: &[String],
) -> Vec<(String, String)> {
    let refused = |name: &str| {
        name.is_empty()
            || name.contains('=')
            || name.starts_with("GIT_")
            || secrets.iter().any(|secret| secret == name)
    };
    let mut env: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in base {
        if BASE_VARIABLES.contains(&name.as_str()) && !refused(name) {
            env.insert(name.clone(), value.clone());
        }
    }
    for (name, value) in warm_env {
        if !refused(name) {
            env.insert(name.clone(), value.clone());
        }
    }
    env.into_iter().collect()
}

/// The keys of every keyed cache of `request` from the blob shas of one tree by path, computed
/// as `cache-key` computes them from the provider's tree.
pub fn keys_from_blobs(
    request: &KeyRequest,
    blobs: &BTreeMap<String, String>,
) -> Vec<KeyedOutcome> {
    request
        .caches
        .iter()
        .enumerate()
        .map(|(index, cache)| {
            let model = Cache {
                name: cache.name.clone(),
                key_files: cache.key_files.clone(),
                key_files_in: cache.key_files_in.clone(),
                ..Cache::default()
            };
            KeyedOutcome {
                index,
                cache: cache.name.clone(),
                keys: cache_key::cache_key(&request.profile, &model, blobs)
                    .map(|key| CacheKeys {
                        key,
                        restore: cache.restore.clone(),
                    })
                    .map_err(KeyFailure::Missing),
            }
        })
        .collect()
}

/// The text the checkout phase appends to the output file: the `cache-key` outputs, then
/// `key-set` and `commit`.
pub fn render_outputs(outcomes: &[KeyedOutcome], commit: &str, delimiter: &str) -> String {
    let mut out = cache_words::render_outputs(outcomes, delimiter);
    let keys: Vec<&str> = outcomes
        .iter()
        .filter_map(|outcome| outcome.keys.as_ref().ok())
        .map(|keys| keys.key.as_str())
        .collect();
    let _ = writeln!(out, "key-set={}", cache_key::key_set(&keys));
    let _ = writeln!(out, "commit={commit}");
    out
}

/// The declared repository the warm job clones.
fn repository_of(request: &WarmRequest) -> Result<Repository, String> {
    let repository = request
        .keys
        .warm
        .as_ref()
        .map_err(|failure| failure.to_string())?;
    Ok(Repository {
        name: repository.name.clone(),
        url: repository.url.clone(),
        token_variable: repository.token.clone(),
    })
}

/// The profile's warm run, or why there is none.
fn run_of(request: &WarmRequest) -> Result<&WarmRun, String> {
    request
        .run
        .as_ref()
        .ok_or_else(|| format!("profile `{}` declares no [warm] run", request.keys.profile))
}

/// The git of the clone at `clone`, with `setup`'s environment, no prompt and the repository's
/// token set for each command alone.
fn clone_git(clone: &Path, repository: &Repository, setup: &GitSetup<'_>) -> SafeGit {
    let mut git = SafeGit::new(clone.join(".git"), clone);
    for (key, value) in &setup.envs {
        git = git.env(key, value);
    }
    git = git.env("GIT_ASKPASS", "").config("core.askPass", "");
    match (setup.lookup)(&repository.token_variable).filter(|token| !token.is_empty()) {
        Some(token) => git.token_variable(&repository.token_variable, token),
        None => git,
    }
}

/// Runs `args` through `git` with no standard input; the error is git's standard error.
async fn run_git(git: &SafeGit, args: &[&str]) -> Result<Output, String> {
    let mut command = git.command(args).await.map_err(|error| error.to_string())?;
    command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    let output = command
        .output()
        .await
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let subcommand = args.first().copied().unwrap_or_default();
    Err(if stderr.is_empty() {
        format!("git {subcommand} failed with {}", output.status)
    } else {
        format!("git {subcommand} failed: {stderr}")
    })
}

/// The blob shas of `commit`'s tree by path, read from the clone (`git ls-tree -r`).
async fn local_blobs(git: &SafeGit, commit: &str) -> Result<BTreeMap<String, String>, String> {
    let output = run_git(git, &["ls-tree", "-r", "-z", "--full-tree", commit]).await?;
    let mut blobs = BTreeMap::new();
    for entry in output.stdout.split(|byte| *byte == 0) {
        let entry = String::from_utf8_lossy(entry);
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split(' ');
        let (_mode, kind, sha) = (fields.next(), fields.next(), fields.next());
        if kind == Some("blob")
            && let Some(sha) = sha
        {
            blobs.insert(path.to_string(), sha.to_string());
        }
    }
    Ok(blobs)
}

/// The checkout phase with `setup` running git: the clone of the warm repository at the tip of
/// its default branch under `state_dir`, then the text of the outputs. Writes nothing.
pub(crate) async fn checkout_with(
    request: &WarmRequest,
    state_dir: &Path,
    headless: &Path,
    setup: &GitSetup<'_>,
    delimiter: &str,
) -> Result<String, String> {
    run_of(request)?;
    let repository = repository_of(request)?;
    let clone = checkouts::prepare_with(
        state_dir,
        headless,
        std::slice::from_ref(&repository),
        setup,
    )
    .await
    .map_err(|error| error.to_string())?
    .into_iter()
    .next()
    .unwrap_or_else(|| checkouts::clone_path(state_dir, &repository));
    let git = clone_git(&clone, &repository, setup);
    let failed = |error: String| {
        format!(
            "repository {} could not be checked out at its default branch (token secret {}): {error}",
            repository.name, repository.token_variable
        )
    };
    // The remote's `HEAD` is its default branch, whichever it is now.
    run_git(&git, &["fetch", "--quiet", "--no-tags", "origin", "HEAD"])
        .await
        .map_err(failed)?;
    let resolved = run_git(
        &git,
        &["rev-parse", "--verify", "--quiet", "FETCH_HEAD^{commit}"],
    )
    .await
    .map_err(failed)?;
    let commit = String::from_utf8_lossy(&resolved.stdout).trim().to_string();
    run_git(
        &git,
        &["checkout", "--quiet", "--force", "--detach", &commit],
    )
    .await
    .map_err(failed)?;
    let blobs = local_blobs(&git, &commit).await.map_err(failed)?;
    let outcomes = keys_from_blobs(&request.keys, &blobs);
    let missing: Vec<String> = outcomes
        .iter()
        .filter_map(|outcome| outcome.keys.as_ref().err())
        .map(|failure| failure.to_string())
        .collect();
    if !missing.is_empty() {
        return Err(missing.join("; "));
    }
    Ok(render_outputs(&outcomes, &commit, delimiter))
}

/// The build log of `profile` under `state_dir`.
pub fn build_log_path(state_dir: &Path, profile: &str) -> Result<PathBuf, String> {
    let plain = !profile.is_empty()
        && profile
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
    if !plain {
        return Err(format!("profile {profile:?} is not a plain name"));
    }
    Ok(state_dir
        .join(WARM_LOGS_DIR)
        .join(format!("{profile}-build.log")))
}

/// The last `lines` lines of `text`.
fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Replaces every `credential.helper` of the clone's own configuration with one empty entry, so
/// the build command has no git credential: the empty entry makes git ignore the user's and
/// system helpers too, and the headless helper the checkout wrote is gone. Git exits 0 whether
/// or not the key was set.
async fn blank_credential_helper(clone: &Path) -> Result<(), String> {
    let git = SafeGit::new(&clone.join(".git"), clone);
    let mut command = git
        .command(&[
            "config",
            "--local",
            "--replace-all",
            "credential.helper",
            "",
        ])
        .await
        .map_err(|error| error.to_string())?;
    let output = command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped())
        .output()
        .await
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.code() {
        Some(0) => Ok(()),
        _ => Err(format!(
            "blanking the credential helper of {}: {}",
            clone.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// The build phase: the `[warm] run` command with `sh -c` in the clone under `state_dir`, with
/// [`build_env`] of `base`, its output in [`build_log_path`]. The tail of the output on success,
/// or why it failed.
pub(crate) async fn build_with(
    request: &WarmRequest,
    state_dir: &Path,
    base: &[(String, String)],
) -> Result<String, String> {
    let run = run_of(request)?;
    let repository = repository_of(request)?;
    checkouts::check_name(&repository.name)?;
    let clone = checkouts::clone_path(state_dir, &repository);
    if !std::fs::symlink_metadata(clone.join(".git")).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(format!(
            "no clone of repository {} at {}; run github warm --phase checkout first",
            repository.name,
            clone.display()
        ));
    }
    let log_path = build_log_path(state_dir, &request.keys.profile)?;
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("creating {}: {error}", parent.display()))?;
    }
    let log = std::fs::File::create(&log_path)
        .map_err(|error| format!("creating {}: {error}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .map_err(|error| format!("opening {}: {error}", log_path.display()))?;
    blank_credential_helper(&clone).await?;
    let env = build_env(base, &run.env, &request.secrets);
    let mut command = util::command::new_command("/bin/sh");
    command
        .env_clear()
        .envs(env)
        .current_dir(&clone)
        .arg("-c")
        .arg(&run.run)
        .stdin(util::command::Stdio::null())
        .stdout(log)
        .stderr(log_err);
    let status = command
        .status()
        .await
        .map_err(|error| format!("cannot run sh: {error}"))?;
    let output = std::fs::read(&log_path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let tail = tail(&output, TAIL_LINES);
    if status.success() {
        Ok(tail)
    } else {
        let status = match status.code() {
            Some(code) => format!("exit status {code}"),
            None => status.to_string(),
        };
        Err(format!(
            "the [warm] run of profile `{}` failed with {status}; the last lines of its output:\n{tail}",
            request.keys.profile
        ))
    }
}

/// The calling process's half for `phase`: the engine host's `answer` ([`answer_of`]), then the
/// phase with this process's `env` (the token and, for `checkout`, the output file it names as
/// [`OUTPUT_ENV`]), the clone under `state_dir` and `headless` as the credential helper. Returns
/// the exit code: 0 when the phase did its work, 1 otherwise. `log` receives the job's lines,
/// with every secret value of the plan replaced wherever it would appear.
pub fn run_answer(
    phase: Phase,
    answer: &Value,
    env: &dyn Fn(&str) -> Option<String>,
    state_dir: &Path,
    headless: &Path,
    delimiter: &str,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_answer_with(
        phase,
        answer,
        env,
        state_dir,
        headless,
        delimiter,
        Vec::new(),
        log,
    )
}

/// [`run_answer`] with `git_envs` set for every git command of the checkout (tests isolate git's
/// configuration with it).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_answer_with(
    phase: Phase,
    answer: &Value,
    env: &dyn Fn(&str) -> Option<String>,
    state_dir: &Path,
    headless: &Path,
    delimiter: &str,
    git_envs: Vec<(OsString, OsString)>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let request = match parse_answer(answer) {
        Ok(request) => request,
        Err(error) => {
            log(&format!("{LOG_PREFIX}: {error}"));
            return 1;
        }
    };
    let secrets: Vec<String> = request
        .secrets
        .iter()
        .filter_map(|name| env(name))
        .filter(|value| !value.is_empty())
        .collect();
    let mut say = |line: String| {
        let mut line = line;
        for secret in &secrets {
            line = line.replace(secret.as_str(), "<redacted>");
        }
        log(&line);
    };
    let profile = request.keys.profile.clone();
    match phase {
        Phase::Checkout => {
            let lookup = |name: &str| env(name).map(OsString::from);
            let mut setup = GitSetup::new(&lookup);
            setup.envs = git_envs;
            let text = match smol::block_on(checkout_with(
                &request, state_dir, headless, &setup, delimiter,
            )) {
                Ok(text) => text,
                Err(error) => {
                    say(format!(
                        "{LOG_PREFIX}: profile `{profile}`: checkout failed; nothing written: {error}"
                    ));
                    return 1;
                }
            };
            let Some(path) = env(OUTPUT_ENV).filter(|path| !path.is_empty()) else {
                say(format!(
                    "{LOG_PREFIX}: {OUTPUT_ENV} is not set; no output written"
                ));
                return 1;
            };
            if let Err(error) = cache_words::append_output(Path::new(&path), &text) {
                say(format!(
                    "{LOG_PREFIX}: the output file could not be written: {error}"
                ));
                return 1;
            }
            for line in text.lines().filter(|line| line.contains('=')) {
                say(format!("{LOG_PREFIX}: {line}"));
            }
            0
        }
        Phase::Build => {
            let base: Vec<(String, String)> = BASE_VARIABLES
                .iter()
                .filter_map(|name| env(name).map(|value| (name.to_string(), value)))
                .collect();
            match smol::block_on(build_with(&request, state_dir, &base)) {
                Ok(tail) => {
                    if !tail.is_empty() {
                        say(tail);
                    }
                    say(format!(
                        "{LOG_PREFIX}: profile `{profile}`: the [warm] run succeeded"
                    ));
                    0
                }
                Err(error) => {
                    say(format!("{LOG_PREFIX}: {error}"));
                    1
                }
            }
        }
    }
}

/// The request of the engine host's answer, or why there is none.
fn parse_answer(answer: &Value) -> Result<WarmRequest, String> {
    if let Some(error) = answer.get("plan_error") {
        let error = error
            .as_str()
            .map_or_else(|| error.to_string(), str::to_string);
        return Err(format!("the plan could not be loaded: {error}"));
    }
    match answer
        .get("request")
        .cloned()
        .map(serde_json::from_value::<WarmRequest>)
    {
        Some(Ok(request)) => Ok(request),
        Some(Err(error)) => Err(format!(
            "the engine host's answer cannot be read ({error}); use the same bongos version as the host"
        )),
        None => Err(
            "the engine host sent no warm request; use the same bongos version as the host"
                .to_string(),
        ),
    }
}
