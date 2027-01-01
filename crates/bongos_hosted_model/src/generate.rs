//! The generated workflow files: pure text from a [`HostedPlan`], no I/O.
//!
//! [`generate`] gives every file the plan needs: `bongos-dispatch.yml`, `bongos-timer.yml`,
//! `bongos-verify.yml` and one `bongos-lane-<kind>.yml` per hosted kind in the workflow host,
//! `bongos-fan.yml` there too when the plan has a hosted kind and `caps.fan_out` is above 0, and
//! `bongos-wake.yml` in the project repository when another repository hosts the workflows.
//!
//! Every file starts with a header: the generator version, the definitions commit the plan was
//! read from, and `bongos-generated: sha256=<hash>`, the SHA-256 of the body (everything after
//! that line) as generated. [`is_edited`] tells a file whose body no longer matches. The plan does
//! not carry the definitions commit (it is built from the definitions' contents, not their
//! history), so the caller passes it in [`GenerateOptions`].
//!
//! The files never trigger on `pull_request`, `pull_request_target` or `workflow_run`, upload an artifact only
//! of a failed or cancelled job's log folders, set minimal `permissions`, pin every action to a commit
//! ([`crate::actions`]), never interpolate an input into a script (inputs reach scripts through
//! `env`), and never put a credential in a URL: the project repository is cloned with the headless
//! binary as git's credential helper. The binary, the clone and the data directory live under
//! [`HOSTED_ROOT`], outside the workspace and `$HOME`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use bongos_project_repo_model::release::{ReleaseAddress, release_address};
use sha2::{Digest, Sha256};

use crate::FanCache;
use crate::actions::{CACHE_RESTORE, CACHE_SAVE, UPLOAD_ARTIFACT};
use crate::fan::FAN_FILE;
use crate::note::{RUN_ATTEMPT_ENV, RUN_ID_ENV, RUN_URL_ENV};
use crate::plan::{
    HostedPlan, PlanCache, PlanKind, PlanRepository, PlanWarm, SecretRole, WorkflowHost,
};
use crate::platform::Platform;
use crate::requirements::TIMER_ENVIRONMENT;

mod cache;
mod dispatch;
mod fan;
mod header;
mod lane;
mod shell;
mod steps;
mod timer;
mod verify;
mod wake;
mod warm;
mod yaml;

pub(crate) use self::cache::warm_repository;
use self::cache::*;
pub use self::cache::{CLONES_DIR, keyed_paths};
use self::dispatch::*;
use self::fan::*;
use self::header::*;
pub use self::header::{
    bodies_match, content_hash, fan_safety_steps, header_hash, is_edited, safety_steps,
    warm_safety_steps,
};
use self::lane::*;
pub use self::shell::*;
use self::steps::*;
use self::timer::*;
use self::verify::*;
use self::wake::*;
pub use self::warm::warm_job_key;
use self::warm::*;
use self::yaml::*;

/// The version of this generator, written in every header.
pub const GENERATOR_VERSION: u32 = 2;

pub const WORKFLOWS_DIR: &str = ".github/workflows";
pub const DISPATCH_FILE: &str = ".github/workflows/bongos-dispatch.yml";
pub const TIMER_FILE: &str = ".github/workflows/bongos-timer.yml";
pub const VERIFY_FILE: &str = ".github/workflows/bongos-verify.yml";
/// The warm file, which runs the warm job of each profile with a `[warm]` table.
pub const WARM_FILE: &str = ".github/workflows/bongos-warm.yml";
/// In the project repository, only when the workflow host is another repository.
pub const WAKE_FILE: &str = crate::requirements::WAKE_WORKFLOW_FILE;

/// The `repository_dispatch` type that starts the dispatcher.
pub const DISPATCH_EVENT: &str = "bongos-dispatch";
/// The concurrency group of the verify workflow: a second set up waits behind a running verify.
pub const VERIFY_CONCURRENCY: &str = "bongos-verify";
/// The paths of the project repository whose push wakes the dispatcher.
pub const DEFINITIONS_PATHS: &str = "definitions/**";

