//! The wait after `github: set up`: for the workflow files to be on the host's default branch (a
//! pull request merged, a queued landing done), then a dispatch of `bongos-verify.yml` with a nonce
//! of its own and a wait for the `hosted/verify` record of that nonce. UI-free: the set up session
//! of the window and of the setup command calls [`after_set_up_outcome`].
//!
//! Both waits are bounded by [`VerifyTimes`], and a clock the caller gives, so a test never
//! sleeps. A wait that runs out ends with `verify: PENDING, dispatched with nonce <nonce>; the verify job is
//! still running ...`; so does
//! a run with `no_wait`, which dispatches and does not wait. A dispatch that keeps failing, or a
//! read of the host that keeps failing, ends `verify: FAILED, ...`. Every `verify: <label>, ...`
//! line takes its label from [`VerifyKind::label`].

use std::time::{Duration, Instant};

use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted_model::generate::GeneratedFile;

use crate::job::JobClock;
use crate::retry::{BACKOFF, is_transient};
use crate::verify_job::{
    FilesWait, VERIFY_WORKFLOW, VerifyWait, files_on_host, start_verify, wait_for_files,
    wait_for_verify, wait_lines,
};

/// How many times the dispatch of the verify workflow is tried in all.
pub const DISPATCH_ATTEMPTS: u32 = 3;

/// How long past the verify job's own timeout the wait goes: the job may queue first, and the
/// record is written when the job ends.
pub const VERIFY_WAIT_MARGIN_SECONDS: u32 = 600;

/// The `timing.verify_minutes` of the generated verify job when nothing says otherwise.
fn default_verify_minutes() -> u32 {
    bongos_hosted_model::Timing::default().verify_minutes
}

/// How long to wait for the verify record: `override_seconds` when given, else the verify job's
/// own timeout (`verify_minutes`) and [`VERIFY_WAIT_MARGIN_SECONDS`].
pub fn verify_wait_seconds(verify_minutes: u32, override_seconds: Option<u32>) -> u32 {
    override_seconds.unwrap_or_else(|| {
        verify_minutes
            .saturating_mul(60)
            .saturating_add(VERIFY_WAIT_MARGIN_SECONDS)
    })
}

/// How long each wait lasts and how often it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifyTimes {
    pub files_poll: Duration,
    pub files_limit: Duration,
    pub verify_poll: Duration,
    pub verify_limit: Duration,
    /// The setting `verify_wait_seconds`, when one is given: it wins over the verify job's timeout.
    pub verify_override: Option<Duration>,
}

impl VerifyTimes {
    /// The times with an explicit wait for the verify record. A poll of zero is read as one second.
    pub fn from_seconds(files_wait: u32, verify_wait: u32, poll: u32) -> Self {
        Self::from_settings(files_wait, Some(verify_wait), poll)
    }

    /// The times of the setup settings: how long to wait for the files, an optional override of
    /// how long to wait for the verify record, and how often to read. Without an override the
    /// wait for the record comes from the verify job's timeout ([`Self::with_verify_minutes`]).
    pub fn from_settings(files_wait: u32, verify_wait: Option<u32>, poll: u32) -> Self {
        let poll = Duration::from_secs(u64::from(poll.max(1)));
        Self {
            files_poll: poll,
            files_limit: Duration::from_secs(u64::from(files_wait)),
            verify_poll: poll,
            verify_limit: Duration::from_secs(u64::from(verify_wait_seconds(
                default_verify_minutes(),
                verify_wait,
            ))),
            verify_override: verify_wait.map(|seconds| Duration::from_secs(u64::from(seconds))),
        }
    }

    /// The same times with the wait for the record set from the verify job's timeout, unless an
    /// override was given.
    pub fn with_verify_minutes(mut self, verify_minutes: u32) -> Self {
        self.verify_limit = self
            .verify_override
            .unwrap_or(Duration::from_secs(u64::from(verify_wait_seconds(
                verify_minutes,
                None,
            ))));
        self
    }
}

impl Default for VerifyTimes {
    /// 600 seconds for the files, the verify job's 60 minutes and the margin for the record, a
    /// poll every 10.
    fn default() -> Self {
        Self::from_settings(600, None, 10)
    }
}

/// The real clock of a wait: monotonic time and a blocking sleep.
pub struct RealClock {
    start: Instant,
}

impl RealClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl JobClock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// A nonce no other verify shares: 128 bits from the thread random generator, which is a CSPRNG
/// seeded from the operating system.
pub fn new_nonce() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// The line shown when the files did not land on the host within the limit.
pub fn files_not_landed_line(host: &RepoRef) -> String {
    format!(
        "verify: {}, the workflow files are not on the default branch of {host} yet; \
         run github: set up again once the pull request is merged (or the landing is done)",
        VerifyKind::NotStarted.label()
    )
}

/// The line that ends a verify whose record has not come: it was dispatched with `nonce`, and
/// its job is still running (at `run_url` when known).
pub fn pending_line(nonce: &str, run_url: Option<&str>) -> String {
    let run = run_url.map_or_else(String::new, |url| format!(" ({url})"));
    format!(
        "verify: {}, dispatched with nonce {nonce}; the verify job is still running{run}; \
         github: status and github: switch accept the record when it lands",
        VerifyKind::Pending.label()
    )
}

