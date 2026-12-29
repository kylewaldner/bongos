//! Stale honesty: the hosted part of the chart says how old it is. Hosted data is stale when the
//! last read of the remote is older than the project's refresh interval, when the remote is
//! unreachable, or when the last ledger read failed; the header then says `(stale)` and every
//! hosted running bar ends at the read time with the stale fill.

use bongos_project_repo::{AuthoritySettings, DEFAULT_REFRESH_INTERVAL_SECONDS};
use bongos_runners_model::{Header, Inputs, JobFact, RunSystem};
use gpui::App;
use settings::Settings as _;

use super::RemoteFacts;
use super::remote::RemoteReads;
use crate::source::{RunnersSource, job_fact};

/// The engines whose rows are hosted runs even without a run link.
const HOSTED_ENGINE_PREFIX: &str = "hosted-";

/// How many seconds after a read of the remote the hosted data counts as stale: the refresh
/// interval of `project_authority`.
pub(crate) fn refresh_interval_seconds(cx: &App) -> u64 {
    AuthoritySettings::try_get(cx)
        .map_or(DEFAULT_REFRESH_INTERVAL_SECONDS, |settings| {
            settings.refresh_interval_seconds
        })
        .max(1)
}

/// The hosted jobs of the last good ledger read, each with its engine.
pub(crate) fn remote_jobs(reads: &RemoteReads) -> Vec<JobFact> {
    let Some(read) = &reads.last else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for (engine, lines) in &read.engines {
        let engine = engine.to_string();
        for row in bongos_unattended::ledger::remote_jobs(lines) {
            let Some(mut fact) = job_fact(&row) else {
                continue;
            };
            if engine.starts_with(HOSTED_ENGINE_PREFIX) {
                fact.system = RunSystem::Github;
            }
            // A local run of an engine is charted from that engine's own store.
            if fact.system != RunSystem::Github {
                continue;
            }
            fact.engine = Some(engine.clone());
            jobs.push(fact);
        }
    }
    jobs
}

/// The line a failed refresh shows: the project's source note, while the remote is unreachable.
pub(crate) fn refresh_note(
    facts: Option<RemoteFacts>,
    source: &dyn RunnersSource,
    now_ms: i64,
    cx: &App,
) -> Option<String> {
    if !facts.is_some_and(|facts| facts.unreachable) {
        return None;
    }
    let now_secs = u64::try_from(now_ms.div_euclid(1000)).unwrap_or(0);
    source.lanes().source_note(now_secs, cx)
}

/// Adds the remote reads to `inputs` and `header` as of `now_ms`, and answers the staleness
/// threshold, in seconds, the runs are collected with: below zero when the data is stale anyway,
/// so every hosted running bar ends at the read time. `refresh_note` is the line of a failed
/// refresh ([`refresh_note`]).
///
/// With no read of the remote yet the hosted rows come from the store only and the age is
/// "never" (`remote_age_ms` stays `None`).
pub(crate) fn apply(
    reads: &RemoteReads,
    facts: Option<RemoteFacts>,
    interval_seconds: u64,
    refresh_note: Option<String>,
    now_ms: i64,
    inputs: &mut Inputs,
    header: &mut Header,
) -> i64 {
    let interval = i64::try_from(interval_seconds).unwrap_or(i64::MAX / 1000);
    if facts.is_none() && reads.last.is_none() && reads.error.is_none() {
        return interval;
    }
    let read_at = reads.last.as_ref().and_then(|read| read.at);
    let at_ms = facts
        .and_then(|facts| facts.at)
        .or(read_at)
        .and_then(|at| i64::try_from(at).ok())
        .map(|at| at.saturating_mul(1000));
    inputs.remote_jobs.extend(remote_jobs(reads));
    inputs.remote_read_at = at_ms;
    inputs.newest_commit = reads
        .last
        .as_ref()
        .and_then(|read| read.newest_commit)
        .and_then(|at| i64::try_from(at).ok())
        .map(|at| at.saturating_mul(1000));
    inputs.remote_error = reads.error.clone();
    header.remote_age_ms = at_ms.map(|at| (now_ms - at).max(0));
    let unreachable = facts.is_some_and(|facts| facts.unreachable);
    let old = at_ms.is_some_and(|at| now_ms - at > interval.saturating_mul(1000));
    let stale = old || unreachable || reads.error.is_some();
    header.stale = stale;
    let mut errors: Vec<String> = header.error.take().into_iter().collect();
    errors.extend(reads.error.clone());
    errors.extend(refresh_note);
    if !errors.is_empty() {
        header.error = Some(errors.join("; "));
    }
    if stale { -1 } else { interval }
}
