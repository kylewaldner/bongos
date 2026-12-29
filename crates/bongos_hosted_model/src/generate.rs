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
//! The files never trigger on `pull_request`, `pull_request_target` or `workflow_run`, never upload
//! an artifact, set minimal `permissions`, pin every action to a commit
//! ([`crate::actions`]), never interpolate an input into a script (inputs reach scripts through
//! `env`), and never put a credential in a URL: the project repository is cloned with the headless
//! binary as git's credential helper. The binary, the clone and the data directory live under
//! [`HOSTED_ROOT`], outside the workspace and `$HOME`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use crate::FanCache;
use crate::actions::{CACHE_RESTORE, CACHE_SAVE};
use crate::fan::FAN_FILE;
use crate::note::{RUN_ATTEMPT_ENV, RUN_ID_ENV, RUN_URL_ENV};
use crate::plan::{
    HostedPlan, PlanCache, PlanKind, PlanRepository, PlanWarm, SecretRole, WorkflowHost,
};
use crate::requirements::TIMER_ENVIRONMENT;

/// The version of this generator, written in every header.
pub const GENERATOR_VERSION: u32 = 1;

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

/// Everything a job writes lives under this directory, outside the workspace and `$HOME`.
pub const HOSTED_ROOT: &str = "/tmp/bongos-hosted";
pub const APP_DIR: &str = "/tmp/bongos-hosted/headless";
pub const PROJECT_DIR: &str = "/tmp/bongos-hosted/project";
pub const DATA_DIR: &str = "/tmp/bongos-hosted/data";
pub const HEADLESS: &str = "/tmp/bongos-hosted/headless/bin/bongos-headless";
/// The platform of the release archive (`bongos-headless-<version>-<platform>.tar.gz`).
pub const ARCHIVE_PLATFORM: &str = "linux-x86_64";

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

fn file(path: String, target: FileTarget, body: &str, options: &GenerateOptions) -> GeneratedFile {
    let content = format!(
        "# Generated by bongos (workflow generator {GENERATOR_VERSION}) from definitions commit {}.\n\
         # Do not edit: bongos regenerates this file, and refuses one whose body was edited.\n\
         {HASH_MARKER}{}\n{body}",
        options.definitions_commit,
        sha256_hex(body)
    );
    GeneratedFile {
        path,
        content,
        target,
    }
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The SHA-256 (hex) of a whole file as read, header and body: it changes with any edit, even one
/// that leaves the header line as it was.
pub fn content_hash(content: &str) -> String {
    sha256_hex(content)
}

/// The hash the header records, when the file has a header line with a 64-hex hash.
pub fn header_hash(content: &str) -> Option<&str> {
    header_split(content).map(|(hash, _)| hash)
}

/// The hash of the header and the body after its line.
fn header_split(content: &str) -> Option<(&str, &str)> {
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if !line.starts_with('#') {
            return None;
        }
        offset += line.len();
        if let Some(rest) = line.strip_prefix(HASH_MARKER) {
            let hash = rest.trim_end();
            let valid =
                hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            return valid.then(|| (hash, &content[offset..]));
        }
    }
    None
}

/// Whether a file is not as generated: its body no longer matches the header's hash, or it has no
/// such header.
pub fn is_edited(content: &str) -> bool {
    match header_split(content) {
        Some((hash, body)) => sha256_hex(body) != hash,
        None => true,
    }
}

/// The [`SAFETY_STEPS`] missing from a lane file: the steps of the [`LANE_JOB`] job (list items
/// under its own `steps:` key, directly beneath the job) with no direct `id:` key of that name, and
/// a [`FINISH_STEP`] without `if: always()`. Steps are read by indentation, so an `id:` line inside
/// a nested mapping, another job's steps, and anything inside a block scalar (`run: |`, `key: >`)
/// do not count; comments are skipped.
pub fn safety_steps(content: &str) -> Vec<&'static str> {
    missing_steps(content, LANE_JOB, &SAFETY_STEPS)
}

/// The [`FAN_SAFETY_STEPS`] missing from the fan file: the [`FAN_JOB`] job's steps with no direct
/// `id:` key of that name, read as [`safety_steps`] reads a lane file.
pub fn fan_safety_steps(content: &str) -> Vec<&'static str> {
    missing_steps(content, FAN_JOB, &FAN_SAFETY_STEPS)
}

/// The [`WARM_SAFETY_STEPS`] missing from the warm job of any of `profiles` in the warm file,
/// read as [`safety_steps`] reads a lane file.
pub fn warm_safety_steps(content: &str, profiles: &[&str]) -> Vec<&'static str> {
    let mut missing: Vec<&'static str> = Vec::new();
    for profile in profiles {
        for step in missing_steps(content, &warm_job_key(profile), &WARM_SAFETY_STEPS) {
            if !missing.contains(&step) {
                missing.push(step);
            }
        }
    }
    missing
}

/// The `wanted` steps missing from the job `job_name` (see [`safety_steps`]).
fn missing_steps(
    content: &str,
    job_name: &str,
    wanted_steps: &[&'static str],
) -> Vec<&'static str> {
    fn uncomment(value: &str) -> &str {
        value.split(" #").next().unwrap_or(value).trim()
    }
    fn unquote(value: &str) -> &str {
        uncomment(value).trim_matches(|c| c == '\'' || c == '"')
    }
    /// The key of a `key:` line with nothing after the colon.
    fn bare_key(line: &str) -> Option<&str> {
        uncomment(line).strip_suffix(':').map(unquote)
    }
    /// Whether the value of a `key: value` line opens a block scalar.
    fn opens_block(text: &str) -> bool {
        text.split_once(": ").is_some_and(|(_, value)| {
            let value = uncomment(value);
            value
                .strip_prefix(['|', '>'])
                .is_some_and(|rest| rest.bytes().all(|b| matches!(b, b'-' | b'+' | b'0'..=b'9')))
        })
    }
    // (id, if) of every step.
    let mut steps: Vec<(Option<&str>, Option<&str>)> = Vec::new();
    // Lines deeper than this column are a block scalar's content.
    let mut block: Option<usize> = None;
    let mut in_jobs = false;
    let mut job_indent: Option<usize> = None;
    let mut in_lane = false;
    // The indent of the lane job's own keys.
    let mut child_indent: Option<usize> = None;
    let mut in_steps = false;
    let mut steps_done = false;
    let mut item_indent: Option<usize> = None;
    for raw in content.lines() {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let indent = raw.len() - line.len();
        if let Some(column) = block {
            if indent > column {
                continue;
            }
            block = None;
        }
        // The key after any `- ` item markers, and its column.
        let mut text = line;
        while let Some(rest) = text.strip_prefix("- ") {
            text = rest.trim_start();
        }
        if opens_block(text) {
            block = Some(raw.len() - text.len());
        }
        if indent == 0 {
            in_jobs = bare_key(line) == Some("jobs");
            job_indent = None;
            // Only the first lane job counts.
            steps_done |= in_lane;
            in_lane = false;
            in_steps = false;
            continue;
        }
        if !in_jobs {
            continue;
        }
        let job_at = *job_indent.get_or_insert(indent);
        if indent <= job_at {
            steps_done |= in_lane;
            in_lane = bare_key(line) == Some(job_name);
            child_indent = None;
            in_steps = false;
            continue;
        }
        if !in_lane || steps_done {
            continue;
        }
        let child_at = *child_indent.get_or_insert(indent);
        if !in_steps {
            in_steps = indent == child_at && bare_key(line) == Some("steps");
            continue;
        }
        let item = line.starts_with("- ");
        match item_indent {
            None if item && indent >= child_at => item_indent = Some(indent),
            None if indent <= child_at => {
                // The list ended empty.
                in_steps = false;
                steps_done = true;
                continue;
            }
            None => continue,
            Some(at) if indent < at || (indent == at && !item) => {
                // The list ended.
                in_steps = false;
                steps_done = true;
                continue;
            }
            Some(_) => {}
        }
        let at = item_indent.unwrap_or(indent);
        let key_line = if indent == at && item {
            steps.push((None, None));
            line[2..].trim_start()
        } else if indent == at + 2 {
            line
        } else {
            continue;
        };
        if let Some(step) = steps.last_mut() {
            if let Some(value) = key_line.strip_prefix("id:") {
                step.0 = Some(unquote(value));
            } else if let Some(value) = key_line.strip_prefix("if:") {
                step.1 = Some(unquote(value));
            }
        }
    }
    wanted_steps
        .iter()
        .copied()
        .filter(
            |wanted| match steps.iter().find(|(id, _)| id == &Some(*wanted)) {
                None => true,
                Some((_, condition)) => {
                    *wanted == FINISH_STEP
                        && !matches!(condition, Some("always()" | "${{ always() }}"))
                }
            },
        )
        .collect()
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

// ---- rendering helpers ----

/// A YAML scalar: plain when it is safe, else single-quoted.
fn scalar(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.starts_with(['-', '.'])
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'));
    if plain {
        value.to_string()
    } else {
        quoted(value)
    }
}

/// A single-quoted YAML scalar.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A single-quoted shell word.
fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn secret(name: &str) -> String {
    format!("${{{{ secrets.{name} }}}}")
}

#[derive(Default)]
struct Step {
    name: String,
    id: Option<String>,
    condition: Option<String>,
    /// Written as `continue-on-error: true` when set.
    continue_on_error: bool,
    timeout_minutes: Option<u32>,
    uses: Option<String>,
    env: Vec<(String, String)>,
    with: Vec<(String, String)>,
    run: Option<String>,
}

impl Step {
    fn run(name: &str, script: String) -> Self {
        Self {
            name: name.into(),
            run: Some(script),
            ..Self::default()
        }
    }

    fn id(mut self, id: &str) -> Self {
        self.id = Some(id.into());
        self
    }

    fn condition(mut self, condition: &str) -> Self {
        self.condition = Some(condition.into());
        self
    }

    fn env(mut self, name: &str, value: String) -> Self {
        self.env.push((name.into(), value));
        self
    }

    fn render(&self, out: &mut String) {
        let _ = writeln!(out, "      - name: {}", scalar(&self.name));
        if let Some(id) = &self.id {
            let _ = writeln!(out, "        id: {id}");
        }
        if let Some(condition) = &self.condition {
            let _ = writeln!(out, "        if: {condition}");
        }
        if self.continue_on_error {
            out.push_str("        continue-on-error: true\n");
        }
        if let Some(minutes) = self.timeout_minutes {
            let _ = writeln!(out, "        timeout-minutes: {minutes}");
        }
        if let Some(uses) = &self.uses {
            let _ = writeln!(out, "        uses: {uses}");
        }
        for (key, entries) in [("env", &self.env), ("with", &self.with)] {
            if entries.is_empty() {
                continue;
            }
            let _ = writeln!(out, "        {key}:");
            for (name, value) in entries {
                if value.contains('\n') {
                    let _ = writeln!(out, "          {name}: |");
                    for line in value.lines() {
                        let _ = writeln!(out, "            {line}");
                    }
                } else {
                    let _ = writeln!(out, "          {name}: {value}");
                }
            }
        }
        if let Some(script) = &self.run {
            let _ = writeln!(out, "        run: |");
            for line in script.lines() {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    let _ = writeln!(out, "          {line}");
                }
            }
        }
    }
}