/// The run of the verify dispatched with `nonce`: the run named `bongos verify <nonce>`, if the
/// host lists it. Never an error: the link is only a help.
fn verify_run_url(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    nonce: &str,
) -> Option<String> {
    let name = format!("bongos verify {nonce}");
    forge
        .runs_list(call, host, VERIFY_WORKFLOW, 20)
        .ok()?
        .into_iter()
        .find(|run| run.name == name)
        .map(|run| run.url)
}

/// What one wait does.
pub struct WaitOptions<'a> {
    pub times: &'a VerifyTimes,
    pub nonce: &'a str,
    /// Dispatch the verify workflow and stop: no wait for the files or for the record.
    pub no_wait: bool,
}

/// How a wait after set up ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyKind {
    /// The record of this nonce came; `passed` is what it says.
    Verified { passed: bool },
    /// Dispatched, and no record of the nonce yet (the limit ran out, or `no_wait`).
    Pending,
    /// The files never landed on the host's default branch; nothing was dispatched.
    NotStarted,
    /// The dispatch kept failing, so nothing is running.
    DispatchFailed,
    /// A read of the host failed, and kept failing.
    Failed,
    /// An offline rule refused, before any read of the host.
    Refused,
}

impl VerifyKind {
    /// The word every `verify: <label>, ...` line starts with.
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified { passed: true } => "passed",
            Self::Verified { passed: false } | Self::DispatchFailed | Self::Failed => "FAILED",
            Self::Pending => "PENDING",
            Self::NotStarted => "NOT STARTED",
            Self::Refused => "REFUSED",
        }
    }
}

/// The ending of a wait after set up, with the lines it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub kind: VerifyKind,
    pub lines: Vec<String>,
}

/// How many times a read of the host (its default branch, its files) is tried in all when it
/// fails transiently (offline, rate limited); any other failure ends the wait at once.
pub const READ_ATTEMPTS: u32 = 3;

/// After set up: waits for every host file to be on the host's default branch as generated, then
/// dispatches the verify workflow with `options.nonce` and waits for its record, and says how the
/// wait ended. `read_record` reads `hosted/verify`; `clock` times both waits. A transient failure
/// of a read of the host is tried [`READ_ATTEMPTS`] times in all. Blocks.
pub fn after_set_up_outcome(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    files: &[GeneratedFile],
    read_record: &mut dyn FnMut() -> Result<Option<String>, String>,
    clock: &dyn JobClock,
    options: &WaitOptions<'_>,
) -> VerifyOutcome {
    let WaitOptions {
        times,
        nonce,
        no_wait,
    } = options;
    let ended = |kind, lines| VerifyOutcome { kind, lines };
    let mut attempt = 1;
    let git_ref = loop {
        match forge.repo_view(call, host) {
            Ok(info) => break info.default_branch,
            Err(error) if is_transient(&error) && attempt < READ_ATTEMPTS => {
                clock.sleep(BACKOFF * attempt);
                attempt += 1;
            }
            Err(error) => {
                return ended(
                    VerifyKind::Failed,
                    vec![format!(
                        "verify: {}, reading the default branch of {host}: {error}",
                        VerifyKind::Failed.label()
                    )],
                );
            }
        }
    };
    if !no_wait {
        let mut attempt = 1;
        let started = clock.now();
        loop {
            // One deadline for all the tries: a retry waits only for what is left of the limit.
            let remaining = times
                .files_limit
                .saturating_sub(clock.now().saturating_sub(started));
            let mut on_host = || files_on_host(forge, call, host, &git_ref, files);
            match wait_for_files(&mut on_host, clock, times.files_poll, remaining) {
                FilesWait::OnHost => break,
                FilesWait::TimedOut => {
                    return ended(VerifyKind::NotStarted, vec![files_not_landed_line(host)]);
                }
                FilesWait::Failed(error) if is_transient(&error) && attempt < READ_ATTEMPTS => {
                    clock.sleep(BACKOFF * attempt);
                    attempt += 1;
                }
                FilesWait::Failed(error) => {
                    return ended(
                        VerifyKind::Failed,
                        vec![format!(
                            "verify: {}, reading the files on {host}: {error}",
                            VerifyKind::Failed.label()
                        )],
                    );
                }
            }
        }
    }
    let mut attempt = 1;
    loop {
        match start_verify(forge, call, host, &git_ref, nonce) {
            Ok(()) => break,
            Err(error) if is_transient(&error) && attempt < DISPATCH_ATTEMPTS => {
                clock.sleep(BACKOFF * attempt);
                attempt += 1;
            }
            Err(error) => {
                return ended(
                    VerifyKind::DispatchFailed,
                    vec![format!(
                        "verify: {}, bongos-verify.yml could not be dispatched on {host}: {error}",
                        VerifyKind::DispatchFailed.label()
                    )],
                );
            }
        }
    }
    let mut lines = vec![format!(
        "bongos-verify.yml dispatched on {host} ({git_ref}) with nonce {nonce}"
    )];
    if *no_wait {
        lines.push(pending_line(nonce, None));
        return ended(VerifyKind::Pending, lines);
    }
    let wait = wait_for_verify(
        read_record,
        nonce,
        clock,
        times.verify_poll,
        times.verify_limit,
    );
    match &wait {
        VerifyWait::TimedOut => {
            let url = verify_run_url(forge, call, host, nonce);
            lines.push(pending_line(nonce, url.as_deref()));
            ended(VerifyKind::Pending, lines)
        }
        VerifyWait::Done(record) => {
            lines.extend(wait_lines(&wait));
            lines.push(format!("files verified: {}", record.hashes.len()));
            ended(
                VerifyKind::Verified {
                    passed: record.passed,
                },
                lines,
            )
        }
    }
}