pub const ENGINE_ID_ENV: &str = "BONGOS_ENGINE_ID";
pub const RUNNER_LABEL_ENV: &str = "BONGOS_RUNNER_LABEL";
pub const DATA_DIR_ENV: &str = "BONGOS_DATA_DIR";
/// The engine id of the dispatcher pass, which the dispatcher workflow sets and the pass requires.
pub const DISPATCHER_ENGINE: &str = "hosted-dispatcher";
/// The engine id of the verify job.
pub const VERIFY_ENGINE: &str = "hosted-verify";
pub const ROLE_ENV: &str = "BONGOS_HOSTED_ROLE";
/// The variables a lane job sets besides the declared secrets, in the order they are written.
pub const HOSTED_ENV_NAMES: [&str; 7] = [
    ENGINE_ID_ENV,
    RUNNER_LABEL_ENV,
    DATA_DIR_ENV,
    ROLE_ENV,
    RUN_ID_ENV,
    RUN_ATTEMPT_ENV,
    RUN_URL_ENV,
];

/// The job's own token, for a step that calls the Actions API with it.
pub const GITHUB_TOKEN_ENV: &str = "GITHUB_TOKEN";
/// The variable a step that calls the Actions API reads its credential from.
pub const ACTIONS_API_ENV: &str = "ACTIONS_API_TOKEN";
/// The timer step's default branch.
pub const DEFAULT_BRANCH_ENV: &str = "DEFAULT_BRANCH";
/// The verify step's nonce.
pub const NONCE_ENV: &str = "NONCE";
/// The trigger lane's firing.
pub const FIRING_ENV: &str = "FIRING";
/// The wake step's token.
pub const WAKE_ENV: &str = "WAKE";
/// The branch step's fan request id.
pub const FAN_REQUEST_ENV: &str = "FAN_REQUEST";
/// The branch step's round.
pub const FAN_ROUND_ENV: &str = "FAN_ROUND";
/// The branch step's index.
pub const FAN_INDEX_ENV: &str = "FAN_INDEX";
/// The variables the generator sets in a step's own `env`. With [`HOSTED_ENV_NAMES`], no secret
/// may take one of these names, or one of the two would hide the other.
pub const STEP_ENV_NAMES: [&str; 9] = [
    GITHUB_TOKEN_ENV,
    ACTIONS_API_ENV,
    DEFAULT_BRANCH_ENV,
    NONCE_ENV,
    FIRING_ENV,
    WAKE_ENV,
    FAN_REQUEST_ENV,
    FAN_ROUND_ENV,
    FAN_INDEX_ENV,
];

/// The step of a warm job that runs the build phase.
pub const WARM_BUILD_STEP: &str = "bongos-warm-build";
/// The id of the warm job's install step, emitted when the plan keeps the hosted setup warm.
pub const WARM_INSTALL_STEP: &str = "bongos-warm-install";

/// The step of a warm job that prunes old cache entries.
pub const WARM_PRUNE_STEP: &str = "bongos-cache-prune";

/// The steps a warm job must keep.
pub const WARM_SAFETY_STEPS: [&str; 2] = [WARM_BUILD_STEP, WARM_PRUNE_STEP];

/// The timeout of a warm job whose `[warm]` gives no `minutes`.
pub const DEFAULT_WARM_MINUTES: u32 = 120;

/// The name of the job in a lane file.
pub const LANE_JOB: &str = "lane";
/// The step that runs the lane's work.
pub const JOB_STEP: &str = "bongos-job";
/// The step that always runs after it and gives unfinished work back.
pub const FINISH_STEP: &str = "bongos-finish";
/// The steps a lane file must keep.
pub const SAFETY_STEPS: [&str; 2] = [JOB_STEP, FINISH_STEP];

/// The name of the job in the fan file.
pub const FAN_JOB: &str = "branch";
/// The step of the fan file that runs one branch.
pub const BRANCH_STEP: &str = "bongos-branch";
/// The steps the fan file must keep.
pub const FAN_SAFETY_STEPS: [&str; 1] = [BRANCH_STEP];
/// The engine id prefix of a branch job.
pub const BRANCH_ENGINE_PREFIX: &str = "hosted-branch";

/// The header line that carries the body's hash.
pub const HASH_MARKER: &str = "# bongos-generated: sha256=";

/// The runner of the dispatcher, timer and verify jobs when the plan has no hosted kind, and of
/// the wake job.
pub const CONTROL_LABEL: &str = "ubuntu-24.04";
/// The hourly schedule that revives a dispatcher nothing woke.
pub const REVIVER_CRON: &str = "23 * * * *";

