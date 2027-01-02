//! `github verify-job --nonce <nonce>`: the verify job, run on a hosted runner by
//! `bongos-verify.yml`, and the window's half that starts it and waits for its record.
//!
//! The job runs every check, in order, and records each one's result with its reason: the install
//! (this binary runs), the node sandbox starts on this runner, the agent CLI check, a clone of each
//! declared repository with its token, the profile's install and deep verify, with alerts on the
//! alert token's access to the alert repository ([`probe_alert_token`]), and three checks of
//! the workflow files on the host (none edited by hand without its safety steps, every lane file
//! with its `bongos-job` and `bongos-finish` steps, no file naming the project repository). A check
//! that could not run fails with the reason it could not: nothing passes on a guess. The runner
//! runs the profile's install and deep verify before it probes the sandbox and the agent CLI, as
//! the install may install them; the record keeps the order above.
//!
//! The record (`hosted/verify`: the nonce, `passed`, each check, and the header hash and the
//! SHA-256 of the whole content of each file by its path on the host) is written last, by one swap, after every check ran. A job that dies
//! before it leaves no record, so a window waiting for its nonce never sees a half verify. The
//! nonce ties the record to the window that asked: a window ignores a record of another nonce
//! (another window's verify, or an earlier one). Nothing is locked.

use std::collections::BTreeMap;
use std::time::Duration;

use bongos_engine_protocol::exit::ExitClass;
use bongos_forge::{CallOptions, Forge, ForgeError, RepoRef, Token, WriteAccess};
use bongos_hosted_model::Alerts;
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GeneratedFile, ProjectIdentity, RepositoryPart, TIMER_FILE,
    VERIFY_FILE, WARM_FILE, bodies_match, content_hash, fan_file, fan_safety_steps, header_hash,
    is_edited, lane_file, private_names, safety_steps, warm_safety_steps,
};
use bongos_hosted_model::plan::HostedPlan;
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow_model::FailureReason;

use crate::checkouts::{Repository, failure_words};
use crate::dispatch::{PassStore, PassWrite, VERIFY_RECORD, VerifyCheck, VerifyRecord};
use crate::job::JobClock;

/// The workflow file the window dispatches.
pub const VERIFY_WORKFLOW: &str = "bongos-verify.yml";
/// The input of [`VERIFY_WORKFLOW`] that carries the nonce.
pub const NONCE_INPUT: &str = "nonce";

/// The names of the checks, as the record holds them.
pub const CHECK_INSTALL: &str = "install";
pub const CHECK_SANDBOX: &str = "sandbox";
pub const CHECK_AGENT: &str = "agent";
pub const CHECK_PROFILE: &str = "profile";
pub const CHECK_EDITED: &str = "edited files";
pub const CHECK_SAFETY: &str = "safety steps";
pub const CHECK_PRIVATE: &str = "private names";
/// The check of the alert token's access to the alert repository, run only with alerts on.
pub const CHECK_ALERT_TOKEN: &str = "alert token";

/// The exit code of a job whose record says passed.
pub const EXIT_PASSED: i32 = ExitClass::Done.code();
/// The exit code of a job whose record says failed.
pub const EXIT_FAILED: i32 = ExitClass::Refused.code();
/// The exit code of a job that could not write its record.
pub const EXIT_NO_RECORD: i32 = ExitClass::HostStart.code();

/// How many times the swap is tried when another writer changed the record between the read and
/// the swap.
const SWAP_TRIES: u32 = 3;

/// The name of the clone check of the repository `name`.
pub fn clone_check(name: &str) -> String {
    format!("clone {name}")
}

/// The name of the push check of the repository `name`.
pub fn push_check(name: &str) -> String {
    format!("push {name}")
}

