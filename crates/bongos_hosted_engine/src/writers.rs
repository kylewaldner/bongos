use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{hosted_read_async, hosted_settings_shown};
use anyhow::{Context as _, Result, bail};
use bongos_hosted::evidence::{
    Begin as EvidenceBegin, EvidenceInput, EvidenceWriter, Outcome as EvidenceOutcome, Scrub,
    build as build_evidence, evidence_name,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::progress::{
    Begin, Outcome, ProgressWriter, WriteResult, build as build_progress,
};
use bongos_lanes::github_host::{LastRunRead, in_transaction, process_scrub, run_reporting};
use bongos_lanes_model::Progress;
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};

/// The lane kind of a hosted engine id, `hosted-<kind>-<slot>`.
pub fn kind_of_engine(engine: &str) -> Option<String> {
    let rest = engine.strip_prefix("hosted-")?;
    let (kind, slot) = rest.rsplit_once('-')?;
    (!kind.is_empty() && slot.parse::<u32>().is_ok()).then(|| kind.to_string())
}

/// The decider of when this engine's lane progress is written, shared by the verb's calls.
pub type SharedWriter = std::sync::Mutex<Option<ProgressWriter>>;

/// The writer of this engine's lane progress; one engine, one lane, one writer per process.
pub(crate) fn process_writer() -> Arc<SharedWriter> {
    static WRITER: std::sync::OnceLock<Arc<SharedWriter>> = std::sync::OnceLock::new();
    WRITER.get_or_init(Arc::default).clone()
}