#[derive(Default)]
struct Job {
    name: &'static str,
    /// The job's key when it is not `name`.
    key: Option<String>,
    /// The job's own `concurrency:` block, as written beneath it.
    concurrency: Option<String>,
    /// The job's `name:`, the name its runs show.
    title: Option<String>,
    condition: Option<String>,
    runs_on: String,
    /// The job's `strategy:` block, as written beneath it.
    strategy: Option<String>,
    environment: Option<&'static str>,
    timeout_minutes: Option<u32>,
    env: Vec<(String, String)>,
    steps: Vec<Step>,
}

impl Job {
    fn render(&self, out: &mut String) {
        out.push_str("jobs:\n");
        self.render_job(out);
    }

    /// The job under a `jobs:` key written by the caller.
    fn render_job(&self, out: &mut String) {
        match &self.key {
            Some(key) => {
                let _ = writeln!(out, "  {key}:");
            }
            None => {
                let _ = writeln!(out, "  {}:", self.name);
            }
        }
        if let Some(title) = &self.title {
            let _ = writeln!(out, "    name: {}", scalar(title));
        }
        if let Some(condition) = &self.condition {
            let _ = writeln!(out, "    if: {condition}");
        }
        let _ = writeln!(out, "    runs-on: {}", scalar(&self.runs_on));
        if let Some(concurrency) = &self.concurrency {
            out.push_str("    concurrency:\n");
            out.push_str(concurrency);
        }
        if let Some(strategy) = &self.strategy {
            out.push_str("    strategy:\n");
            out.push_str(strategy);
        }
        if let Some(environment) = self.environment {
            let _ = writeln!(out, "    environment: {environment}");
        }
        if let Some(minutes) = self.timeout_minutes {
            let _ = writeln!(out, "    timeout-minutes: {minutes}");
        }
        if !self.env.is_empty() {
            out.push_str("    env:\n");
            for (name, value) in &self.env {
                let _ = writeln!(out, "      {name}: {value}");
            }
        }
        out.push_str("    steps:\n");
        for step in &self.steps {
            step.render(out);
        }
    }
}

/// `permissions` holding only what `tokens.actions` needs: `actions: write` when the engine uses
/// the job's own token for the Actions API, else nothing (every other credential is a secret).
fn permissions(plan: &HostedPlan) -> &'static str {
    if plan.tokens.actions_uses_job_token() {
        "permissions:\n  actions: write\n"
    } else {
        "permissions: {}\n"
    }
}

const DEFAULTS: &str = "defaults:\n  run:\n    shell: bash\n";

fn concurrency(group: &str) -> String {
    format!("concurrency:\n  group: {group}\n  cancel-in-progress: false\n")
}

/// The runner of the dispatcher, timer and verify jobs: the trigger kind's label, else the first
/// hosted kind's, else [`CONTROL_LABEL`].
fn control_label(plan: &HostedPlan) -> String {
    plan.trigger_kind
        .as_deref()
        .and_then(|name| plan.kinds.iter().find(|kind| kind.name == name))
        .or_else(|| plan.kinds.first())
        .map_or_else(|| CONTROL_LABEL.to_string(), |kind| kind.label.clone())
}

/// The credential of the Actions API: the job's own token or the declared secret.
fn actions_credential(plan: &HostedPlan) -> Option<String> {
    if plan.tokens.actions_uses_job_token() {
        Some("${{ github.token }}".into())
    } else {
        plan.tokens.actions.as_deref().map(secret)
    }
}

fn run_env() -> Vec<(String, String)> {
    vec![
        (RUN_ID_ENV.into(), "${{ github.run_id }}".into()),
        (RUN_ATTEMPT_ENV.into(), "${{ github.run_attempt }}".into()),
        (
            RUN_URL_ENV.into(),
            "${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}/attempts/${{ github.run_attempt }}".into(),
        ),
    ]
}

fn secret_env<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    names
        .into_iter()
        .map(|name| (name.to_string(), secret(name)))
        .collect()
}

/// Masks the project repository's URL, owner and name, read from the declared secret, so no log
/// line shows them. Nothing when the plan declares no such secret.
fn mask_step(plan: &HostedPlan) -> Option<Step> {
    let name = plan.tokens.project_repository.as_deref()?;
    let script = format!(
        r#"url="${{{name}:?the secret {name} is empty}}"
path="${{url%/}}"
path="${{path%.git}}"
name="${{path##*/}}"
rest="${{path%/*}}"
owner="${{rest##*/}}"
owner="${{owner##*:}}"
echo "::add-mask::$url"
echo "::add-mask::$owner"
echo "::add-mask::$name"
"#
    );
    Some(Step::run("Mask the project repository", script))
}

