//! The decision of the warm pass: which profiles start a warm run now, as a pure function.
//!
//! The caller (the dispatcher's warm pass) gathers each warm profile's facts into a
//! [`ProfileWarm`] and a [`WarmInput`], and calls [`decide`]. Computing keys and looking up cache
//! entries costs requests, so the decision is two-phase: [`needs_keys`] says whether a profile
//! needs its keys at all (no when a warm run is live, or the tip is unchanged and the timer is
//! not due); the caller fills `keys` only for those profiles and leaves it `None` for the rest.
//! All times are unix seconds; `now` is a parameter, never read from the clock.
//!
//! A warm run is named `bongos warm <profile> <key set>` ([`parse_run_name`], [`run_name`]).

use std::collections::BTreeMap;

use crate::cache_key::{self, KeyError};

/// The hours between timed warm runs of a profile whose `[warm]` gives no `every_hours`.
pub const DEFAULT_EVERY_HOURS: u32 = 24;

/// Seconds a failed warm run of a key set holds back its retry.
pub const RETRY_DELAY_SECS: u64 = 600;

/// Failed warm runs of one key set (since the last non-failed run, within `every_hours`) after
/// which the pass stops retrying and reports.
pub const MAX_FAILED_TRIES: usize = 3;

const RUN_NAME_PREFIX: &str = "bongos warm ";

/// The name of the warm run of `profile` for `key_set`.
pub fn run_name(profile: &str, key_set: &str) -> String {
    format!("{RUN_NAME_PREFIX}{profile} {key_set}")
}

/// Reads `bongos warm <profile> <key set>` back into `(profile, key set)`; any other name
/// (other prefix, missing or extra parts, empty parts) gives `None`.
pub fn parse_run_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix(RUN_NAME_PREFIX)?;
    let (profile, key_set) = rest.split_once(' ')?;
    if profile.is_empty() || key_set.is_empty() || key_set.contains(' ') {
        return None;
    }
    Some((profile, key_set))
}

/// How a completed warm run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Succeeded,
    /// Cancelled, usually by a person: backed off like a success.
    Cancelled,
    /// Failed, timed out or ended without a known conclusion: retried after a delay.
    Failed,
}

/// A completed (finished, failed or cancelled) warm run of a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmRun {
    /// The key set in the run's name.
    pub key_set: String,
    /// When the run started, unix seconds.
    pub started_at: u64,
    /// How the run ended.
    pub outcome: RunOutcome,
}

/// One keyed cache's current key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentKey {
    pub key: String,
    /// Whether the cache has `budget = "first"` (its exact key must have an entry).
    pub first_budget: bool,
    /// Whether an entry with exactly this key exists; only read when `first_budget`.
    pub has_entry: bool,
}

/// The facts of one warm profile (one `PlanWarm`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileWarm {
    pub profile: String,
    /// `every_hours` of `[warm]`; [`DEFAULT_EVERY_HOURS`] when `None`.
    pub every_hours: Option<u32>,
    /// Whether a warm run of the profile is queued or running.
    pub live: bool,
    /// The completed warm runs of the profile, in any order.
    pub completed: Vec<WarmRun>,
    /// The tip recorded by the last pass that fully evaluated the profile.
    pub recorded_tip: Option<String>,
    /// The tip of the profile's warm repository now, or why it could not be read.
    pub current_tip: Result<String, String>,
    /// The keys of every keyed cache of the profile; `None` when the caller did not compute
    /// them (it must when [`needs_keys`] is true).
    pub keys: Option<Result<Vec<CurrentKey>, KeyError>>,
}

impl ProfileWarm {
    fn every_secs(&self) -> u64 {
        u64::from(self.every_hours.unwrap_or(DEFAULT_EVERY_HOURS)) * 3600
    }

    /// Whether a failed run started within `every_secs` of `now` and after the newest
    /// non-failed run (of any key set), so it may still need a retry.
    fn recent_failure(&self, now: u64) -> bool {
        let newest_ok = self
            .completed
            .iter()
            .filter(|run| run.outcome != RunOutcome::Failed)
            .map(|run| run.started_at)
            .max();
        self.completed.iter().any(|run| {
            run.outcome == RunOutcome::Failed
                && now.saturating_sub(run.started_at) < self.every_secs()
                && newest_ok.is_none_or(|ok| run.started_at > ok)
        })
    }