pub(crate) fn locked(writer: &SharedWriter) -> std::sync::MutexGuard<'_, Option<ProgressWriter>> {
    writer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The Unix time now, in seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A progress write the writer let begin. It ends with [`Self::finish`]; dropped without that (the
/// write panicked or its task was dropped) it ends as a failed write, so the writer never stays
/// `in flight` for good.
pub struct InFlight {
    writer: Arc<SharedWriter>,
    progress: Option<Progress>,
}

impl InFlight {
    /// The progress being written.
    fn progress(&self) -> Progress {
        self.progress.clone().unwrap_or_default()
    }

    fn finish(mut self, now: u64, result: &WriteResult) {
        if let Some(progress) = self.progress.take() {
            end_write(&self.writer, now, progress, result);
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Some(progress) = self.progress.take() {
            let result = WriteResult::Failed("the write did not finish".to_string());
            end_write(&self.writer, unix_now(), progress, &result);
        }
    }
}

pub(crate) fn end_write(writer: &SharedWriter, now: u64, progress: Progress, result: &WriteResult) {
    if let Some(writer) = locked(writer).as_mut() {
        writer.finish(now, progress, result);
    }
}

/// Asks `writer` at `now` what to do with `current` (the progress of the live run, `None` without
/// one) under the settings' `interval`: the write to make, or why none is made.
pub fn begin_write(
    writer: &Arc<SharedWriter>,
    interval: u32,
    now: u64,
    current: Option<&Progress>,
) -> Result<InFlight, Outcome> {
    let begin = {
        let mut guard = locked(writer);
        let decider = guard.get_or_insert_with(|| ProgressWriter::new(u64::from(interval)));
        decider.set_interval(u64::from(interval));
        decider.begin(now, current)
    };
    match begin {
        Begin::Skip(outcome) => Err(outcome),
        Begin::Write(progress) => Ok(InFlight {
            writer: writer.clone(),
            progress: Some(progress),
        }),
    }
}

/// What the store did with a progress write, as the writer counts it.
pub(crate) fn write_result(
    written: Result<bongos_lanes::hosted_support::ProgressWrite, impl std::fmt::Display>,
) -> WriteResult {
    match written {
        Ok(bongos_lanes::hosted_support::ProgressWrite::Written) => WriteResult::Written,
        Ok(bongos_lanes::hosted_support::ProgressWrite::BudgetSpent) => WriteResult::BudgetSpent,
        Ok(bongos_lanes::hosted_support::ProgressWrite::NoClaim) => WriteResult::NoClaim,
        Err(error) => {
            log::warn!("github: the progress write was dropped: {error}");
            WriteResult::Failed(error.to_string())
        }
    }
}

/// Runs the write `write` of the progress `flight` stands for and ends it with what it did.
pub async fn run_write<E: std::fmt::Display>(
    flight: InFlight,
    write: impl std::future::Future<Output = Result<bongos_lanes::hosted_support::ProgressWrite, E>>,
) {
    let result = write_result(write.await);
    flight.finish(unix_now(), &result);
}

/// `github progress`: publishes the progress of the lane's live run, when it is due and changed
/// (see [`bongos_hosted::progress`]). The write is one swap of the engine's own lane ref made in
/// the background, and is skipped (never queued) while the write budget is spent; this answers at
/// once with what it decided, so the driver's tick never waits for the remote.
pub fn progress(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let project = repo.location().id.clone();
    let local_state = repo
        .state()
        .map(|state| state.read(bongos_lanes::hosted_support::read_pick_state));
    let kind = payload["kind"].as_str().map(str::to_string);
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": "no shared state: no progress to publish" }));
        };
        let kind = kind
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let (job_run, work_ahead) = match local_state {
            Some(Ok(read)) => (
                read.state
                    .lanes
                    .get(&lane)
                    .and_then(|record| record.job.as_ref())
                    .map(|job| job.run_id.clone()),
                // The leaf the lane works ahead of its parent, for the Lanes view's marker.
                read.work_ahead
                    .values()
                    .find(|record| record.lane.as_ref() == Some(&lane))
                    .map(bongos_lanes_model::WorkAheadMark::of),
            ),
            _ => (None, None),
        };
        let observed = job_run.and_then(|run| {
            cx.update(|cx| {
                bongos_lanes::hosted_support::observe_hosted_progress(&project, &run, cx)
            })
        });
        let current = match observed {
            Some(bongos_lanes::hosted_support::Observed {
                mut input,
                branch,
                run,
            }) => {
                if let Some(branch) = branch {
                    input.branch_tip = bongos_lanes::hosted_support::branch_tip(
                        repo.git(),
                        &repo.location().repository,
                        &branch,
                    )
                    .await;
                }
                let mut progress = build_progress(&input);
                // The fans the run placed in hosted jobs, as the placement last saw them.
                progress.fans = cx.update(|cx| bongos_lanes::hosted_support::fans_of(&run, cx));
                progress.work_ahead = work_ahead;
                Some(progress)
            }
            None => None,
        };
        let interval = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .timing
            .progress_seconds;
        let flight = match begin_write(&process_writer(), interval, unix_now(), current.as_ref()) {
            Ok(flight) => flight,
            Err(outcome) => return Ok(json!({ "message": outcome.text() })),
        };
        // The write runs on its own: a lost swap or a spent budget is dropped, and the next
        // tick offers the newer state.
        cx.background_spawn(async move {
            let progress = flight.progress();
            run_write(
                flight,
                bongos_lanes::hosted_support::write_progress(
                    remote.state.as_ref(),
                    &remote.engine,
                    &lane,
                    &progress,
                ),
            )
            .await;
        })
        .detach();
        Ok(json!({ "message": "progress write started" }))
    })
}

/// The run an evidence record is written of, as the engine holds it: its facts and where its
/// `run.toml` and the current attempt's `events.jsonl` are.
pub struct EvidenceSource {
    pub task: String,
    pub last: LastRunRead,
    pub run_toml: Option<std::path::PathBuf>,
    pub events: Option<std::path::PathBuf>,
    /// Whether the record lists the run's failing tests (`github_lanes.run_reporting`).
    pub run_reporting: bool,
}

