//! Environment waits: what is done about each reason, and the pure step from one recheck's
//! reading to what happens next. The caller reads the machine, the clock and the settings; nothing
//! here does any IO.

use bongos_workflow_model::{FailureReason, FailureWait, WaitAction};
use chrono::{DateTime, Duration, Utc};

/// The settings a recheck steps by (`unattended_runs.wait`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvSettings {
    /// How long between two rechecks (`wait.recheck_seconds`).
    pub recheck: Duration,
    /// How many cleanups run before a wait below its floor asks a person (`wait.cleanup_tries`).
    pub cleanup_tries: u32,
    /// The least time between two network probes of an agent (`wait.usage_retry_minutes`).
    pub network_retry: Duration,
}

impl Default for EnvSettings {
    fn default() -> Self {
        Self {
            recheck: Duration::seconds(60),
            cleanup_tries: 3,
            network_retry: Duration::minutes(15),
        }
    }
}

/// What is done about a wait for `reason` (`declared` is the declaration's `wait` of a reason
/// the workflow declares): a usage limit, the network, an MCP server and a pool wait by
/// themselves; a disk below its floor is cleaned up; anything else asks a person.
pub fn action_for(
    reason: FailureReason,
    declared: Option<FailureWait>,
    settings: &EnvSettings,
) -> WaitAction {
    let cleanup = WaitAction::Cleanup {
        tries: settings.cleanup_tries,
    };
    match reason {
        FailureReason::UsageLimit
        | FailureReason::NetworkUnavailable
        | FailureReason::McpServerUnavailable
        | FailureReason::PoolUnavailable => WaitAction::Wait,
        FailureReason::DiskBelowFloor => cleanup,
        FailureReason::ProgramDeclared => match declared {
            Some(FailureWait::Wait) => WaitAction::Wait,
            Some(FailureWait::Cleanup) => cleanup,
            Some(FailureWait::Ask) | None => WaitAction::Ask,
        },
        // A tool call ran without the policy hook: a person looks before anything runs again.
        FailureReason::PolicyUnenforced => WaitAction::Ask,
        _ => WaitAction::Ask,
    }
}

/// A wait as a recheck sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvWaitView {
    pub action: WaitAction,
    /// The cleanups that ran for it so far.
    pub cleanups: u32,
    /// Whether a cleanup can run for it at all: the run has a lane whose binding declares a
    /// `cleanup` hook.
    pub can_clean: bool,
}

/// A free-space reading below its floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorMiss {
    /// The location, as a person reads it.
    pub location: String,
    pub free: u64,
    pub floor: u64,
}

/// What one recheck read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    /// The environment is fine again.
    Fine,
    /// A disk is below its floor.
    BelowFloor(FloorMiss),
    /// Something else is still not fine, with what was read.
    Still(String),
}

/// What happens after a recheck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvStep {
    /// Check again at that time.
    RecheckAt(DateTime<Utc>),
    /// Run a cleanup, then read the free space again.
    RunCleanup,
    /// Hand it to a person, saying why; it is still rechecked.
    Ask(String),
    /// The wait is over.
    Clear,
}

/// The step after a recheck of `wait` read `observation` at `now`. A fine environment clears any
/// wait, an `Ask` one included, so a drive mounted later resumes the run with no key press. A disk
/// below its floor runs a cleanup up to `cleanup_tries` times, then asks; with no cleanup to run
/// it asks at once.
pub fn next(
    wait: &EnvWaitView,
    observation: &Observation,
    settings: &EnvSettings,
    now: DateTime<Utc>,
) -> EnvStep {
    let recheck = EnvStep::RecheckAt(now + settings.recheck);
    let miss = match observation {
        Observation::Fine => return EnvStep::Clear,
        Observation::Still(_) => return recheck,
        Observation::BelowFloor(miss) => miss,
    };
    match wait.action {
        WaitAction::Ask | WaitAction::Wait => recheck,
        WaitAction::Cleanup { tries } => {
            let tries = tries.max(1);
            if !wait.can_clean {
                EnvStep::Ask(floor_text(miss, "no cleanup hook to run"))
            } else if wait.cleanups >= tries {
                EnvStep::Ask(floor_text(
                    miss,
                    &format!("cleanup ran {} {}", wait.cleanups, times(wait.cleanups)),
                ))
            } else {
                EnvStep::RunCleanup
            }
        }
    }
}

/// The step after a cleanup ran and the free space was read again: the same as [`next`] with
/// the try counted, except that it never runs another cleanup at once (that waits for the next
/// recheck).
pub fn after_cleanup(
    wait: &EnvWaitView,
    observation: &Observation,
    settings: &EnvSettings,
    now: DateTime<Utc>,
) -> EnvStep {
    match next(wait, observation, settings, now) {
        EnvStep::RunCleanup => EnvStep::RecheckAt(now + settings.recheck),
        step => step,
    }
}

/// Whether an agent's network probe may run at `now`, the last one having run at `last`: at most
/// one every `network_retry`, since it costs tokens.
pub fn network_probe_due(
    last: Option<DateTime<Utc>>,
    settings: &EnvSettings,
    now: DateTime<Utc>,
) -> bool {
    last.is_none_or(|last| now >= last + settings.network_retry)
}

/// "disk below floor on <location>: <free> free, floor <floor>; <why>".
pub fn floor_text(miss: &FloorMiss, why: &str) -> String {
    format!(
        "disk below floor on {}: {} free, floor {}; {why}",
        miss.location,
        bytes_text(miss.free),
        bytes_text(miss.floor)
    )
}

fn times(n: u32) -> &'static str {
    if n == 1 { "time" } else { "times" }
}

/// A byte count as a person reads it: `1.5 GB`, `20 MB`, `3 KB` or `512 B` (powers of 1000, as
/// the project profile writes its floors).
pub fn bytes_text(bytes: u64) -> String {
    const KB: u64 = 1000;
    const MB: u64 = KB * 1000;
    const GB: u64 = MB * 1000;
    let scaled = |unit: u64, name: &str| {
        let whole = bytes / unit;
        let tenth = (bytes % unit) * 10 / unit;
        if tenth == 0 || whole >= 100 {
            format!("{whole} {name}")
        } else {
            format!("{whole}.{tenth} {name}")
        }
    };
    if bytes >= GB {
        scaled(GB, "GB")
    } else if bytes >= MB {
        scaled(MB, "MB")
    } else if bytes >= KB {
        scaled(KB, "KB")
    } else {
        format!("{bytes} B")
    }
}