    fn timer_due(&self, now: u64) -> bool {
        let newest = self
            .completed
            .iter()
            .filter(|run| run.outcome != RunOutcome::Failed)
            .map(|run| run.started_at)
            .max();
        match newest {
            None => true,
            Some(newest) => now.saturating_sub(newest) >= self.every_secs(),
        }
    }
}

/// Everything [`decide`] reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmInput {
    pub profiles: Vec<ProfileWarm>,
    /// Jobs free for new warm runs; each start consumes one.
    pub free_jobs: u32,
    /// Unix seconds.
    pub now: u64,
}

/// A warm run to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmStart {
    pub profile: String,
    /// `first warm`, `key changed` or `timer`.
    pub reason: String,
    pub key_set: String,
}

/// The outcome of a pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WarmDecision {
    /// The runs to start, in profile order.
    pub starts: Vec<WarmStart>,
    /// Profile to the tip the caller records in the pass record (profiles fully evaluated
    /// with a readable tip; not those held back by a missing job or a key error).
    pub tips: BTreeMap<String, String>,
    /// Lines for the pass report (key errors, unreadable tips).
    pub report: Vec<String>,
}

/// Whether `decide` needs the keys (and exact entries) of this profile: no when a warm run is
/// live, or when the tip equals the recorded one and the timer is not due.
pub fn needs_keys(profile: &ProfileWarm, now: u64) -> bool {
    if profile.live {
        return false;
    }
    let unchanged = matches!(
        (&profile.recorded_tip, &profile.current_tip),
        (Some(recorded), Ok(current)) if recorded == current
    );
    !(unchanged && !profile.timer_due(now) && !profile.recent_failure(now))
}

/// Decides which profiles start a warm run.
pub fn decide(input: &WarmInput) -> WarmDecision {
    let mut out = WarmDecision::default();
    let mut free = input.free_jobs;
    for profile in &input.profiles {
        if !needs_keys(profile, input.now) {
            continue;
        }
        let tip = match &profile.current_tip {
            Ok(tip) => tip,
            Err(message) => {
                out.report.push(format!(
                    "warm `{}`: cannot read the tip: {message}",
                    profile.profile
                ));
                continue;
            }
        };
        let keys = match &profile.keys {
            Some(Ok(keys)) => keys,
            Some(Err(error)) => {
                out.report.push(error.to_string());
                continue;
            }
            None => {
                out.report.push(format!(
                    "warm `{}`: keys were not computed",
                    profile.profile
                ));
                continue;
            }
        };
        let names: Vec<&str> = keys.iter().map(|key| key.key.as_str()).collect();
        let key_set = cache_key::key_set(&names);
        let reason = if profile.completed.is_empty() && profile.recorded_tip.is_none() {
            Some("first warm")
        } else if keys.iter().any(|key| key.first_budget && !key.has_entry) {
            Some("key changed")
        } else if profile.timer_due(input.now) {
            Some("timer")
        } else {
            None
        };
        let age = |run: &WarmRun| input.now.saturating_sub(run.started_at);
        let backed_off = profile.completed.iter().any(|run| {
            run.key_set == key_set
                && run.outcome != RunOutcome::Failed
                && age(run) < profile.every_secs()
        });
        let newest_ok = profile
            .completed
            .iter()
            .filter(|run| run.key_set == key_set && run.outcome != RunOutcome::Failed)
            .map(|run| run.started_at)
            .max();
        let failed: Vec<&WarmRun> = profile
            .completed
            .iter()
            .filter(|run| {
                run.key_set == key_set
                    && run.outcome == RunOutcome::Failed
                    && age(run) < profile.every_secs()
                    && newest_ok.is_none_or(|ok| run.started_at > ok)
            })
            .collect();
        let too_soon = failed.iter().any(|run| age(run) < RETRY_DELAY_SECS);
        let given_up = failed.len() >= MAX_FAILED_TRIES;
        if reason.is_some() && given_up && !backed_off && !too_soon {
            out.report.push(format!(
                "warm `{}`: the warm run failed {} times for this key set; not retrying until it changes or {} hours pass",
                profile.profile,
                failed.len(),
                profile.every_secs() / 3600
            ));
        }
        let backed_off = backed_off || too_soon || given_up;
        let Some(reason) = reason.filter(|_| !backed_off) else {
            out.tips.insert(profile.profile.clone(), tip.clone());
            continue;
        };
        if free == 0 {
            continue;
        }
        free -= 1;
        out.tips.insert(profile.profile.clone(), tip.clone());
        out.starts.push(WarmStart {
            profile: profile.profile.clone(),
            reason: reason.to_string(),
            key_set,
        });
    }
    out
}