/// The source of the run `run` in the engine's lifecycle; `None` when the engine does not know it.
pub fn evidence_source_of(run: &str, cx: &App) -> Option<EvidenceSource> {
    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
    let lifecycle = engine.lifecycle();
    let record = lifecycle.record(run)?;
    let state = lifecycle.state(run)?;
    Some(EvidenceSource {
        task: record.subject.task_id().unwrap_or_default().to_string(),
        last: LastRunRead {
            run: run.to_string(),
            workflow: record.workflow.clone(),
            state,
        },
        run_toml: lifecycle
            .run_dir(run)
            .map(|dir| dir.join(bongos_workflow::lifecycle::RUN_FILE)),
        events: lifecycle
            .current_attempt_dir(run)
            .map(|dir| dir.join(bongos_workflow::runtime::EVENTS_FILE)),
        run_reporting: run_reporting(cx),
    })
}

/// The plain facts of `source`'s run, read now: its failure (of its end, or of a step it is held
/// on) and blocked stop item, the text of its `run.toml`, the lines of its events and, with
/// `github_lanes.run_reporting` on, the failing tests of its checks nodes. A file that cannot be
/// read is empty.
pub fn evidence_input(source: &EvidenceSource) -> EvidenceInput {
    let state = &source.last.state;
    let failure = match &state.ended {
        Some((bongos_workflow_model::record::EndState::Failed, failure)) => failure.as_ref(),
        _ => None,
    }
    .or_else(|| state.held.values().next());
    let read = |path: &Option<std::path::PathBuf>| {
        path.as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default()
    };
    EvidenceInput {
        run: source.last.run.clone(),
        workflow: source.last.workflow.clone(),
        task: source.task.clone(),
        reason: failure.map_or(String::new(), |failure| failure.reason.label().to_string()),
        class: failure.map_or(String::new(), |failure| failure.class.label().to_string()),
        failed_node: failure
            .and_then(|failure| failure.node.as_ref())
            .map_or(String::new(), ToString::to_string),
        stop_item: state
            .blocked
            .values()
            .next()
            .map_or(String::new(), |item| item.id.clone()),
        run_toml: read(&source.run_toml),
        events: read(&source.events)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect(),
        failing_tests: if source.run_reporting {
            bongos_workflow_model::failing_tests::of(state)
        } else {
            Vec::new()
        },
    }
}

/// Writes `record` as `hosted/evidence-<run>` by one swap of that key alone, at the version it
/// read: a swap lost to another writer reads again and writes again (within `retry`). A record
/// that already holds `record` is left as it is. The key is written whole or not at all, so a
/// crash between writes leaves the version before.
pub async fn write_evidence(
    state: &dyn bongos_project_repo::SharedState,
    run: &str,
    record: &str,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> WriteResult {
    let key = RecordKey::Hosted(evidence_name(run));
    let swapped = bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let held = fresh.get(&key);
            if held.is_some_and(|held| held.body == record) {
                return bongos_project_repo::Decision::GiveUp;
            }
            bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: held.map(|held| held.version.clone()),
                body: Some(record.to_string()),
            }])
        },
        retry,
        waiter,
    )
    .await;
    match swapped {
        Ok(_) => WriteResult::Written,
        Err(error) => {
            log::warn!("github: the evidence write was dropped: {error}");
            WriteResult::Failed(error.to_string())
        }
    }
}

/// The decider of when this engine's evidence is written, shared by the verb's ticks and the
/// give-back.
pub type SharedEvidence = std::sync::Mutex<Option<EvidenceWriter>>;

/// The evidence writer of this process; one engine, one lane, one writer.
pub fn process_evidence_writer() -> Arc<SharedEvidence> {
    static WRITER: std::sync::OnceLock<Arc<SharedEvidence>> = std::sync::OnceLock::new();
    WRITER.get_or_init(Arc::default).clone()
}

pub(crate) fn locked_evidence(
    writer: &SharedEvidence,
) -> std::sync::MutexGuard<'_, Option<EvidenceWriter>> {
    writer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the evidence tick says while self-healing is off.