/// The repository a generated file belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTarget {
    /// The workflow host (the project repository when it hosts the workflows).
    WorkflowHost,
    /// The project repository, when another repository hosts the workflows.
    ProjectRepository,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Relative to the root of the target repository.
    pub path: String,
    pub content: String,
    pub target: FileTarget,
}

/// What [`generate`] needs besides the plan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GenerateOptions {
    /// The commit of the definitions the plan was built from, written in every header.
    pub definitions_commit: String,
}

/// A name or value of the plan that cannot be written safely into a workflow file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerateError {
    /// A secret or token name that is not `[A-Za-z_][A-Za-z0-9_]*`.
    InvalidSecretName(String),
    /// A hosted kind name or the workflow host's owner or name that is not `[A-Za-z0-9._-]+`.
    InvalidName(String),
    /// A definitions commit that is not 40 hexadecimal digits.
    InvalidDefinitionsCommit(String),
    /// A secret or token named like a variable the generator sets itself ([`HOSTED_ENV_NAMES`],
    /// [`STEP_ENV_NAMES`]).
    ReservedSecretName(String),
    /// A plan string that holds `${{`, which GitHub would evaluate as an expression.
    Expression(String),
}

impl std::fmt::Display for GenerateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSecretName(name) => write!(
                f,
                "secret name {name:?} is not letters, digits and underscores, not starting with a digit"
            ),
            Self::InvalidName(name) => write!(
                f,
                "name {name:?} is not made of letters, digits, `.`, `_` and `-`"
            ),
            Self::InvalidDefinitionsCommit(commit) => {
                write!(
                    f,
                    "definitions commit {commit:?} is not 40 hexadecimal digits"
                )
            }
            Self::ReservedSecretName(name) => write!(
                f,
                "secret name {name:?} is a variable the generated workflows set themselves"
            ),
            Self::Expression(value) => write!(
                f,
                "{value:?} holds `${{{{`, which GitHub would evaluate as an expression"
            ),
        }
    }
}

impl std::error::Error for GenerateError {}

fn is_secret_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Refuses what would break out of the places the generator writes it unquoted: secret and token
/// names (YAML keys, `${{ secrets.X }}`, shell variables, `--git-credential`), hosted kind names
/// (file names), cache profiles and names (an unquoted cache key), `key_env` variables (shell
/// variables), the workflow host's owner and name (a URL) and the definitions commit. It also
/// refuses a secret named like a variable the generator sets itself, and `${{` in any plan string
/// written into a file, quoted or not.
fn validate(plan: &HostedPlan, options: &GenerateOptions) -> Result<(), GenerateError> {
    let commit = &options.definitions_commit;
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GenerateError::InvalidDefinitionsCommit(commit.clone()));
    }
    let tokens = &plan.tokens;
    let names = plan
        .secrets
        .iter()
        .map(|secret| secret.name.as_str())
        .chain(
            [
                &tokens.project,
                &tokens.project_repository,
                &tokens.actions,
                &tokens.wake,
                &tokens.agent,
            ]
            .into_iter()
            .filter_map(|name| name.as_deref()),
        );
    for name in names {
        if !is_secret_name(name) {
            return Err(GenerateError::InvalidSecretName(name.into()));
        }
        if HOSTED_ENV_NAMES.contains(&name) || STEP_ENV_NAMES.contains(&name) {
            return Err(GenerateError::ReservedSecretName(name.into()));
        }
    }
    for value in written_strings(plan) {
        refuse_expression(value)?;
    }
    for kind in &plan.kinds {
        if !is_plain_name(&kind.name) {
            return Err(GenerateError::InvalidName(kind.name.clone()));
        }
    }
    // The cache key is written unquoted.
    for cache in &plan.caches {
        for part in [&cache.profile, &cache.name] {
            if !is_plain_name(part) {
                return Err(GenerateError::InvalidName(part.clone()));
            }
        }
        // A shell variable, written unquoted.
        for variable in &cache.key_env {
            if !is_secret_name(variable) {
                return Err(GenerateError::InvalidName(variable.clone()));
            }
        }
    }
    for warm in &plan.warm {
        if !is_plain_name(&warm.profile) {
            return Err(GenerateError::InvalidName(warm.profile.clone()));
        }
    }
    if let Some((owner, name)) = wake_host(plan) {
        for part in [owner, name] {
            if !is_plain_name(part) {
                return Err(GenerateError::InvalidName(part.into()));
            }
        }
    }
    Ok(())
}