/// Installs the headless binary under [`APP_DIR`]: the contract of `install-headless`, inlined.
/// It fetches `SHA256SUMS` and `bongos-headless-<version>-linux-x86_64.tar.gz` from the release
/// source (the release pin, else the newest version `SHA256SUMS` lists), checks the archive
/// against its one line there and only then unpacks it.
fn install_step(plan: &HostedPlan) -> Step {
    let Some(source) = plan.release_source.as_deref() else {
        return Step::run(
            "Install bongos-headless",
            "echo \"::error::release_source is not set in github.toml\"\nexit 1\n".into(),
        );
    };
    let source = source.trim_end_matches('/');
    let version = plan.release_pin.as_deref().unwrap_or("");
    let platform = ARCHIVE_PLATFORM;
    let script = format!(
        r#"source={source}
version={version}
dest={dest}
download="$(mktemp -d)"
fetch() {{
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --output "$download/$1" "$source/$1"
}}
fetch SHA256SUMS
if [ -z "$version" ]; then
  version="$(awk '{{ name = $2; sub(/^\*/, "", name) }} name ~ /^bongos-headless-[0-9]+\.[0-9]+\.[0-9]+-{platform}\.tar\.gz$/ {{ sub(/^bongos-headless-/, "", name); sub(/-{platform}\.tar\.gz$/, "", name); print name }}' "$download/SHA256SUMS" | sort -V | tail -n 1)"
fi
if [ -z "$version" ]; then
  echo "::error::SHA256SUMS lists no bongos-headless release"
  exit 1
fi
archive="bongos-headless-$version-{platform}.tar.gz"
awk -v archive="$archive" 'length($1) == 64 && ($2 == archive || $2 == "*" archive)' \
  "$download/SHA256SUMS" > "$download/expected"
if [ "$(wc -l < "$download/expected")" -ne 1 ]; then
  echo "::error::SHA256SUMS needs exactly one line for $archive"
  exit 1
fi
fetch "$archive"
(cd "$download" && sha256sum --check --strict expected)
rm -rf "$dest"
mkdir -p "$dest"
tar -xzf "$download/$archive" -C "$dest" --strip-components=1
"$dest/bin/bongos-headless" --version
rm -rf "$download"
"#,
        source = shell(source),
        version = shell(version),
        dest = shell(APP_DIR),
    );
    Step::run("Install bongos-headless", script)
}

/// Clones the project repository to [`PROJECT_DIR`], with the headless binary as git's credential
/// helper for the project token, so no token is ever part of a URL.
fn clone_step(plan: &HostedPlan) -> Step {
    let source = match (&plan.tokens.project_repository, &plan.host) {
        (Some(name), _) => format!("\"${name}\""),
        (None, WorkflowHost::ProjectRepository) => {
            "\"$GITHUB_SERVER_URL/$GITHUB_REPOSITORY.git\"".into()
        }
        (None, WorkflowHost::Repository(_)) => {
            return Step::run(
                "Clone the project repository",
                "echo \"::error::tokens.project_repository is not set in github.toml\"\nexit 1\n"
                    .into(),
            );
        }
    };
    let helper = match &plan.tokens.project {
        Some(token) => format!(
            " -c credential.helper= -c \"credential.helper=!{} --git-credential {token}\"",
            shell(HEADLESS)
        ),
        None => String::new(),
    };
    let script = format!(
        "rm -rf {dir}\ngit clone{helper} --quiet -- {source} {dir}\n",
        dir = shell(PROJECT_DIR)
    );
    Step::run("Clone the project repository", script)
}

fn header(name: &str) -> String {
    format!("name: {}\n", scalar(name))
}

// ---- the files ----