pub const EVIDENCE_OFF: &str = bongos_hosted::evidence::OFF_TEXT;

/// An evidence write the writer let begin. It ends with [`Self::finish`]; dropped without that
/// (the write panicked or its task was dropped) it ends as a failed write, so the writer never
/// stays in flight for good.
pub struct EvidenceFlight {
    writer: Arc<SharedEvidence>,
    /// The run whose record is written.
    pub run: String,
    record: Option<String>,
}

impl EvidenceFlight {
    /// The record being written.
    pub fn record(&self) -> &str {
        self.record.as_deref().unwrap_or_default()
    }

    pub fn finish(mut self, result: &WriteResult) {
        if let Some(record) = self.record.take() {
            end_evidence(&self.writer, record, result);
        }
    }
}

impl Drop for EvidenceFlight {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            let result = WriteResult::Failed("the write did not finish".to_string());
            end_evidence(&self.writer, record, &result);
        }
    }
}

pub(crate) fn end_evidence(writer: &SharedEvidence, record: String, result: &WriteResult) {
    if let Some(writer) = locked_evidence(writer).as_mut() {
        writer.finish(record, result);
    }
}

/// Asks `writer` at `now` (Unix seconds, from the caller's clock) whether to write the evidence
/// of `source` (the live or just-ended run; `None` without one) under `healing`: the write to
/// make, or what was decided instead, as one line. Off, nothing is read or decided. Unforced, the
/// record is built only when a write is due; `force` (the give-back) skips the interval.
pub fn begin_evidence(
    writer: &Arc<SharedEvidence>,
    healing: &bongos_hosted_model::SelfHealing,
    now: u64,
    source: Option<&EvidenceSource>,
    scrub: &Scrub,
    force: bool,
) -> Result<EvidenceFlight, String> {
    if !healing.enabled {
        return Err(EVIDENCE_OFF.to_string());
    }
    let mut guard = locked_evidence(writer);
    let decider = guard.get_or_insert_with(|| EvidenceWriter::new(healing.evidence_every_minutes));
    decider.set_interval(healing.evidence_every_minutes);
    let Some(source) = source else {
        let skipped = decider.begin(now, None, force);
        return Err(match skipped {
            EvidenceBegin::Skip(outcome) => outcome.text(),
            EvidenceBegin::Write(_) => EvidenceOutcome::NoRun.text(),
        });
    };
    if !force && !decider.due(now) {
        let outcome = if decider.in_flight() {
            EvidenceOutcome::InFlight
        } else {
            EvidenceOutcome::NotDue
        };
        return Err(outcome.text());
    }
    let record = build_evidence(&evidence_input(source), scrub, healing.evidence_max_kib);
    match decider.begin(now, Some(&record), force) {
        EvidenceBegin::Skip(outcome) => Err(outcome.text()),
        EvidenceBegin::Write(record) => Ok(EvidenceFlight {
            writer: writer.clone(),
            run: source.last.run.clone(),
            record: Some(record),
        }),
    }
}

/// How many times a forced write waits (each `retry.max_delay`, through the waiter) for a tick's
/// write still in flight to finish, before it is reported as not written.
pub const FORCED_EVIDENCE_WAITS: u32 = 30;