/// Refuses a value GitHub would read as an expression wherever it is written, quoted or not.
fn refuse_expression(value: &str) -> Result<(), GenerateError> {
    if value.contains("${{") {
        Err(GenerateError::Expression(value.into()))
    } else {
        Ok(())
    }
}

/// Every plan string the generator writes into a file.
fn written_strings(plan: &HostedPlan) -> impl Iterator<Item = &str> {
    let kinds = plan
        .kinds
        .iter()
        .flat_map(|kind| [kind.name.as_str(), kind.label.as_str()]);
    let caches = plan.caches.iter().flat_map(|cache| {
        [cache.profile.as_str(), cache.name.as_str()]
            .into_iter()
            .chain(cache.paths.iter().map(String::as_str))
            .chain(cache.key_files.iter().map(String::as_str))
            .chain(cache.key_env.iter().map(String::as_str))
    });
    let repositories = plan
        .repositories
        .iter()
        .map(|repository| repository.url.as_str());
    let branches = plan
        .push_branches
        .iter()
        .map(|watched| watched.branch.as_str());
    let warm = plan
        .warm
        .iter()
        .flat_map(|warm| [Some(warm.profile.as_str()), warm.label.as_deref()])
        .flatten();
    [plan.release_source.as_deref(), plan.release_pin.as_deref()]
        .into_iter()
        .flatten()
        .chain(kinds)
        .chain(warm)
        .chain(caches)
        .chain(repositories)
        .chain(branches)
}

/// The owner and name of the workflow host when another repository hosts the workflows.
fn wake_host(plan: &HostedPlan) -> Option<(&str, &str)> {
    match &plan.host {
        WorkflowHost::Repository(name) => plan
            .repositories
            .iter()
            .find(|repository| &repository.name == name)
            .and_then(|repository| owner_and_name(&repository.url)),
        WorkflowHost::ProjectRepository => None,
    }
}

/// Every workflow file of `plan`, or the reason the plan cannot be written safely (see
/// [`GenerateError`]). A plan with no hosted kind ([`HostedPlan::is_empty`]) gives only the
/// dispatcher, timer and verify files: no lane file and no wake file.
pub fn generate_checked(
    plan: &HostedPlan,
    options: &GenerateOptions,
) -> Result<Vec<GeneratedFile>, GenerateError> {
    validate(plan, options)?;
    Ok(render_files(plan, options))
}

/// [`generate_checked`], with no files at all when the plan is refused.
///
/// **An empty result means "refused", never "the plan needs no files".** A caller that syncs the
/// workflow directory to this list would delete every generated workflow on a refusal. Prefer
/// [`generate_checked`], which tells a refusal from a result; use this only where an empty list is
/// read as "write nothing". Nothing unvalidated is ever written.
pub fn generate(plan: &HostedPlan, options: &GenerateOptions) -> Vec<GeneratedFile> {
    generate_checked(plan, options).unwrap_or_default()
}

fn render_files(plan: &HostedPlan, options: &GenerateOptions) -> Vec<GeneratedFile> {
    let host = FileTarget::WorkflowHost;
    let mut out = vec![
        file(DISPATCH_FILE.into(), host, &dispatch_body(plan), options),
        file(TIMER_FILE.into(), host, &timer_body(plan), options),
        file(VERIFY_FILE.into(), host, &verify_body(plan), options),
    ];
    for kind in &plan.kinds {
        out.push(file(
            lane_file(&kind.name),
            host,
            &lane_body(plan, kind),
            options,
        ));
    }
    if plan.has_fan_file() {
        out.push(file(fan_file(), host, &fan_body(plan), options));
    }
    if !plan.warm.is_empty() {
        out.push(file(WARM_FILE.into(), host, &warm_body(plan), options));
    }
    if !plan.is_empty() && plan.host.is_separate() {
        out.push(file(
            WAKE_FILE.into(),
            FileTarget::ProjectRepository,
            &wake_body(plan),
            options,
        ));
    }
    out
}