/// The write probe of `repository` through `forge`, with the default token its secret holds
/// (looked up in `env`): a ref is created at a sha no repository has, so a token that can write
/// is refused for the sha and one that cannot is refused for itself. `Err` names the permission a
/// refused token lacks; a repository off GitHub, a token not set, or an answer that does not say
/// is `Ok` with the reason the probe told nothing (the clone check already covers the token).
pub fn probe_push(
    forge: &dyn Forge,
    repository: &Repository,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let name = &repository.name;
    let Some(slug) = bongos_hosted_model::cache_key::github_repo(&repository.url) else {
        return Ok(format!(
            "{name} is not on GitHub, so its write access was not probed"
        ));
    };
    let Some(token) = env(&repository.token_variable).filter(|value| !value.is_empty()) else {
        return Ok(format!(
            "{} is not set, so the write access of {name} was not probed",
            repository.token_variable
        ));
    };
    let options = CallOptions::with_token(Token::new(token));
    match forge.write_probe(&options, &slug) {
        Ok(WriteAccess::Allowed) => Ok(format!(
            "the token of {} can write to {name}",
            repository.token_variable
        )),
        Ok(WriteAccess::Missing) => Err(format!(
            "the token of {} clones {name} but cannot write to it: it lacks the permission \
             Contents: write (a fine-grained token) or the repo scope (a classic token)",
            repository.token_variable
        )),
        Ok(WriteAccess::Unknown) | Err(_) => Ok(format!(
            "the write access of {name} could not be told, so it was not checked"
        )),
    }
}

