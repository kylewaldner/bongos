//! The verify after the headless set up: the same wait the window makes
//! ([`bongos_hosted::verify_wait`]), in the child that applied.
//!
//! After the apply wrote and reported, unless `--no-wait` is given, the child waits for the host
//! files on the default branch, dispatches `bongos-verify.yml` with a nonce from the operating
//! system's random source, and waits for the `hosted/verify` record of that nonce only (a record
//! of another nonce is ignored). It ends:
//!
//! - `verify: passed ...` with the checks (the record said passed): exit 0 when nothing else waits;
//! - `verify: PENDING, dispatched with nonce <n>` (the limit ran out, or `--no-wait`): exit 5;
//! - `verify: NOT STARTED, ...` (the files never landed, or the pull request that carries them is
//!   open, so nothing was waited for or dispatched): exit 5;
//! - `verify: FAILED ...` (the record said failed, the dispatch kept failing, or a read of the host
//!   kept failing): exit 1;
//! - `verify: REFUSED, ...` (an offline rule of [`bongos_hosted::offline`] refused, before any
//!   read of the host): exit 1.
//!
//! A read of the host (its default branch, its files) that fails transiently is tried
//! [`bongos_hosted::verify_wait::READ_ATTEMPTS`] times in all and then ends the wait as a failure;
//! a read of the record that fails is waited past until the limit, then the verify is pending.
//! A rerun always dispatches again: a record that verified the files the host holds now
//! ([`crate::verify::record_for_files`]) is only reported as a line (the verify also checks the
//! secrets, the runner, the tokens and the profile install), and until the record of the rerun's
//! own nonce comes the verify is pending.

use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted::job::JobClock;
use bongos_hosted::offline::{self, HostedRule, OfflineInput};
use bongos_hosted::set_up::Refusal;
use bongos_hosted::verify_wait::{
    VerifyKind, VerifyOutcome, VerifyTimes, WaitOptions, after_set_up_outcome,
    files_not_landed_line,
};
use bongos_hosted_model::generate::GeneratedFile;

use crate::verify::{host_files_now, record_for_files};

/// What the verify after set up needs besides the forge and the files.
pub struct SetUpVerify<'a> {
    pub times: VerifyTimes,
    /// The nonce this verify is dispatched with.
    pub nonce: String,
    /// Dispatch and return; no wait for the files or for the record.
    pub no_wait: bool,
    pub clock: &'a dyn JobClock,
    /// Reads the body of `hosted/verify` fresh.
    pub read_record: &'a mut dyn FnMut() -> Result<Option<String>, String>,
    /// The offline rules the verify runs before any forge read ([`offline::RULES`]).
    pub rules: &'a [HostedRule],
}

/// The line shown when a step failed or a requirement is missing: the verify was not started.
pub fn skipped_line() -> String {
    "verify: NOT STARTED, a step failed or a requirement is missing; fix it and run set up again"
        .to_string()
}

/// The lines of a verify the offline rules refuse: one per refusal.
pub fn refused_lines(refusals: &[Refusal]) -> Vec<String> {
    refusals
        .iter()
        .map(|refusal| format!("verify: REFUSED, {refusal}"))
        .collect()
}

/// The verify after set up. `open_pr` is whether a pull request that carries the host files is
/// open: they cannot be on the default branch, so no time is spent waiting for them. The offline
/// rules (`verify.rules`) over `offline` run first: any refusal ends the verify as failed before
/// a single forge call.
pub fn run_verify(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    files: &[GeneratedFile],
    open_pr: bool,
    offline: &OfflineInput<'_>,
    verify: &mut SetUpVerify<'_>,
) -> VerifyOutcome {
    let refusals = offline::refusals_with(verify.rules, offline);
    if !refusals.is_empty() {
        return VerifyOutcome {
            kind: VerifyKind::Failed,
            lines: refused_lines(&refusals),
        };
    }
    if open_pr {
        return VerifyOutcome {
            kind: VerifyKind::NotStarted,
            lines: vec![files_not_landed_line(host)],
        };
    }
    // An earlier verify of these very files is only reported: the verify also checks the secrets,
    // the runner, the tokens and the profile install, so its record says nothing of now.
    let earlier = if verify.no_wait {
        None
    } else {
        host_files_now(forge, call, host, files)
            .ok()
            .flatten()
            .and_then(|current| {
                let body = (verify.read_record)().ok().flatten()?;
                record_for_files(&body, &current)
            })
            .map(|record| {
                format!(
                    "last verify of these files: {} (nonce {})",
                    if record.passed { "passed" } else { "FAILED" },
                    record.nonce
                )
            })
    };
    let mut outcome = after_set_up_outcome(
        forge,
        call,
        host,
        files,
        &mut *verify.read_record,
        verify.clock,
        &WaitOptions {
            times: &verify.times,
            nonce: &verify.nonce,
            no_wait: verify.no_wait,
        },
    );
    if let Some(line) = earlier {
        outcome.lines.insert(0, line);
    }
    if outcome.kind == VerifyKind::DispatchFailed {
        // The window calls it pending (its record may still come); here the command says no verify
        // is running and exits 1.
        for line in &mut outcome.lines {
            *line = line.replacen("verify: PENDING, ", "verify: FAILED, ", 1);
        }
    }
    outcome
}

/// The times of the waits after set up, from the `github_lanes.setup` settings (the same mapping
/// the window makes).
pub(crate) fn verify_times(cx: &gpui::App) -> VerifyTimes {
    use settings::Settings as _;
    bongos_project_repo::GithubLanesSettings::try_get(cx).map_or_else(
        VerifyTimes::default,
        |settings| {
            let setup = &settings.setup;
            VerifyTimes::from_seconds(
                setup.files_wait_seconds,
                setup.verify_wait_seconds,
                setup.poll_seconds,
            )
        },
    )
}