fn dispatch_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos dispatch");
    out.push_str("on:\n  workflow_dispatch:\n  repository_dispatch:\n    types:\n");
    let _ = writeln!(out, "      - {DISPATCH_EVENT}");
    let _ = write!(out, "  schedule:\n    - cron: {}\n", quoted(REVIVER_CRON));
    let pushes = !plan.host.is_separate();
    if pushes {
        out.push_str(&render_push_trigger(&[], &[DEFINITIONS_PATHS]));
    } else {
        // A `push` trigger of the repository that hosts the workflows: a push to its branch wakes
        // the dispatcher, whose sweep asks the remote for the tip.
        let watched = plan.host_push_branches();
        if !watched.is_empty() {
            out.push_str(&render_push_trigger(&watched, &[]));
        }
    }
    out.push_str(permissions(plan));
    out.push_str(&concurrency(DISPATCH_EVENT));
    out.push_str(DEFAULTS);

    // One key per name: the project and Actions tokens may share a secret. With the fan file, the
    // code repositories' tokens too: the pass deletes the refs of finished fans. With alerts on,
    // the alert token: the pass opens and updates the alert issues.
    let fans = plan.caps.fan_out > 0;
    // With a warm run, the tokens of the warm repositories too: the dispatcher reads their trees.
    let warm_tokens: BTreeSet<&str> = plan
        .warm
        .iter()
        .filter_map(|warm| {
            plan.repositories
                .iter()
                .find(|repository| repository.name == warm.repository)
        })
        .map(|repository| repository.token.as_str())
        .collect();
    let names: BTreeSet<&str> = plan
        .secrets
        .iter()
        .filter(|secret| {
            matches!(
                secret.role,
                SecretRole::ProjectToken
                    | SecretRole::ProjectRepository
                    | SecretRole::Actions
                    | SecretRole::AlertToken
            ) || (secret.role == SecretRole::RepositoryToken
                && (fans || warm_tokens.contains(secret.name.as_str())))
        })
        .map(|secret| secret.name.as_str())
        .collect();
    let mut env = secret_env(names);
    env.push((ENGINE_ID_ENV.into(), DISPATCHER_ENGINE.into()));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "dispatcher".into()));
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    steps.push(install_step(plan));
    steps.push(clone_step(plan));
    let mut dispatch = Step::run(
        "Dispatch",
        format!(
            "{} github dispatch --project {}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR)
        ),
    )
    .id("bongos-dispatch");
    if plan.tokens.actions_uses_job_token() {
        dispatch = dispatch.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    steps.push(dispatch);

    Job {
        name: "dispatch",
        // A push wakes the dispatcher only on the default branch.
        condition: pushes.then(|| {
            "github.event_name != 'push' || github.ref == format('refs/heads/{0}', github.event.repository.default_branch)".into()
        }),
        runs_on: control_label(plan),
        environment: None,
        timeout_minutes: Some(plan.timing.provider_job_limit_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

fn timer_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos timer");
    out.push_str("on:\n  workflow_dispatch:\n");
    out.push_str(permissions(plan));
    out.push_str(&concurrency(TIMER_ENVIRONMENT));
    out.push_str(DEFAULTS);
    let _ = writeln!(
        out,
        "# The wait timer of environment {TIMER_ENVIRONMENT} ({} minutes) spaces the ticks; after it, \
         this job starts the dispatcher and does nothing else.",
        plan.timing.timer_minutes
    );
    let dispatch_name = DISPATCH_FILE.rsplit('/').next().unwrap_or(DISPATCH_FILE);
    let script = format!(
        r#"curl --fail --silent --show-error --proto '=https' -X POST \
  -H "Authorization: Bearer ${ACTIONS_API_ENV}" \
  -H "Accept: application/vnd.github+json" \
  "$GITHUB_API_URL/repos/$GITHUB_REPOSITORY/actions/workflows/{dispatch_name}/dispatches" \
  -d "{{\"ref\":\"${DEFAULT_BRANCH_ENV}\"}}"
"#
    );
    let mut step = Step::run("Start the dispatcher", script);
    if let Some(credential) = actions_credential(plan) {
        step = step.env(ACTIONS_API_ENV, credential);
    }
    step = step.env(
        DEFAULT_BRANCH_ENV,
        "${{ github.event.repository.default_branch }}".into(),
    );
    Job {
        name: "timer",
        condition: None,
        runs_on: control_label(plan),
        environment: Some(TIMER_ENVIRONMENT),
        timeout_minutes: Some(5),
        env: Vec::new(),
        steps: vec![step],
        ..Job::default()
    }
    .render(&mut out);
    out
}

fn verify_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos verify");
    out.push_str("run-name: bongos verify ${{ inputs.nonce }}\n");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      nonce:\n        description: The nonce of the verify run\n        required: true\n        type: string\n",
    );
    out.push_str(permissions(plan));
    out.push_str(DEFAULTS);
    let mut env = secret_env(plan.lane_env_names());
    env.push((ENGINE_ID_ENV.into(), VERIFY_ENGINE.into()));
    env.push((RUNNER_LABEL_ENV.into(), scalar(&control_label(plan))));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "verify".into()));
    env.extend(run_env());
    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    steps.push(install_step(plan));
    steps.push(clone_step(plan));
    let mut verify = Step::run(
        "Verify",
        format!(
            "{} github verify-job --project {} --nonce \"${NONCE_ENV}\"\n",
            shell(HEADLESS),
            shell(PROJECT_DIR)
        ),
    )
    .id("bongos-verify")
    .env(NONCE_ENV, "${{ inputs.nonce }}".into());
    if plan.tokens.actions_uses_job_token() {
        verify = verify.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    steps.push(verify);
    Job {
        name: "verify",
        condition: None,
        runs_on: control_label(plan),
        environment: None,
        timeout_minutes: Some(15),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

fn cache_prefix(cache: &PlanCache) -> String {
    format!(
        "bongos-{}-{}-${{{{ runner.os }}}}-",
        cache.profile, cache.name
    )
}

fn cache_paths(paths: &[String]) -> String {
    let mut out = String::new();
    for path in paths {
        let _ = writeln!(out, "{}", path.replace("{home}", "~"));
    }
    out
}

/// The folder of the runner's home that holds the clones of the code repositories: `github warm`
/// clones the warm repository there (its state directory's `repositories`, the default state
/// directory of a runner with no `XDG_STATE_HOME`), and the warm build runs in that clone.
pub const CLONES_DIR: &str = "{home}/.local/state/bongos/repositories";

/// The paths of a keyed cache as its restore and save steps give them: a relative path is under
/// the warm repository's clone ([`CLONES_DIR`]), where the warm build that writes it runs, not
/// under the job's workspace. The warm, lane and fan files give the same paths, so an entry the
/// warm job saves is one a lane restores; a lane restores only a cache whose paths are all
/// outside the clone ([`lane_restores`]). With no warm repository the paths are as written.
pub fn keyed_paths(plan: &HostedPlan, cache: &PlanCache) -> Vec<String> {
    let Some(repository) = warm_repository(plan, &cache.profile) else {
        return cache.paths.clone();
    };
    let root = format!("{CLONES_DIR}/{}", repository.name);
    cache
        .paths
        .iter()
        .map(|path| in_clone(&root, path))
        .collect()
}

/// Whether a lane or fan file restores keyed `cache`. With the warm setup kept (`warm_setup`) it
/// always does: a `github cache-place` step comes first and makes the folders of a clone-relative
/// path, and `github job` and `github branch` keep those paths when they prepare the clone
/// (`clone_keep`). Without it, only when none of its paths is under the warm repository's clone:
/// preparing removes a folder that is not a git clone, so a relative path restored there would be
/// downloaded and thrown away. Such a cache is then restored and saved by the warm job only, and
/// is left out of the lane and fan files whole: an entry's version is all its paths.
fn lane_restores(plan: &HostedPlan, cache: &PlanCache) -> bool {
    plan.warm_setup || !clone_relative(plan, cache)
}

/// Whether some path of keyed `cache` is under the warm repository's clone. With the warm setup
/// kept, a lane or fan file restores such a cache too, after a `github cache-place` step makes its
/// folders (the clone may be missing, and the restore then needs them to exist).
fn clone_relative(plan: &HostedPlan, cache: &PlanCache) -> bool {
    keyed_paths(plan, cache) != cache.paths
}

/// `path` under `root` when it is relative (an exclusion `!path` too); an absolute path, or one
/// under the home (`~`, `{home}`), as written.
fn in_clone(root: &str, path: &str) -> String {
    let trimmed = path.trim();
    let (exclude, rest) = match trimmed.strip_prefix('!') {
        Some(rest) => ("!", rest),
        None => ("", trimmed),
    };
    if rest.is_empty() || rest.starts_with(['/', '~']) || rest.starts_with("{home}") {
        return path.to_string();
    }
    let rest = rest.strip_prefix("./").unwrap_or(rest);
    format!("{exclude}{root}/{rest}")
}

// ---- keyed caches ----
//
// A keyed cache (`PlanCache::keyed`) is restored under the key `github cache-key --profile <p>`
// computes from the warm repository's tree, so its steps run after the install and clone steps.
// The design, kept as simple as the outputs allow:
//
// - One "Cache keys" step per profile with a keyed cache in the file, in the order the profiles'
//   first keyed caches appear: the first is `bongos-cache-keys`, later ones `bongos-cache-keys-2`,
//   `-3` and so on. The word writes `key-<n>` and `restore-<n>` for every keyed cache of the
//   profile, `n` its index among the profile's keyed caches in plan order (not among the file's),
//   so each restore reads `n` from the whole plan and the outputs line up whichever of them the
//   file restores. The step's `env` holds the warm repository's token and nothing else.
// - Each keyed cache then gets its restore, clean and log steps ([`keyed_restore_steps`]); the
//   restore ids are `bongos-cache-restore-<k>`, `k` counting the file's keyed caches from 1.
// - Every step may fail without failing the job: a missing key or a failed restore builds cold.
//   A keyed cache is never saved from a lane or fan file, and one with a path under the warm
//   repository's clone is not restored there either ([`lane_restores`]).

/// The id of the cache-key step of the `group`-th profile (from 0) of a file.
fn cache_keys_id(group: usize) -> String {
    if group == 0 {
        "bongos-cache-keys".into()
    } else {
        format!("bongos-cache-keys-{}", group + 1)
    }
}

/// The `n` of the `key-<n>`/`restore-<n>` outputs of a keyed cache: its index among its
/// profile's keyed caches, in plan order.
fn keyed_index(plan: &HostedPlan, cache: &PlanCache) -> usize {
    plan.caches
        .iter()
        .filter(|other| other.profile == cache.profile && other.keyed.is_some())
        .position(|other| other.name == cache.name)
        .unwrap_or_default()
}

/// The token name of the repository whose tree keys `profile`'s caches: its warm run's
/// repository, else the only declared repository. `None` when there is none, and the word then
/// writes empty keys.
fn warm_token<'a>(plan: &'a HostedPlan, profile: &str) -> Option<&'a str> {
    warm_repository(plan, profile).map(|repository| repository.token.as_str())
}

/// The repository whose tree keys `profile`'s caches: its warm run's repository, else the only
/// declared repository.
pub(crate) fn warm_repository<'a>(
    plan: &'a HostedPlan,
    profile: &str,
) -> Option<&'a PlanRepository> {
    match plan.warm.iter().find(|warm| warm.profile == profile) {
        Some(warm) => plan
            .repositories
            .iter()
            .find(|repository| repository.name == warm.repository),
        None => match plan.repositories.as_slice() {
            [only] => Some(only),
            _ => None,
        },
    }
}

/// An `if:` value: plain when it is safe, else single-quoted.
fn condition_scalar(expression: &str) -> String {
    let plain = expression
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" ._-'=|/()!&".contains(&b));
    if plain {
        expression.to_string()
    } else {
        quoted(expression)
    }
}

/// `condition`, and `extra` too when given.
fn and_condition(extra: Option<&str>, condition: &str) -> String {
    match extra {
        Some(extra) => condition_scalar(&format!("({extra}) && ({condition})")),
        None => condition_scalar(condition),
    }
}

/// A cache path as a shell word: `{home}` (or a leading `~`) is `"$HOME"`, the rest single-quoted.
/// `None` for a path that is empty or would remove the home directory or the root.
fn shell_path(path: &str) -> Option<String> {
    let path = path.trim();
    let path = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{{home}}{rest}"),
        _ => path.to_string(),
    };
    let bare = path.replace("{home}", "");
    if bare.trim_matches('/').is_empty() {
        return None;
    }
    // A glob, an exclusion or a parent folder is never removed.
    if bare.contains(['*', '?', '[', ']', '{', '}', '!'])
        || bare.split('/').any(|part| part == "..")
    {
        return None;
    }
    let word: String = path
        .split("{home}")
        .map(|part| {
            if part.is_empty() {
                String::new()
            } else {
                shell(part)
            }
        })
        .collect::<Vec<_>>()
        .join("\"$HOME\"");
    Some(word)
}