/// The probe of the alert token's access to the alert repository, with the token `env` holds by
/// the name `[alerts] token` gives: the [`CHECK_ALERT_TOKEN`] check, `None` with alerts off. A
/// failed check names what is missing: a usable alert repository, the token's name or value, or
/// the permission Issues: read and write; a token that can do more than manage issues fails too.
/// An answer that does not say passes with the reason the probe told nothing.
pub fn probe_alert_token(
    forge: &dyn Forge,
    alerts: &Alerts,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<VerifyCheck> {
    if !alerts.is_on() {
        return None;
    }
    const ISSUES: &str = "the permission Issues: read and write on the alert repository";
    let fail = |reason: String| Some(result(CHECK_ALERT_TOKEN, Err(reason)));
    let Some(repo) = alerts.issue_repository.as_deref().and_then(RepoRef::parse) else {
        return fail(
            "the alert repository ([alerts] issue_repository) is not owner/name".to_string(),
        );
    };
    let Some(name) = alerts.token.as_deref() else {
        return fail("no alert token is named ([alerts] token)".to_string());
    };
    let Some(token) = env(name).filter(|value| !value.is_empty()) else {
        return fail(format!(
            "the alert token {name} is not set (it must be a fine-grained token with only {ISSUES})"
        ));
    };
    let options = CallOptions::with_token(Token::new(token));
    let outcome = match forge.token_probe(&options, &repo) {
        Ok(scope) if !scope.usable() && !scope.broader() => Err(format!(
            "the alert token {name} cannot manage the alert issues: it lacks {ISSUES}"
        )),
        Ok(scope) => match crate::alert_sync::refused_permission(&scope, true) {
            Some(permission) => Err(format!(
                "the alert token {name} is refused ({permission}); it must have only {ISSUES}"
            )),
            None => Ok(format!(
                "the alert token {name} can manage the alert issues"
            )),
        },
        Err(ForgeError::Denied | ForgeError::Forbidden | ForgeError::NotFound) => Err(format!(
            "the alert token {name} cannot reach the alert repository: it lacks {ISSUES}"
        )),
        Err(_) => Ok(format!(
            "the access of the alert token {name} could not be told, so it was not checked"
        )),
    };
    Some(result(CHECK_ALERT_TOKEN, outcome))
}

/// The checks of the runner itself. Each answers what it found (`Ok`) or why the check failed or
/// could not run (`Err`). Every method blocks.
pub trait RunnerChecks {
    /// The engine's own sandbox check: a node sandbox starts on this runner.
    fn sandbox(&mut self) -> Result<String, String>;
    /// The agent CLI check (`ClaudeCli::check`).
    fn agent(&mut self) -> Result<String, String>;
    /// A clone (or fetch) of `repository` with the token its secret holds. A failure is only its
    /// classified reason: git's output can hold the repository's URL, and the record and the log
    /// are read by anyone who can read the workflow host.
    fn clone_repository(&mut self, repository: &Repository) -> Result<String, FailureReason>;
    /// A write probe of `repository` with the token its secret holds: `Ok` when the token can
    /// write (or this could not be told), `Err` with the permission it lacks.
    fn push_repository(&mut self, _repository: &Repository) -> Result<String, String> {
        Ok("not checked".into())
    }
    /// The profile's install actions, then `profile verify --deep`.
    fn profile(&mut self) -> Result<String, String>;
    /// The alert token's access to the alert repository ([`probe_alert_token`]); `None` with
    /// alerts off, when there is no such check.
    fn alert_token(&mut self) -> Option<VerifyCheck> {
        None
    }
}

/// What the job verifies.
pub struct VerifyInput {
    pub nonce: String,
    pub plan: HostedPlan,
    /// The project repository's URL (the declared secret's value when another repository hosts
    /// the workflows, else the checkout's `origin`); `None` when it is not known.
    pub project_url: Option<String>,
}

/// The paths on the workflow host of the files the job verifies.
pub fn host_paths(plan: &HostedPlan) -> Vec<String> {
    let mut paths = vec![
        DISPATCH_FILE.to_string(),
        TIMER_FILE.to_string(),
        VERIFY_FILE.to_string(),
    ];
    paths.extend(plan.kinds.iter().map(|kind| lane_file(&kind.name)));
    if plan.has_fan_file() {
        paths.push(fan_file());
    }
    if !plan.warm.is_empty() {
        paths.push(WARM_FILE.to_string());
    }
    paths
}

/// The declared repositories as the clone check takes them.
pub fn repositories(plan: &HostedPlan) -> Vec<Repository> {
    plan.repositories
        .iter()
        .map(|repository| Repository::for_plan(repository, Vec::new()))
        .collect()
}

fn result(name: &str, outcome: Result<String, String>) -> VerifyCheck {
    let (passed, reason) = match outcome {
        Ok(reason) => (true, reason),
        Err(reason) => (false, reason),
    };
    VerifyCheck {
        name: name.to_string(),
        passed,
        reason: if reason.trim().is_empty() {
            if passed { "passed" } else { "failed" }.to_string()
        } else {
            reason.trim().to_string()
        },
    }
}

/// Runs every check and builds the record. Writes nothing. `read_file` reads a file of the host's
/// default branch by its path.
pub fn run_checks(
    input: &VerifyInput,
    checks: &mut dyn RunnerChecks,
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> VerifyRecord {
    let mut out = vec![result(
        CHECK_INSTALL,
        Ok("bongos-headless is installed and runs".into()),
    )];
    out.push(result(CHECK_SANDBOX, checks.sandbox()));
    out.push(result(CHECK_AGENT, checks.agent()));
    for repository in repositories(&input.plan) {
        let outcome = checks.clone_repository(&repository).map_err(|reason| {
            format!(
                "{} did not clone with the token of its secret {}: it {}",
                repository.name,
                repository.token_variable,
                failure_words(reason)
            )
        });
        let cloned = outcome.is_ok();
        out.push(result(&clone_check(&repository.name), outcome));
        if cloned {
            out.push(result(
                &push_check(&repository.name),
                checks.push_repository(&repository),
            ));
        }
    }
    out.push(result(CHECK_PROFILE, checks.profile()));
    out.extend(checks.alert_token());

    let mut files = Vec::new();
    let mut unread = Vec::new();
    for path in host_paths(&input.plan) {
        match read_file(&path) {
            Ok(content) => files.push(GeneratedFile {
                path,
                content,
                target: FileTarget::WorkflowHost,
            }),
            Err(error) => unread.push(format!("{path} could not be read: {error}")),
        }
    }
    let hashes: BTreeMap<String, String> = files
        .iter()
        .filter_map(|file| Some((file.path.clone(), header_hash(&file.content)?.to_string())))
        .collect();
    let contents: BTreeMap<String, String> = files
        .iter()
        .filter(|file| hashes.contains_key(&file.path))
        .map(|file| (file.path.clone(), content_hash(&file.content)))
        .collect();
    out.extend(file_checks(input, &files, &unread));
    let passed = out.iter().all(|check| check.passed);
    VerifyRecord {
        nonce: input.nonce.clone(),
        passed,
        checks: out,
        hashes,
        contents,
    }
}

/// The edited-file, safety-step and private-name checks over the files read from the host.
fn file_checks(
    input: &VerifyInput,
    files: &[GeneratedFile],
    unread: &[String],
) -> Vec<VerifyCheck> {
    let unread_reason = (!unread.is_empty()).then(|| unread.join("; "));
    let lane_paths: Vec<String> = input
        .plan
        .kinds
        .iter()
        .map(|kind| lane_file(&kind.name))
        .collect();
    // The fan file is kept like a lane file: edited, it must still hold its safety step.
    let fan_path = input.plan.has_fan_file().then(fan_file);
    // The warm file likewise, with the steps of each warm job.
    let warm_path = (!input.plan.warm.is_empty()).then(|| WARM_FILE.to_string());
    let warm_profiles: Vec<&str> = input
        .plan
        .warm
        .iter()
        .map(|warm| warm.profile.as_str())
        .collect();
    let guarded = |path: &String| {
        lane_paths.contains(path)
            || fan_path.as_ref() == Some(path)
            || warm_path.as_ref() == Some(path)
    };

    // Edited: a file without a header hash cannot be verified at all; an edited lane file is kept
    // only with its safety steps, which the next check reads; an edited other file fails.
    let edited = (|| {
        if let Some(reason) = &unread_reason {
            return Err(reason.clone());
        }
        let mut problems = Vec::new();
        let mut kept = Vec::new();
        for file in files {
            if header_hash(&file.content).is_none() {
                problems.push(format!("{} has no bongos-generated header", file.path));
            } else if is_edited(&file.content) {
                if guarded(&file.path) {
                    kept.push(file.path.clone());
                } else {
                    problems.push(format!("{} was edited by hand", file.path));
                }
            }
        }
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        Ok(if kept.is_empty() {
            "every file is as generated".to_string()
        } else {
            format!(
                "edited by hand and kept (their safety steps are checked): {}",
                kept.join(", ")
            )
        })
    })();

    let safety = (|| {
        if let Some(reason) = &unread_reason {
            return Err(reason.clone());
        }
        let missing: Vec<String> = files
            .iter()
            .filter(|file| guarded(&file.path))
            .filter_map(|file| {
                let steps = if fan_path.as_ref() == Some(&file.path) {
                    fan_safety_steps(&file.content)
                } else if warm_path.as_ref() == Some(&file.path) {
                    warm_safety_steps(&file.content, &warm_profiles)
                } else {
                    safety_steps(&file.content)
                };
                (!steps.is_empty()).then(|| format!("{} lacks {}", file.path, steps.join(", ")))
            })
            .collect();
        if missing.is_empty() {
            let mut fan = String::new();
            if fan_path.is_some() {
                fan.push_str(", and the fan file its bongos-branch step");
            }
            if warm_path.is_some() {
                fan.push_str(", and the warm file its build and prune steps");
            }
            Ok(format!(
                "every lane file has its bongos-job and bongos-finish (if: always()) steps ({}){fan}",
                lane_paths.len()
            ))
        } else {
            Err(missing.join("; "))
        }
    })();

    let private = (|| {
        if let Some(reason) = &unread_reason {
            return Err(reason.clone());
        }
        if !input.plan.host.is_separate() {
            return Ok("the workflows run in the project repository itself".to_string());
        }
        let url = input.project_url.as_deref().ok_or_else(|| {
            "the project repository's URL is not known (its secret is empty), so the files could \
             not be checked"
                .to_string()
        })?;
        let identity = ProjectIdentity::from_url(url).ok_or_else(|| {
            "the project repository's URL has no owner and name, so the files could not be checked"
                .to_string()
        })?;
        let found = private_names(files, &input.plan, &identity);
        if found.is_empty() {
            return Ok("no file names the project repository".to_string());
        }
        Err(found
            .iter()
            .map(|name| {
                let part = match name.part {
                    RepositoryPart::Url => "URL",
                    RepositoryPart::Name => "name",
                };
                format!(
                    "{} line {} names the project repository's {part}",
                    name.path, name.line
                )
            })
            .collect::<Vec<_>>()
            .join("; "))
    })();

    vec![
        result(CHECK_EDITED, edited),
        result(CHECK_SAFETY, safety),
        result(CHECK_PRIVATE, private),
    ]
}

/// Writes `record` as `hosted/verify` by one swap, over whatever record is there.
pub fn write_record(store: &dyn PassStore, record: &VerifyRecord) -> Result<(), String> {
    let key = RecordKey::Hosted(VERIFY_RECORD.to_string());
    let body = toml::to_string(record).map_err(|error| error.to_string())?;
    let mut last = String::new();
    for _ in 0..SWAP_TRIES {
        let fresh = store.read_fresh(std::slice::from_ref(&key))?;
        let expected = fresh.get(&key).map(|stored| stored.version.clone());
        match store.swap(vec![PassWrite {
            key: key.clone(),
            expected,
            body: body.clone(),
        }]) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// The job: every check, then the record, written last. Returns the exit code; `log` receives the
/// lines of the job's log (check names and results only).
pub fn run_verify_job(
    input: &VerifyInput,
    checks: &mut dyn RunnerChecks,
    read_file: &dyn Fn(&str) -> Result<String, String>,
    store: &dyn PassStore,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_verify_job_with(input, checks, read_file, store, &mut |_| Vec::new(), log)
}

/// [`run_verify_job`] with `alerts`, called with the finished record before it is written (so the
/// record stays the last write); the lines it returns are logged. It never changes the exit code.
pub fn run_verify_job_with(
    input: &VerifyInput,
    checks: &mut dyn RunnerChecks,
    read_file: &dyn Fn(&str) -> Result<String, String>,
    store: &dyn PassStore,
    alerts: &mut dyn FnMut(&VerifyRecord) -> Vec<String>,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let record = run_checks(input, checks, read_file);
    for check in &record.checks {
        let word = if check.passed { "passed" } else { "FAILED" };
        log(&format!(
            "github verify-job: {}: {word}, {}",
            check.name, check.reason
        ));
    }
    for line in alerts(&record) {
        log(&format!("github verify-job: {line}"));
    }
    match write_record(store, &record) {
        Ok(()) => {
            log(&format!(
                "github verify-job: hosted/{VERIFY_RECORD} written for nonce {}: {}",
                record.nonce,
                if record.passed { "passed" } else { "failed" }
            ));
            if record.passed {
                EXIT_PASSED
            } else {
                EXIT_FAILED
            }
        }
        Err(error) => {
            log(&format!(
                "github verify-job: hosted/{VERIFY_RECORD} could not be written: {error}"
            ));
            EXIT_NO_RECORD
        }
    }
}

/// The nonce of `--nonce <nonce>` in the arguments after `verify-job`.
pub fn parse_nonce(args: &[String]) -> Result<String, String> {
    let mut nonce = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--nonce" => nonce = rest.next().cloned(),
            other => {
                return Err(format!(
                    "github verify-job: unknown argument {other}; try --nonce <nonce>"
                ));
            }
        }
    }
    nonce
        .filter(|nonce| !nonce.trim().is_empty())
        .ok_or_else(|| "github verify-job needs --nonce <nonce>".to_string())
}

// ---- the window's half ----

/// Whether every file of `files` bound for the host is on `git_ref` of `host` as generated. A file
/// that is missing is not there yet; a failed read is an error.
pub fn files_on_host(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    git_ref: &str,
    files: &[GeneratedFile],
) -> Result<bool, ForgeError> {
    for file in files
        .iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
    {
        match forge.file_view(call, host, &file.path, git_ref) {
            Ok(found) if found.text == file.content || bodies_match(&found.text, &file.content) => {
            }
            Ok(_) | Err(ForgeError::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// What the window's wait for the files to land on the host found.
#[derive(Debug)]
pub enum FilesWait {
    /// Every file is on the host as generated.
    OnHost,
    /// They were not all there within the limit (a pull request not merged yet, a landing still
    /// queued, or a set up that failed).
    TimedOut,
    /// A read of the host failed.
    Failed(ForgeError),
}

/// Asks `on_host` (a [`files_on_host`] call) every `poll` until it says every file is there, or
/// `limit` passed. A failed read ends the wait.
pub fn wait_for_files(
    on_host: &mut dyn FnMut() -> Result<bool, ForgeError>,
    clock: &dyn JobClock,
    poll: Duration,
    limit: Duration,
) -> FilesWait {
    let started = clock.now();
    loop {
        match on_host() {
            Ok(true) => return FilesWait::OnHost,
            Ok(false) => {}
            Err(error) => return FilesWait::Failed(error),
        }
        if clock.now().saturating_sub(started) >= limit {
            return FilesWait::TimedOut;
        }
        clock.sleep(poll);
    }
}

/// Dispatches `bongos-verify.yml` on `git_ref` of `host` with `nonce`.
pub fn start_verify(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    git_ref: &str,
    nonce: &str,
) -> Result<(), ForgeError> {
    forge.workflow_dispatch(
        call,
        host,
        VERIFY_WORKFLOW,
        git_ref,
        &[(NONCE_INPUT.to_string(), nonce.to_string())],
    )
}

/// What the window's wait for its verify found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyWait {
    /// The record of this nonce.
    Done(VerifyRecord),
    /// No record of this nonce came within the limit.
    TimedOut,
}

/// Reads `hosted/verify` through `read` every `poll` until it holds the record of `nonce`, or
/// `limit` passed. A record of another nonce and a failed read are waited past.
pub fn wait_for_verify(
    read: &mut dyn FnMut() -> Result<Option<String>, String>,
    nonce: &str,
    clock: &dyn JobClock,
    poll: Duration,
    limit: Duration,
) -> VerifyWait {
    let started = clock.now();
    loop {
        if let Ok(Some(body)) = read()
            && let Some(record) = VerifyRecord::for_nonce(&body, nonce)
        {
            return VerifyWait::Done(record);
        }
        if clock.now().saturating_sub(started) >= limit {
            return VerifyWait::TimedOut;
        }
        clock.sleep(poll);
    }
}

/// The lines a window shows for its verify.
pub fn wait_lines(wait: &VerifyWait) -> Vec<String> {
    match wait {
        VerifyWait::TimedOut => vec![
            "verify: PENDING, no record of this verify yet; the verify job may still be running; \
             github: status and github: switch accept the record when it lands"
                .to_string(),
        ],
        VerifyWait::Done(record) => {
            let mut lines = vec![format!(
                "verify: {}",
                if record.passed {
                    "passed; dispatch may be turned on"
                } else {
                    "FAILED; dispatch cannot be turned on"
                }
            )];
            lines.extend(record.checks.iter().map(|check| {
                format!(
                    "  {}: {}, {}",
                    check.name,
                    if check.passed { "passed" } else { "FAILED" },
                    check.reason
                )
            }));
            lines
        }
    }
}