/// The lane file of a hosted kind.
pub fn lane_file(kind: &str) -> String {
    format!("{WORKFLOWS_DIR}/bongos-lane-{kind}.yml")
}

/// The fan file, which runs the branch jobs of a fan-out spread over hosted jobs.
pub fn fan_file() -> String {
    format!("{WORKFLOWS_DIR}/{FAN_FILE}")
}

/// The project repository, by the URL its declared secret holds (never in the plan).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIdentity {
    pub url: String,
    pub owner: String,
    pub name: String,
}

impl ProjectIdentity {
    /// The owner and name are the URL's last two path segments, without `.git`; an scp-like
    /// `git@host:owner/name.git` works too. `None` when there are not two segments.
    pub fn from_url(url: &str) -> Option<Self> {
        let (owner, name) = owner_and_name(url)?;
        Some(Self {
            url: url.to_string(),
            owner: owner.to_string(),
            name: name.to_string(),
        })
    }
}

fn owner_and_name(url: &str) -> Option<(&str, &str)> {
    let path = url.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (rest, name) = path.rsplit_once('/')?;
    let owner = rest.rsplit(['/', ':']).next()?;
    (!owner.is_empty() && !name.is_empty()).then_some((owner, name))
}

/// Which part of the project repository a generated file names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryPart {
    /// The project repository's URL, or its `owner/name` slug.
    Url,
    Name,
}

/// A place a generated file names the project repository; the value itself is not repeated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateName {
    pub path: String,
    /// 1-based.
    pub line: usize,
    pub part: RepositoryPart,
}

/// Every line of a file bound for the workflow host that names the project repository's URL,
/// its `owner/name` slug or its name. A file bound for the project repository itself (the wake
/// file) is not checked.
///
/// Matching ignores ASCII case. The URL and the slug match anywhere, with or without `.git`, and
/// are reported as the `Url` part. The name matches only as a whole word, bounded by characters
/// other than letters, digits, `_` and `-`, so a short or common name (`app`) is not found inside
/// a longer word (`apply`). The owner alone is not matched: a public host's owner is public, so a
/// release source under the project repository's owner is fine.
pub fn private_names(
    files: &[GeneratedFile],
    plan: &HostedPlan,
    project: &ProjectIdentity,
) -> Vec<PrivateName> {
    let url = project.url.to_ascii_lowercase();
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url).to_string();
    let name = project.name.to_ascii_lowercase();
    let slug = format!("{}/{name}", project.owner.to_ascii_lowercase());
    let mut out = Vec::new();
    for file in files {
        if plan.host.is_separate() && file.target == FileTarget::ProjectRepository {
            continue;
        }
        for (index, line) in file.content.lines().enumerate() {
            let line = line.to_ascii_lowercase();
            for (part, found) in [
                (
                    RepositoryPart::Url,
                    (!url.is_empty() && line.contains(&url)) || line.contains(&slug),
                ),
                (RepositoryPart::Name, contains_word(&line, &name)),
            ] {
                if found {
                    out.push(PrivateName {
                        path: file.path.clone(),
                        line: index + 1,
                        part,
                    });
                }
            }
        }
    }
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn contains_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut from = 0;
    // Retry after a failed match: occurrences may overlap (`aa` in `aaa`).
    while let Some(found) = haystack[from..].find(word) {
        let start = from + found;
        let end = start + word.len();
        if (start == 0 || !is_word_byte(bytes[start - 1]))
            && (end == bytes.len() || !is_word_byte(bytes[end]))
        {
            return true;
        }
        from = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// A `push` trigger for the given branches (none: every branch) and paths, as written under `on:`.
/// The dispatcher uses it for the project repository's definitions; a declared repository's branch
/// that a push trigger names will use it too.
pub fn render_push_trigger(branches: &[&str], paths: &[&str]) -> String {
    let mut out = String::from("  push:\n");
    for (key, values) in [("branches", branches), ("paths", paths)] {
        if values.is_empty() {
            continue;
        }
        let _ = writeln!(out, "    {key}:");
        for value in values {
            let _ = writeln!(out, "      - {}", quoted(value));
        }
    }
    out
}

#[cfg(test)]
#[path = "generate_tests.rs"]
mod tests;