/// Whether cache `path` is written as an absolute path (not `{home}`, `~`, relative or an
/// exclusion): one that may lie under `RUNNER_TEMP` or a write root, which `cache-place` claims.
fn is_outside_home(path: &str) -> bool {
    path.trim().starts_with('/')
}

/// The shell function a clean step with the cache limits on defines: `bongos_under_home <path>`
/// holds when `<path>` is under `HOME` or `RUNNER_WORKSPACE` and not under `RUNNER_TEMP`, the
/// roots `cache-place` never marks, so such a path is removed as before, without the marker. A
/// variable that is empty, `/` or not absolute matches nothing (it is never the pattern `/*`),
/// and only a path strictly below a root matches (not the root itself, nor `root/`).
const UNDER_HOME_FUNCTION: &str = r#"bongos_under_home() {
  case "${RUNNER_TEMP:-}" in /?*) case "$1" in "$RUNNER_TEMP"/*) return 1;; esac;; esac
  for bongos_root in "${HOME:-}" "${RUNNER_WORKSPACE:-}"; do
    bongos_root="${bongos_root%/}"
    case "$bongos_root" in /?*) case "$1" in "$bongos_root"/?*) return 0;; esac;; esac
  done
  return 1
}
"#;

/// An absolute cache path without repeated `/`, `.` components or a trailing `/`, so a path such
/// as `/home/runner/.` is the folder `/home/runner` in the clean step.
fn normalize_absolute(path: &str) -> String {
    let parts: Vec<&str> = path
        .trim()
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    format!("/{}", parts.join("/"))
}

/// Whether `cache` needs a `github cache-place` step before its restore to claim its paths: the
/// cache limits are on and it has an absolute path.
fn claims_paths(plan: &HostedPlan, cache: &PlanCache) -> bool {
    plan.cache_limits && cache.paths.iter().any(|path| is_outside_home(path))
}

/// The step that computes the keys of `profile`'s keyed caches.
fn cache_keys_step(plan: &HostedPlan, profile: &str, id: &str, condition: Option<&str>) -> Step {
    let mut step = Step::run(
        &format!("Cache keys {profile}"),
        format!(
            "{} github cache-key --project {} --profile {}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(profile)
        ),
    )
    .id(id);
    step.condition = condition.map(condition_scalar);
    step.continue_on_error = true;
    if let Some(token) = warm_token(plan, profile) {
        step = step.env(token, secret(token));
    }
    step
}

/// The step that makes the folders of keyed cache number `n` of its profile before its restore;
/// it writes output `placed=true` only when every path was placed. It may fail without failing
/// the job.
fn cache_place_step(cache: &PlanCache, n: usize, id: &str, condition: Option<&str>) -> Step {
    let mut step = Step::run(
        &format!("Place cache {}/{}", cache.profile, cache.name),
        format!(
            "{} github cache-place --project {} --profile {} --index {n}\n",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(&cache.profile)
        ),
    )
    .id(id);
    step.condition = condition.map(condition_scalar);
    step.continue_on_error = true;
    step
}

/// The restore, clean and log steps of a keyed cache whose key is output `key-<n>` of step
/// `key_step_id`: the restore (id `restore_id`) runs only with a key and may fail or time out
/// after `restore_minutes`; a failed restore removes what it left; a run with no key or no match
/// says it builds cold. `extra_condition`, an expression, holds for every step when given.
/// `paths` are the cache's paths as [`keyed_paths`] gives them. With `place_id`, the id of a
/// `github cache-place` step that runs before, the restore runs only when it wrote `placed=true`.
/// With `marked_only` (the cache limits on), the clean step removes an absolute path (one that
/// may lie under `RUNNER_TEMP` or a write root) only when, at run time, it is under the home or
/// the workspace and not the temporary folder ([`UNDER_HOME_FUNCTION`]), or it holds the marker
/// `cache-place` claims it with ([`CACHE_MARKER`](crate::cache_paths::CACHE_MARKER)).
#[allow(clippy::too_many_arguments)]
fn keyed_restore_steps(
    cache: &PlanCache,
    paths: &[String],
    n: usize,
    restore_minutes: u32,
    key_step_id: &str,
    restore_id: &str,
    extra_condition: Option<&str>,
    place_id: Option<&str>,
    marked_only: bool,
) -> Vec<Step> {
    let key = format!("steps.{key_step_id}.outputs.key-{n}");
    let placed = place_id.map(|id| format!("steps.{id}.outputs.placed == 'true'"));
    let label = format!("{}/{}", cache.profile, cache.name);
    let restore = Step {
        name: format!("Restore cache {label}"),
        id: Some(restore_id.into()),
        condition: Some(and_condition(
            extra_condition,
            &match &placed {
                Some(placed) => format!("{key} != '' && {placed}"),
                None => format!("{key} != ''"),
            },
        )),
        continue_on_error: true,
        timeout_minutes: Some(restore_minutes),
        uses: Some(CACHE_RESTORE.uses()),
        env: vec![(
            "SEGMENT_DOWNLOAD_TIMEOUT_MINS".into(),
            restore_minutes.to_string(),
        )],
        with: vec![
            ("path".into(), cache_paths(paths)),
            ("key".into(), format!("${{{{ {key} }}}}")),
            (
                "restore-keys".into(),
                format!("${{{{ steps.{key_step_id}.outputs.restore-{n} }}}}"),
            ),
        ],
        ..Step::default()
    };

    let mut script = String::new();
    let words: Vec<Option<String>> = paths
        .iter()
        .map(|path| {
            if marked_only && is_outside_home(path) {
                let normal = normalize_absolute(path);
                if normal == "/" {
                    return None;
                }
                shell_path(&normal)
            } else {
                shell_path(path)
            }
        })
        .collect();
    if words.iter().flatten().any(|word| word.contains("$HOME")) {
        script.push_str(
            "if [ -z \"${HOME:-}\" ]; then\n  echo \"::warning::HOME is not set; the cache is not cleaned\"\n  exit 0\nfi\n",
        );
    }
    let marked = |(path, word): (&String, &Option<String>)| {
        marked_only && word.is_some() && is_outside_home(path)
    };
    if paths.iter().zip(&words).any(marked) {
        script.push_str(UNDER_HOME_FUNCTION);
    }
    for (path, word) in paths.iter().zip(&words) {
        match word {
            Some(word) if marked_only && is_outside_home(path) => {
                let _ = writeln!(
                    script,
                    "if bongos_under_home {word} || [ -e {word}/{marker} ]; then rm -rf -- {word}; fi",
                    marker = crate::cache_paths::CACHE_MARKER
                );
            }
            Some(word) => {
                let _ = writeln!(script, "rm -rf -- {word}");
            }
            None => {
                let _ = writeln!(
                    script,
                    "echo {}",
                    shell(&format!("::warning::not removing cache path {path:?}"))
                );
            }
        }
    }
    if script.is_empty() {
        script.push_str("true\n");
    }
    let clean = Step::run(&format!("Clean cache {label}"), script).condition(&and_condition(
        extra_condition,
        &format!("steps.{restore_id}.outcome == 'failure'"),
    ));

    let restored = format!("steps.{restore_id}");
    let mut cold = format!(
        "{key} == '' || {restored}.outcome == 'failure' || ({restored}.outcome == 'success' && {restored}.outputs.cache-hit != 'true' && {restored}.outputs.cache-matched-key == '')"
    );
    if let Some(id) = place_id {
        let _ = write!(cold, " || steps.{id}.outputs.placed != 'true'");
    }
    let log = Step::run(
        &format!("Cache {label} miss"),
        format!(
            "echo {}\n",
            shell(&format!(
                "cache `{}`: cache miss, building cold",
                cache.name
            ))
        ),
    )
    .condition(&and_condition(extra_condition, &cold));
    vec![restore, clean, log]
}

/// The steps of a file's keyed caches, each with the labels it restores on (empty: always): one
/// cache-key step per profile, then each of its caches' [`keyed_restore_steps`].
fn keyed_cache_steps(plan: &HostedPlan, caches: &[(&PlanCache, Vec<&str>)]) -> Vec<Step> {
    let mut profiles: Vec<&str> = Vec::new();
    for (cache, _) in caches {
        if !profiles.contains(&cache.profile.as_str()) {
            profiles.push(&cache.profile);
        }
    }
    let mut steps = Vec::new();
    let mut restored = 0;
    for (group, profile) in profiles.into_iter().enumerate() {
        let id = cache_keys_id(group);
        let members: Vec<&(&PlanCache, Vec<&str>)> = caches
            .iter()
            .filter(|(cache, _)| cache.profile == profile)
            .collect();
        let mut labels: Vec<&str> = Vec::new();
        for (_, cache_labels) in &members {
            for label in cache_labels {
                if !labels.contains(label) {
                    labels.push(label);
                }
            }
        }
        let group_condition = (!labels.is_empty()).then(|| label_expression(&labels));
        steps.push(cache_keys_step(
            plan,
            profile,
            &id,
            group_condition.as_deref(),
        ));
        for (cache, cache_labels) in members {
            restored += 1;
            let extra = (!cache_labels.is_empty()).then(|| label_expression(cache_labels));
            let place_id = format!("bongos-cache-place-{restored}");
            let places =
                (plan.warm_setup && clone_relative(plan, cache)) || claims_paths(plan, cache);
            if places {
                steps.push(cache_place_step(
                    cache,
                    keyed_index(plan, cache),
                    &place_id,
                    extra.as_deref(),
                ));
            }
            steps.extend(keyed_restore_steps(
                cache,
                &keyed_paths(plan, cache),
                keyed_index(plan, cache),
                plan.cache.restore_minutes,
                &id,
                &format!("bongos-cache-restore-{restored}"),
                extra.as_deref(),
                places.then_some(place_id.as_str()),
                plan.cache_limits,
            ));
        }
    }
    steps
}

fn lane_body(plan: &HostedPlan, kind: &PlanKind) -> String {
    let name = &kind.name;
    let is_trigger = plan.trigger_kind.as_deref() == Some(name.as_str());
    let mut out = header(&format!("bongos lane {name}"));
    let _ = writeln!(out, "run-name: bongos {name}-${{{{ inputs.slot }}}}");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      slot:\n        description: The lane slot this job fills\n        required: true\n        type: string\n",
    );
    if is_trigger {
        out.push_str(
            "      firing:\n        description: The trigger firing this job runs, if any\n        required: false\n        type: string\n        default: ''\n",
        );
    }
    out.push_str(permissions(plan));
    out.push_str(&concurrency(&format!(
        "bongos-lane-{name}-${{{{ inputs.slot }}}}"
    )));
    out.push_str(DEFAULTS);

    let mut env = secret_env(plan.lane_env_names());
    env.push((
        ENGINE_ID_ENV.into(),
        format!("hosted-{name}-${{{{ inputs.slot }}}}"),
    ));
    env.push((RUNNER_LABEL_ENV.into(), scalar(&kind.label)));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "lane".into()));
    env.extend(run_env());

    let caches: Vec<(usize, &PlanCache)> = plan
        .caches
        .iter()
        .filter(|cache| cache.kinds.contains(name))
        .enumerate()
        .collect();

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    for (_, cache) in caches.iter().filter(|(_, cache)| cache.keyed.is_none()) {
        let prefix = cache_prefix(cache);
        steps.push(Step {
            name: format!("Restore cache {}/{}", cache.profile, cache.name),
            uses: Some(CACHE_RESTORE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                ("key".into(), format!("{prefix}${{{{ github.run_id }}}}")),
                ("restore-keys".into(), format!("{prefix}\n")),
            ],
            ..Step::default()
        });
    }
    steps.push(install_step(plan));
    steps.push(clone_step(plan));
    let keyed: Vec<(&PlanCache, Vec<&str>)> = caches
        .iter()
        .filter(|(_, cache)| cache.keyed.is_some() && lane_restores(plan, cache))
        .map(|(_, cache)| (*cache, Vec::new()))
        .collect();
    steps.extend(keyed_cache_steps(plan, &keyed));

    let mut job_script = format!(
        "set -- github job --project {} --kind {}\n",
        shell(PROJECT_DIR),
        shell(name)
    );
    if is_trigger {
        let _ = write!(
            job_script,
            "if [ -n \"${{{FIRING_ENV}:-}}\" ]; then\n  set -- \"$@\" --firing \"${FIRING_ENV}\"\nfi\n",
        );
    }
    let _ = writeln!(job_script, "{} \"$@\"", shell(HEADLESS));
    let mut job = Step::run("Run the lane", job_script).id(JOB_STEP);
    let mut finish = Step::run("Finish", format!("{} github finish\n", shell(HEADLESS)))
        .id(FINISH_STEP)
        .condition("always()");
    if plan.tokens.actions_uses_job_token() {
        job = job.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
        finish = finish.env(GITHUB_TOKEN_ENV, "${{ github.token }}".into());
    }
    if is_trigger {
        job = job.env(FIRING_ENV, "${{ inputs.firing }}".into());
    }
    steps.push(job);
    steps.push(finish);

    for (index, cache) in caches
        .iter()
        // A keyed cache is never saved here, whatever its `saved_by`.
        .filter(|(_, cache)| cache.keyed.is_none() && cache.saved_by.contains(name))
    {
        let key_id = format!("bongos-cache-key-{}", index + 1);
        let mut script = format!("cd {}\nkey=\"$(\n  {{\n", shell(PROJECT_DIR));
        for file in &cache.key_files {
            let file = shell(file);
            let _ = writeln!(
                script,
                "    if [ -f {file} ]; then sha256sum -- {file}; else echo \"absent \"{file}; fi"
            );
        }
        for variable in &cache.key_env {
            let _ = writeln!(
                script,
                "    printf '%s=%s\\n' {variable} \"${{{variable}:-}}\""
            );
        }
        if cache.key_files.is_empty() && cache.key_env.is_empty() {
            // Nothing keys the cache, so each run saves a new one.
            script.push_str("    echo \"$GITHUB_RUN_ID\"\n");
        }
        script.push_str(
            "  } | sha256sum | cut -c1-32\n)\"\necho \"key=$key\" >> \"$GITHUB_OUTPUT\"\n",
        );
        let condition = format!("always() && steps.{JOB_STEP}.outcome != 'skipped'");
        steps.push(
            Step::run(
                &format!("Cache key {}/{}", cache.profile, cache.name),
                script,
            )
            .id(&key_id)
            .condition(&condition),
        );
        steps.push(Step {
            name: format!("Save cache {}/{}", cache.profile, cache.name),
            condition: Some(condition),
            uses: Some(CACHE_SAVE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                (
                    "key".into(),
                    format!(
                        "{}${{{{ steps.{key_id}.outputs.key }}}}",
                        cache_prefix(cache)
                    ),
                ),
            ],
            ..Step::default()
        });
    }

    Job {
        name: LANE_JOB,
        condition: None,
        runs_on: kind.label.clone(),
        environment: None,
        timeout_minutes: Some(plan.timing.provider_job_limit_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

/// The hosted kinds' runner labels, in kind order, each once.
fn hosted_labels(plan: &HostedPlan) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for kind in &plan.kinds {
        if !out.contains(&kind.label.as_str()) {
            out.push(&kind.label);
        }
    }
    out
}

/// An `if:` that holds when the `label` input is one of `labels`. A label is a single-quoted
/// string of the expression; the whole is single-quoted for YAML unless it is plain.
fn label_condition(labels: &[&str]) -> String {
    let expression = label_expression(labels);
    let plain = expression
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" ._-'=|/".contains(&b));
    if plain {
        expression
    } else {
        quoted(&expression)
    }
}

/// The expression of [`label_condition`], not yet a YAML scalar.
fn label_expression(labels: &[&str]) -> String {
    labels
        .iter()
        .map(|label| format!("inputs.label == {}", quoted(label)))
        .collect::<Vec<_>>()
        .join(" || ")
}

/// The branch jobs of a fan-out spread over hosted jobs: one matrix entry per index of a round,
/// on the runner label the request names. It restores the caches of the label's profiles and
/// never saves one, has no `concurrency` group and reads only the repository contents.
fn fan_body(plan: &HostedPlan) -> String {
    let labels = hosted_labels(plan);
    let mut out = header("bongos fan");
    out.push_str("run-name: bongos fan ${{ inputs.request }} r${{ inputs.round }}\n");
    out.push_str("on:\n  workflow_dispatch:\n    inputs:\n");
    for (input, description) in [
        ("request", "The id of the fan request"),
        ("round", "The round of the request this run runs"),
        ("indexes", "The indexes this run runs, as a JSON list"),
    ] {
        let _ = write!(
            out,
            "      {input}:\n        description: {description}\n        required: true\n        type: string\n"
        );
    }
    out.push_str(
        "      label:\n        description: The runner label of the branch jobs\n        required: true\n        type: choice\n        options:\n",
    );
    for label in &labels {
        let _ = writeln!(out, "          - {}", scalar(label));
    }
    out.push_str("permissions:\n  contents: read\n");
    out.push_str(DEFAULTS);

    // The secrets a lane job's engine holds for one task, and no more: the project token and the
    // project repository's URL (the clone and the records), the code repositories' tokens (any of
    // them may be the task repository the branch fetches and pushes; never their read tokens),
    // and the agent's credential as the lane job gives it. No profile secret a node variable
    // binds, no Actions credential and no wake token.
    let names = plan.fan_branch_env_names();
    let mut env = secret_env(names);
    env.push((
        ENGINE_ID_ENV.into(),
        format!("{BRANCH_ENGINE_PREFIX}-${{{{ inputs.request }}}}-${{{{ matrix.index }}}}"),
    ));
    env.push((RUNNER_LABEL_ENV.into(), "${{ inputs.label }}".into()));
    env.push((DATA_DIR_ENV.into(), DATA_DIR.into()));
    env.push((ROLE_ENV.into(), "branch".into()));
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan).into_iter().collect();
    // The caches the branch restores, each with the labels whose kinds use it.
    let restored: Vec<(&PlanCache, Vec<&str>)> = if plan.fan.cache == FanCache::Restore {
        plan.caches
            .iter()
            .map(|cache| {
                let cache_labels: Vec<&str> = labels
                    .iter()
                    .copied()
                    .filter(|label| {
                        plan.kinds
                            .iter()
                            .any(|kind| kind.label == *label && cache.kinds.contains(&kind.name))
                    })
                    .collect();
                (cache, cache_labels)
            })
            .filter(|(_, cache_labels)| !cache_labels.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    for (cache, cache_labels) in restored.iter().filter(|(cache, _)| cache.keyed.is_none()) {
        let prefix = cache_prefix(cache);
        steps.push(Step {
            name: format!("Restore cache {}/{}", cache.profile, cache.name),
            condition: Some(label_condition(cache_labels)),
            uses: Some(CACHE_RESTORE.uses()),
            with: vec![
                ("path".into(), cache_paths(&cache.paths)),
                ("key".into(), format!("{prefix}${{{{ github.run_id }}}}")),
                ("restore-keys".into(), format!("{prefix}\n")),
            ],
            ..Step::default()
        });
    }
    steps.push(install_step(plan));
    steps.push(clone_step(plan));
    let keyed: Vec<(&PlanCache, Vec<&str>)> = restored
        .into_iter()
        .filter(|(cache, _)| cache.keyed.is_some() && lane_restores(plan, cache))
        .collect();
    steps.extend(keyed_cache_steps(plan, &keyed));
    steps.push(
        Step::run(
            "Run the branch",
            format!(
                "{} github branch --project {} --request \"${FAN_REQUEST_ENV}\" --round \"${FAN_ROUND_ENV}\" --index \"${FAN_INDEX_ENV}\"\n",
                shell(HEADLESS),
                shell(PROJECT_DIR)
            ),
        )
        .id(BRANCH_STEP)
        .env(FAN_REQUEST_ENV, "${{ inputs.request }}".into())
        .env(FAN_ROUND_ENV, "${{ inputs.round }}".into())
        .env(FAN_INDEX_ENV, "${{ matrix.index }}".into()),
    );

    Job {
        name: FAN_JOB,
        title: Some("branch ${{ matrix.index }}".into()),
        runs_on: "${{ inputs.label }}".into(),
        strategy: Some(format!(
            "      fail-fast: false\n{}      matrix:\n        index: ${{{{ fromJSON(inputs.indexes) }}}}\n",
            // Under the job budget each round's matrix holds only admitted indexes.
            if plan.budget.is_some() {
                String::new()
            } else {
                format!("      max-parallel: {}\n", plan.caps.fan_out)
            }
        )),
        timeout_minutes: Some(plan.fan.job_minutes),
        env,
        steps,
        ..Job::default()
    }
    .render(&mut out);
    out
}

/// The key of the job that warms `profile` in the warm file.
pub fn warm_job_key(profile: &str) -> String {
    format!("warm-{}", profile.replace('.', "_"))
}

/// The credential of the Actions API as a step's `env` entry: the job's own token or the declared
/// secret, under the name the cache words read.
fn actions_env(plan: &HostedPlan) -> Option<(String, String)> {
    if plan.tokens.actions_uses_job_token() {
        Some((GITHUB_TOKEN_ENV.into(), "${{ github.token }}".into()))
    } else {
        plan.tokens
            .actions
            .as_deref()
            .map(|name| (ACTIONS_API_ENV.into(), secret(name)))
    }
}

/// A step of the warm file with the secrets it reads in its own `env`: the warm file's jobs hold
/// no secret in their job-level `env`.
fn with_project_secrets(names: &[&Option<String>], mut step: Step) -> Step {
    for name in names.iter().copied().flatten() {
        if !step.env.iter().any(|(existing, _)| existing == name) {
            step = step.env(name, secret(name));
        }
    }
    step
}

/// The warm file: one job per profile with a `[warm]` table, run by `workflow_dispatch` with the
/// profile and its key set. A job restores the profile's keyed caches under the keys of the warm
/// repository's tree, builds when one of them missed, saves the caches the budget allows and
/// prunes the entries no longer wanted. The job's `env` holds no secret: each secret is on the
/// step that reads it, and the build step has none.
fn warm_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos warm");
    out.push_str("run-name: bongos warm ${{ inputs.profile }} ${{ inputs.key }}\n");
    out.push_str(
        "on:\n  workflow_dispatch:\n    inputs:\n      profile:\n        description: The profile whose caches this run warms\n        required: true\n        type: choice\n        options:\n",
    );
    for warm in &plan.warm {
        let _ = writeln!(out, "          - {}", scalar(&warm.profile));
    }
    out.push_str(
        "      key:\n        description: The key set of the profile this run warms\n        required: false\n        type: string\n        default: ''\n",
    );
    out.push_str(permissions(plan));
    out.push_str(DEFAULTS);
    out.push_str("jobs:\n");
    for warm in &plan.warm {
        warm_job(plan, warm).render_job(&mut out);
    }
    out
}

/// The id of the warm job's fit step of its `index`-th keyed cache (from 0), numbered like the
/// restore ids.
fn cache_fit_id(index: usize) -> String {
    format!("bongos-cache-fit-{}", index + 1)
}

fn warm_job(plan: &HostedPlan, warm: &PlanWarm) -> Job {
    let profile = warm.profile.as_str();
    let keys = cache_keys_id(0);
    let caches: Vec<&PlanCache> = plan
        .caches
        .iter()
        .filter(|cache| cache.profile == profile && cache.keyed.is_some())
        .collect();
    let run_word = |phase_word: &str| {
        format!(
            "{} github {phase_word} --project {} --profile {}",
            shell(HEADLESS),
            shell(PROJECT_DIR),
            shell(profile)
        )
    };
    let token = warm_token(plan, profile);

    let mut env = vec![
        (ENGINE_ID_ENV.to_string(), format!("hosted-warm-{profile}")),
        (DATA_DIR_ENV.into(), DATA_DIR.into()),
        (ROLE_ENV.into(), "warm".into()),
    ];
    env.extend(run_env());

    let mut steps: Vec<Step> = mask_step(plan)
        .into_iter()
        .map(|step| with_project_secrets(&[&plan.tokens.project_repository], step))
        .collect();
    steps.push(install_step(plan));
    steps.push(with_project_secrets(
        &[&plan.tokens.project_repository, &plan.tokens.project],
        clone_step(plan),
    ));

    let mut checkout = Step::run(
        &format!("Warm checkout {profile}"),
        format!("{} --phase checkout\n", run_word("warm")),
    )
    .id(&keys);
    if let Some(token) = token {
        checkout = checkout.env(token, secret(token));
    }
    steps.push(checkout);

    let mut restore_ids = Vec::new();
    for (index, cache) in caches.iter().enumerate() {
        let restore_id = format!("bongos-cache-restore-{}", index + 1);
        // With the cache limits on, an absolute path is claimed before the restore, as in a lane.
        let place_id = format!("bongos-cache-place-{}", index + 1);
        let places = claims_paths(plan, cache);
        if places {
            steps.push(cache_place_step(
                cache,
                keyed_index(plan, cache),
                &place_id,
                None,
            ));
        }
        steps.extend(keyed_restore_steps(
            cache,
            &keyed_paths(plan, cache),
            keyed_index(plan, cache),
            plan.cache.restore_minutes,
            &keys,
            &restore_id,
            None,
            places.then_some(place_id.as_str()),
            plan.cache_limits,
        ));
        restore_ids.push(restore_id);
    }

    // The build runs when some restore did not find its exact key.
    let mut build = Step::run(
        &format!("Warm build {profile}"),
        format!("{} --phase build\n", run_word("warm")),
    )
    .id(WARM_BUILD_STEP);
    if !restore_ids.is_empty() {
        let missed: Vec<String> = restore_ids
            .iter()
            .map(|id| format!("steps.{id}.outputs.cache-hit != 'true'"))
            .collect();
        build.condition = Some(condition_scalar(&missed.join(" || ")));
    }
    // The install steps of the profile run before the build when the setup is kept warm, under
    // the build's own condition, with no secret in the step's environment.
    if plan.warm_setup {
        let mut install = Step::run(
            &format!("Warm install {profile}"),
            format!("{} --phase install\n", run_word("warm")),
        )
        .id(WARM_INSTALL_STEP)
        .env("PROJECT_DIR", PROJECT_DIR.into());
        install.condition = build.condition.clone();
        steps.push(install);
    }
    steps.push(build);

    let built = format!("steps.{WARM_BUILD_STEP}.outcome == 'success'");
    if !caches.is_empty() {
        // Under the cache limits, a fit step per missed cache measures it against its cap and
        // evicts the oldest entries before the budget step reads the usage.
        if plan.cache_limits {
            for (index, (cache, restore_id)) in caches.iter().zip(&restore_ids).enumerate() {
                let n = keyed_index(plan, cache);
                let mut fit = Step::run(
                    &format!("Cache fit {}/{}", cache.profile, cache.name),
                    format!("{} --index {n}\n", run_word("cache-fit")),
                )
                .id(&cache_fit_id(index))
                .condition(&condition_scalar(&format!(
                    "{built} && steps.{restore_id}.outputs.cache-hit != 'true'"
                )))
                .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
                fit.continue_on_error = true;
                if let Some(token) = token {
                    fit = fit.env(token, secret(token));
                }
                if let Some((name, value)) = actions_env(plan) {
                    fit = fit.env(&name, value);
                }
                steps.push(fit);
            }
        }
        let mut budget = Step::run(
            &format!("Cache budget {profile}"),
            format!("{}\n", run_word("cache-budget")),
        )
        .id("bongos-cache-budget")
        .condition(&condition_scalar(&built))
        .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
        budget.continue_on_error = true;
        if let Some((name, value)) = actions_env(plan) {
            budget = budget.env(&name, value);
        }
        steps.push(budget);
        for (index, (cache, restore_id)) in caches.iter().zip(&restore_ids).enumerate() {
            let n = keyed_index(plan, cache);
            // An unset `fit-<n>`, from a fit step that errored, counts as fit.
            let fits = if plan.cache_limits {
                format!(
                    " && steps.{}.outputs.fit-{n} != 'false'",
                    cache_fit_id(index)
                )
            } else {
                String::new()
            };
            steps.push(Step {
                name: format!("Save cache {}/{}", cache.profile, cache.name),
                condition: Some(condition_scalar(&format!(
                    "{built} && steps.bongos-cache-budget.outputs.save-{n} == 'true'{fits} && steps.{restore_id}.outputs.cache-hit != 'true'"
                ))),
                continue_on_error: true,
                uses: Some(CACHE_SAVE.uses()),
                with: vec![
                    ("path".into(), cache_paths(&keyed_paths(plan, cache))),
                    ("key".into(), format!("${{{{ steps.{keys}.outputs.key-{n} }}}}")),
                ],
                ..Step::default()
            });
        }
    }

    let mut prune = Step::run(
        &format!("Prune caches {profile}"),
        format!("{}\n", run_word("cache-prune")),
    )
    .id(WARM_PRUNE_STEP)
    .condition(&condition_scalar(&format!(
        "always() && steps.{keys}.outcome == 'success'"
    )))
    .env("GITHUB_REPOSITORY", "${{ github.repository }}".into());
    if let Some(token) = token {
        prune = prune.env(token, secret(token));
    }
    if let Some((name, value)) = actions_env(plan) {
        prune = prune.env(&name, value);
    }
    steps.push(prune);

    Job {
        name: "warm",
        key: Some(warm_job_key(profile)),
        condition: Some(condition_scalar(&format!("inputs.profile == '{profile}'"))),
        runs_on: warm
            .label
            .clone()
            .unwrap_or_else(|| CONTROL_LABEL.to_string()),
        concurrency: Some(format!(
            "      group: bongos-warm-{profile}\n      cancel-in-progress: false\n"
        )),
        timeout_minutes: Some(
            warm.minutes
                .unwrap_or(DEFAULT_WARM_MINUTES.min(plan.timing.provider_job_limit_minutes)),
        ),
        env,
        steps,
        ..Job::default()
    }
}

/// In the project repository: a push of the definitions to the default branch sends the
/// dispatcher's `repository_dispatch` to the workflow host with the wake token. It installs
/// nothing and reads no state.
fn wake_body(plan: &HostedPlan) -> String {
    let mut out = header("bongos wake");
    out.push_str("on:\n");
    out.push_str(&render_push_trigger(&[], &[DEFINITIONS_PATHS]));
    out.push_str("permissions: {}\n");
    out.push_str(DEFAULTS);
    let host = wake_host(plan).map(|(owner, name)| format!("{owner}/{name}"));
    let script = match host {
        Some(host) => format!(
            r#"curl --fail --silent --show-error --proto '=https' -X POST \
  -H "Authorization: Bearer ${WAKE_ENV}" \
  -H "Accept: application/vnd.github+json" \
  "$GITHUB_API_URL/repos/{host}/dispatches" \
  -d '{{"event_type":"{DISPATCH_EVENT}"}}'
"#
        ),
        None => "echo \"::error::the workflow host's URL names no owner and repository\"\nexit 1\n"
            .into(),
    };
    let mut step = Step::run("Wake the dispatcher", script);
    if let Some(wake) = plan.tokens.wake.as_deref() {
        step = step.env(WAKE_ENV, secret(wake));
    }
    Job {
        name: "wake",
        condition: Some(
            "github.ref == format('refs/heads/{0}', github.event.repository.default_branch)".into(),
        ),
        runs_on: CONTROL_LABEL.into(),
        environment: None,
        timeout_minutes: Some(5),
        env: Vec::new(),
        steps: vec![step],
        ..Job::default()
    }
    .render(&mut out);
    out
}

#[cfg(test)]
#[path = "generate_tests.rs"]
mod tests;