/// [`begin_evidence`] and, when a write begins, the write through `state`, waited for: what the
/// give-back runs on its own thread. `Ok(true)` when a record was written. Forced, a tick's write
/// still in flight is waited for (at most [`FORCED_EVIDENCE_WAITS`] waits) so the final record is
/// never skipped for it; one that does not finish is an error, never `Ok(false)`.
#[allow(clippy::too_many_arguments)]
pub fn evidence_now(
    writer: &Arc<SharedEvidence>,
    healing: &bongos_hosted_model::SelfHealing,
    now: u64,
    source: Option<&EvidenceSource>,
    scrub: &Scrub,
    force: bool,
    state: &dyn bongos_project_repo::SharedState,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> Result<bool, String> {
    if force && healing.enabled {
        let in_flight = || {
            locked_evidence(writer)
                .as_ref()
                .is_some_and(EvidenceWriter::in_flight)
        };
        let mut waits = 0;
        while in_flight() {
            if waits == FORCED_EVIDENCE_WAITS {
                return Err(EvidenceOutcome::InFlight.text());
            }
            smol::block_on(waiter.wait(retry.max_delay));
            waits += 1;
        }
    }
    let flight = match begin_evidence(writer, healing, now, source, scrub, force) {
        Ok(flight) => flight,
        // A write that began again since the wait: the final record is still not written.
        Err(text) if force && text == EvidenceOutcome::InFlight.text() => return Err(text),
        Err(_) => return Ok(false),
    };
    let result = smol::block_on(write_evidence(
        state,
        &flight.run,
        flight.record(),
        retry,
        waiter,
    ));
    flight.finish(&result);
    match result {
        WriteResult::Written => Ok(true),
        WriteResult::Failed(error) => Err(error),
        other => Err(EvidenceOutcome::from(other).text()),
    }
}

/// What the give-back writes the final evidence with, read before it runs; `None` while
/// self-healing is off, and then the give-back writes none.
pub struct GiveBackEvidence {
    pub writer: Arc<SharedEvidence>,
    pub healing: bongos_hosted_model::SelfHealing,
    /// The live or just-ended run of each task, by task.
    pub sources: BTreeMap<String, EvidenceSource>,
    /// The job's scrub; an error (and then no record is written) before `github prepare` set it.
    pub scrub: Result<Scrub, String>,
    /// When the give-back runs, in Unix seconds.
    pub now: u64,
    /// Waits between the tries of a lost swap.
    pub waiter: Arc<dyn bongos_project_repo::RetryWaiter>,
}

/// `github evidence-write`: writes the evidence record of the lane's live run, when self-healing
/// is on and a write is due and changed (see [`bongos_hosted::evidence`]). The write is one swap
/// of `hosted/evidence-<run id>` made in the background; this answers at once with what it
/// decided, so the driver's tick never waits for the remote. A failed write is dropped and
/// offered again once the interval has passed.
pub fn evidence_write(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let kind = payload["kind"].as_str().map(str::to_string);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        // Off does nothing: the setting is read before the authority or the remote is.
        let healing = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .self_healing;
        if !healing.enabled {
            return Ok(json!({ "message": EVIDENCE_OFF }));
        }
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) =
            cx.update(|cx| bongos_lanes::hosted_support::remote_authority(&repo, cx))?
        else {
            return Ok(json!({ "message": "no shared state: no evidence to write" }));
        };
        let local_state = repo
            .state()
            .map(|state| state.read(bongos_lanes::hosted_support::read_pick_state));
        let scrub = match process_scrub() {
            Ok(scrub) => scrub,
            Err(text) => return Ok(json!({ "message": text })),
        };
        let kind = kind
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let job_run = match local_state {
            Some(Ok(read)) => read
                .state
                .lanes
                .get(&lane)
                .and_then(|record| record.job.as_ref())
                .map(|job| job.run_id.clone()),
            _ => None,
        };
        let source = job_run.and_then(|run| cx.update(|cx| evidence_source_of(&run, cx)));
        let flight = match begin_evidence(
            &process_evidence_writer(),
            &healing,
            unix_now(),
            source.as_ref(),
            &scrub,
            false,
        ) {
            Ok(flight) => flight,
            Err(text) => return Ok(json!({ "message": text })),
        };
        cx.background_spawn(async move {
            let waiter = bongos_lanes::hosted_support::ExecutorWaiter::new(executor);
            let result = write_evidence(
                remote.state.as_ref(),
                &flight.run,
                flight.record(),
                remote.retry,
                &waiter,
            )
            .await;
            flight.finish(&result);
        })
        .detach();
        Ok(json!({ "message": "evidence write started" }))
    })
}
