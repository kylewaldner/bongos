use crate::pass_seams::ambient_actions_options;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::parts::HostedServices;
use crate::writers::{
    GiveBackEvidence, evidence_now, evidence_source_of, kind_of_engine, process_evidence_writer,
    unix_now,
};
use crate::{hosted_read_async, hosted_settings_shown};
use anyhow::{Context as _, Result, anyhow, bail};
use bongos_forge::{CallOptions, Forge as _, GhForge, RepoRef};
use bongos_hosted::evidence::Scrub;
use bongos_hosted::finish::{
    Caller, GiveBackRequest, GiveBackSeams, Held, JobOutcome, Release, parse_class,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::progress::cancel_name;
use bongos_hosted_model::generate::DEFAULT_BRANCH_ENV;
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_lanes::github_host::{
    LastRunRead, in_transaction, process_scrub, stop_facts_of, tests_scrub,
};
use bongos_lanes::hosted_support::{ClaimClass, ClaimNotes, RemoteAuthority};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use gpui::{App, Task};
use serde_json::{Value, json};

/// What `github give-back` is asked: who calls it and how the job ended.
struct GiveBackAsk {
    /// The lane kind; read from the engine id (`hosted-<kind>-<slot>`) when not given.
    kind: Option<String>,
    /// `None` for `mark-end`: only the class of the claim's release is set.
    caller: Option<Caller>,
    outcome: JobOutcome,
    pause_until: Option<u64>,
}

impl GiveBackAsk {
    fn parse(payload: &Value) -> Result<Self> {
        let kind = payload["kind"].as_str().map(str::to_string);
        let caller_word = payload["caller"].as_str().unwrap_or("start");
        let caller = match caller_word {
            "mark-end" => None,
            word => Some(
                Caller::parse(word)
                    .with_context(|| format!("github give-back: {word} is not a caller"))?,
            ),
        };
        let outcome = match payload["outcome"].as_str().unwrap_or("at-rest") {
            "at-rest" => JobOutcome::AtRest,
            "halted" => JobOutcome::Halted,
            "deferred" => JobOutcome::Deferred,
            word => JobOutcome::Ended(
                parse_class(word)
                    .with_context(|| format!("github give-back: {word} is not an end class"))?,
            ),
        };
        Ok(Self {
            kind,
            caller,
            outcome,
            pause_until: payload["until"].as_u64(),
        })
    }
}

/// One task the give-back may push: where its branch syncs, and the worktree of its live job.
struct PushTarget {
    target: bongos_work_engine::branch_sync::SyncTarget,
    branch: String,
    work: Option<bongos_work_engine::branch_sync::RunWork>,
    /// What the last snapshot of `work` must not hold: the job's documents view and writes.
    guard: bongos_work_engine::branch_sync::SnapshotGuard,
    /// The default branch the repository declares, which the changed-file record is listed
    /// against; `None` when it declares none.
    base: Option<String>,
}

/// The newest run of each of `tasks` in the engine's lifecycle, read for the stop facts.
pub fn last_runs_of(tasks: &[String], cx: &App) -> BTreeMap<String, LastRunRead> {
    let mut reads = BTreeMap::new();
    let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>() else {
        return reads;
    };
    let lifecycle = engine.lifecycle();
    for task in tasks {
        let newest = lifecycle
            .all_runs()
            .into_iter()
            .filter(|run| {
                lifecycle
                    .record(run)
                    .is_some_and(|record| record.subject.task_id() == Some(task.as_str()))
            })
            .max();
        let Some(run) = newest else { continue };
        let (Some(record), Some(state)) = (lifecycle.record(&run), lifecycle.state(&run)) else {
            continue;
        };
        let workflow = record.workflow.clone();
        reads.insert(
            task.clone(),
            LastRunRead {
                run,
                workflow,
                state,
            },
        );
    }
    reads
}

/// The state a halted or deferred job's release keeps: halted, with the owner's prepared commit
/// and finished work as the engine kept them.
pub fn kept_halted(
    kept: Option<&bongos_lanes::hosted_support::KeptState>,
) -> bongos_lanes::hosted_support::KeptState {
    bongos_lanes::hosted_support::KeptState {
        state: bongos_lanes_model::OwnerState::Halted,
        prepared_commit: kept.and_then(|kept| kept.prepared_commit.clone()),
        finished: kept.map(|kept| kept.finished.clone()).unwrap_or_default(),
        finished_todos: kept
            .map(|kept| kept.finished_todos.clone())
            .unwrap_or_default(),
    }
}

/// The give-back's seams over this engine host: everything the app gives is read before the
/// give-back runs on a thread of its own, where each call blocks on the store, git or the forge.
/// The refresh and the dispatch of the dispatcher are asked for here and made after it, in order.
struct HostGiveBack {
    remote: RemoteAuthority,
    lane: bongos_lanes_model::LaneId,
    held: Result<Option<Held>, String>,
    /// The leaf the lane works ahead of its parent, as `held` is read.
    ahead: Result<Option<Held>, String>,
    local: Vec<String>,
    targets: BTreeMap<String, PushTarget>,
    kept: BTreeMap<String, bongos_lanes::hosted_support::KeptState>,
    max_attempts: u32,
    max_limit_ends: u32,
    max_give_backs: u32,
    waiter: bongos_lanes::hosted_support::ExecutorWaiter,
    forge: GhForge,
    call: CallOptions,
    repository: Option<RepoRef>,
    wants_refresh: bool,
    wants_dispatch: bool,
    /// The id of the hosted run this job belongs to, whose cancel record a cancel give-back
    /// deletes.
    run_id: Option<String>,
    /// The last run of each task, for [`GiveBackSeams::stop_facts`].
    last_runs: BTreeMap<String, LastRunRead>,
    /// The scrub the stop facts' failing tests go through ([`stop_facts_of`]); `None` with
    /// `github_lanes.run_reporting` off or no scrub source, and then no test is listed.
    tests_scrub: Option<Scrub>,
    /// The sink a halted or deferred job's stop is filed through; `None` while self-healing is
    /// off or no sink can be made, and then no stop is filed.
    sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    /// The project's halt and alert triggers, fired for a stop whether or not self-healing is on.
    triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    /// What the final evidence is written with; `None` while self-healing is off, and then no
    /// evidence is written.
    evidence: Option<GiveBackEvidence>,
    /// Whether the changed-file records are written (`queues.fix_scope`, read once on the app's
    /// thread through the `healing.changed_records` part).
    changed_records: bool,
    /// The tasks whose push this give-back made pushed a branch: only these get a record.
    pushed: BTreeSet<String>,
}

impl GiveBackSeams for HostGiveBack {
    fn record_changed(&mut self, task: &str) -> Result<bool, String> {
        if !self.changed_records {
            return Ok(false);
        }
        // A task with no branch in a repository with a URL, or no local branch, pushed nothing.
        let Some(push) = self.targets.get(task) else {
            return Ok(false);
        };
        if !self.pushed.contains(task) {
            return Ok(false);
        }
        write_changed_record(
            self.remote.state.as_ref(),
            self.remote.retry,
            &self.waiter,
            task,
            &push.target,
            &push.branch,
            push.base.as_deref(),
        )
    }

    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn push_evidence(&mut self, task: &str) -> Result<bool, String> {
        let Some(evidence) = self.evidence.as_ref() else {
            return Ok(false);
        };
        let scrub = evidence.scrub.as_ref().map_err(Clone::clone)?;
        evidence_now(
            &evidence.writer,
            &evidence.healing,
            evidence.now,
            evidence.sources.get(task),
            scrub,
            true,
            self.remote.state.as_ref(),
            self.remote.retry,
            evidence.waiter.as_ref(),
        )
    }

    fn stop_facts(&mut self, task: &str) -> Option<bongos_hosted_model::healing::StopFacts> {
        stop_facts_of(task, self.last_runs.get(task)?, self.tests_scrub.as_ref())
    }

    fn files_stops(&self) -> bool {
        self.sink.is_some()
    }

    fn file_stop(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<bongos_hosted_model::healing::Filed, String> {
        match self.sink.as_mut() {
            Some(sink) => sink.file(facts),
            None => Err("no stop sink".to_string()),
        }
    }

    fn halted_unheld(&mut self, task: &str) -> Result<bool, String> {
        smol::block_on(bongos_lanes::hosted_support::halted_unheld(
            self.remote.state.as_ref(),
            &bongos_lanes_model::TaskId::new(task.to_string()),
        ))
        .map_err(|error| error.to_string())
    }

    fn hold(&mut self, task: &str, item: &str) -> Result<bool, String> {
        smol::block_on(bongos_lanes::hosted_support::hold_halted(
            self.remote.state.as_ref(),
            &bongos_lanes_model::TaskId::new(task.to_string()),
            item,
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn local_tasks(&mut self) -> Vec<String> {
        self.local.clone()
    }

    fn released_usage_ends(&mut self) -> Option<u32> {
        ClaimNotes::released_usage_ends(&self.remote.engine, &self.lane)
    }

    fn held(&mut self) -> Result<Option<Held>, String> {
        self.held.clone()
    }

    fn held_ahead(&mut self) -> Result<Option<Held>, String> {
        self.ahead.clone()
    }

    fn release_ahead(&mut self, leaf: &str) -> Result<bool, String> {
        smol::block_on(bongos_lanes::hosted_support::release_work_ahead(
            self.remote.state.as_ref(),
            &self.remote.engine,
            &self.lane,
            &bongos_lanes_model::TaskId::new(leaf.to_string()),
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn push(&mut self, task: &str) -> Result<(), String> {
        // A task with no branch in a repository with a URL has nothing to push.
        let Some(push) = self.targets.get(task) else {
            return Ok(());
        };
        let ending = bongos_work_engine::branch_sync::GiveBack {
            task_id: task.to_string(),
            branch: push.branch.clone(),
            work: push.work.clone(),
            succeeded: false,
            guard: push.guard.clone(),
        };
        // A last snapshot that fails is a failed push: the claim is not released after it.
        let pushed = smol::block_on(bongos_work_engine::branch_sync::give_back_strict(
            &push.target,
            &ending,
        ))
        .map_err(|error| error.to_string())?;
        if pushed == bongos_work_engine::branch_sync::Pushed::Pushed {
            self.pushed.insert(task.to_string());
        }
        Ok(())
    }

    fn run_class(&mut self, run: &HostedRun) -> Option<EndClass> {
        let repository = self.repository.as_ref()?;
        let id = run.run_id.parse::<u64>().ok()?;
        let info = self.forge.run_view(&self.call, repository, id).ok()?;
        Some(if info.conclusion.as_deref() == Some("timed_out") {
            EndClass::JobTimeLimit
        } else {
            EndClass::RunnerLost
        })
    }

    fn set_class(&mut self, task: &str, release: Release) {
        let engine = &self.remote.engine;
        let task_id = bongos_lanes_model::TaskId::new(task.to_string());
        match release {
            Release::Note(end) => {
                let target = self
                    .targets
                    .get(task)
                    .map(|push| (push.target.clone(), push.branch.clone()));
                let task_name = task.to_string();
                let tree: bongos_lanes::hosted_support::TreeOf = std::sync::Arc::new(move || {
                    let target = target.clone();
                    let task = task_name.clone();
                    Box::pin(async move {
                        let (target, branch) = target?;
                        bongos_work_engine::branch_sync::given_back_tree(&target, &task, &branch)
                            .await
                            .inspect_err(|error| {
                                log::warn!("github: the given-back tree of {task}: {error}")
                            })
                            .ok()
                            .flatten()
                    })
                });
                ClaimNotes::clear_held_by(engine, &task_id);
                ClaimNotes::set_class(
                    engine,
                    &task_id,
                    ClaimClass {
                        end,
                        tree,
                        max_attempts: self.max_attempts,
                        max_limit_ends: self.max_limit_ends,
                        max_give_backs: self.max_give_backs,
                    },
                );
            }
            Release::KeepHalted | Release::Plain => {
                ClaimNotes::clear_class(engine, &task_id);
                ClaimNotes::clear(engine, &task_id);
                ClaimNotes::clear_held_by(engine, &task_id);
            }
            // The record's own note, read in the release's swap, names the item.
            Release::HeldByFix { item } => {
                ClaimNotes::clear_class(engine, &task_id);
                ClaimNotes::clear(engine, &task_id);
                ClaimNotes::set_held_by(engine, &task_id, item);
            }
        }
    }

    fn release(&mut self, task: &str, release: Release) -> Result<bool, String> {
        let task_id = bongos_lanes_model::TaskId::new(task.to_string());
        let kept = match release {
            Release::KeepHalted | Release::HeldByFix { .. } => {
                Some(kept_halted(self.kept.get(task)))
            }
            Release::Note(_) | Release::Plain => self.kept.get(task).cloned(),
        };
        smol::block_on(bongos_lanes::hosted_support::release_claim(
            self.remote.state.as_ref(),
            &self.remote.engine,
            &self.lane,
            &task_id,
            kept.as_ref(),
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn delete_cancel(&mut self) -> Result<bool, String> {
        let Some(run_id) = self.run_id.clone() else {
            return Ok(false);
        };
        let key = RecordKey::Hosted(cancel_name(&run_id));
        let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
            self.remote.state.as_ref(),
            std::slice::from_ref(&key),
            |fresh| match fresh.get(&key) {
                None => bongos_project_repo::Decision::GiveUp,
                Some(record) => {
                    bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                        key: key.clone(),
                        expected: Some(record.version.clone()),
                        body: None,
                    }])
                }
            },
            self.remote.retry,
            &self.waiter,
        ))
        .map_err(|error| error.to_string())?;
        Ok(matches!(
            outcome,
            bongos_project_repo::SwapOutcome::Written(_)
        ))
    }

    fn write_pause(&mut self, pause: bongos_hosted::dispatch::PauseRecord) -> Result<bool, String> {
        write_pause_on(
            self.remote.state.as_ref(),
            pause,
            self.remote.retry,
            &self.waiter,
        )
    }

    fn refresh(&mut self) -> Result<(), String> {
        self.wants_refresh = true;
        Ok(())
    }

    fn dispatch_dispatcher(&mut self) -> Result<(), String> {
        self.wants_dispatch = true;
        Ok(())
    }
}

/// Writes `pause` as `hosted/pause` on `state` unless a pause until then or later is there; a
/// pause it extends keeps its `since`. Whether it wrote.
pub fn write_pause_on(
    state: &dyn bongos_project_repo::SharedState,
    pause: bongos_hosted::dispatch::PauseRecord,
    retry: bongos_project_repo_model::authority::RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
) -> Result<bool, String> {
    use bongos_hosted::dispatch::{PAUSE_RECORD, PauseRecord};
    let key = RecordKey::Hosted(PAUSE_RECORD.to_string());
    let mut failed = None;
    let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let record = fresh.get(&key);
            let existing =
                record.and_then(|record| toml::from_str::<PauseRecord>(&record.body).ok());
            if existing
                .as_ref()
                .is_some_and(|existing| existing.until >= pause.until)
            {
                return bongos_project_repo::Decision::GiveUp;
            }
            let written = PauseRecord {
                since: existing.and_then(|existing| existing.since).or(pause.since),
                ..pause.clone()
            };
            match toml::to_string(&written) {
                Ok(body) => {
                    bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                        key: key.clone(),
                        expected: record.map(|record| record.version.clone()),
                        body: Some(body),
                    }])
                }
                Err(error) => {
                    failed = Some(error.to_string());
                    bongos_project_repo::Decision::GiveUp
                }
            }
        },
        retry,
        waiter,
    ))
    .map_err(|error| error.to_string())?;
    if let Some(error) = failed {
        return Err(error);
    }
    Ok(matches!(
        outcome,
        bongos_project_repo::SwapOutcome::Written(_)
    ))
}

/// The tries of the changed-file record's swap: the first, then one more after a lost swap
/// (with a fresh read); no more.
const CHANGED_RECORD_RETRIES: u32 = 1;

/// Writes `hosted/changed-<task>`: the names `branch` changed since its merge base with the
/// default branch (`base`, as [`bongos_work_engine::branch_sync::changed_since_base`] reads
/// it), at the version read in one swap. A swap lost to another writer reads again and tries
/// once more, never more. A record that already says the same is left alone (`Ok(false)`). A
/// failed diff or write is the error, for the give-back to report.
pub fn write_changed_record(
    state: &dyn bongos_project_repo::SharedState,
    retry: RetryPolicy,
    waiter: &dyn bongos_project_repo::RetryWaiter,
    task: &str,
    target: &bongos_work_engine::branch_sync::SyncTarget,
    branch: &str,
    base: Option<&str>,
) -> Result<bool, String> {
    use bongos_hosted_model::changed::{ChangedRecord, changed_key};
    let (head, names) = smol::block_on(bongos_work_engine::branch_sync::changed_since_base(
        target, branch, base,
    ))
    .map_err(|error| format!("the changed names could not be listed: {error}"))?;
    let record = ChangedRecord::new(task, head, names);
    let body = record.to_body()?;
    let key = changed_key(task);
    let policy = RetryPolicy {
        max: CHANGED_RECORD_RETRIES,
        ..retry
    };
    let outcome = smol::block_on(bongos_project_repo::swap_with_retry(
        state,
        std::slice::from_ref(&key),
        |fresh| {
            let current = fresh.get(&key);
            if current.is_some_and(|current| current.body == body) {
                return bongos_project_repo::Decision::GiveUp;
            }
            bongos_project_repo::Decision::Writes(vec![bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: current.map(|current| current.version.clone()),
                body: Some(body.clone()),
            }])
        },
        policy,
        waiter,
    ))
    .map_err(|error| error.to_string())?;
    Ok(matches!(
        outcome,
        bongos_project_repo::SwapOutcome::Written(_)
    ))
}

/// The give-back over this host's seams for a claim already read, with no task branch to push
/// and no forge to ask: what the give-back verb runs, past what it reads from the app.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn give_back_over(
    remote: RemoteAuthority,
    lane: bongos_lanes_model::LaneId,
    held: Result<Option<Held>, String>,
    kept: BTreeMap<String, bongos_lanes::hosted_support::KeptState>,
    last_runs: BTreeMap<String, LastRunRead>,
    tests_scrub: Option<Scrub>,
    sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    evidence: Option<GiveBackEvidence>,
    waiter: bongos_lanes::hosted_support::ExecutorWaiter,
    request: &GiveBackRequest,
) -> Result<bongos_hosted::finish::GaveBack, bongos_hosted::finish::GiveBackError> {
    let mut seams = HostGiveBack {
        remote,
        lane,
        held,
        ahead: Ok(None),
        local: Vec::new(),
        targets: BTreeMap::new(),
        kept,
        max_attempts: 3,
        max_limit_ends: 6,
        max_give_backs: 3,
        waiter,
        forge: GhForge::new(),
        call: ambient_actions_options(),
        repository: None,
        wants_refresh: false,
        wants_dispatch: false,
        run_id: None,
        last_runs,
        tests_scrub,
        sink,
        triggers,
        evidence,
        changed_records: false,
        pushed: BTreeSet::new(),
    };
    bongos_hosted::finish::give_back(&mut seams, request)
}

/// [`GiveBackSeams::record_changed`] over this host's seams for `task`, pushed to `target`'s
/// `branch`, with the changed-file records on or off: what the give-back asks once the push
/// succeeded.
#[cfg(test)]
pub fn record_changed_over(
    remote: RemoteAuthority,
    task: &str,
    target: bongos_work_engine::branch_sync::SyncTarget,
    branch: &str,
    changed_records: bool,
    waiter: bongos_lanes::hosted_support::ExecutorWaiter,
) -> Result<bool, String> {
    let push = PushTarget {
        target,
        branch: branch.to_string(),
        work: None,
        guard: bongos_lanes::hosted_support::snapshot_guard_of(None),
        base: None,
    };
    let mut seams = HostGiveBack {
        remote,
        lane: bongos_lanes_model::LaneId::parse("build-1").expect("a lane id"),
        held: Ok(None),
        ahead: Ok(None),
        local: Vec::new(),
        targets: BTreeMap::from([(task.to_string(), push)]),
        kept: BTreeMap::new(),
        max_attempts: 3,
        max_limit_ends: 6,
        max_give_backs: 3,
        waiter,
        forge: GhForge::new(),
        call: ambient_actions_options(),
        repository: None,
        wants_refresh: false,
        wants_dispatch: false,
        run_id: None,
        last_runs: BTreeMap::new(),
        tests_scrub: None,
        sink: None,
        triggers: Box::new(bongos_hosted_model::healing::NoStopTriggers),
        evidence: None,
        changed_records,
        pushed: BTreeSet::from([task.to_string()]),
    };
    seams.record_changed(task)
}

/// `github give-back`: [`bongos_hosted::finish::give_back`] for this engine's one lane (the job's
/// start, its end, `github finish`), or with caller `mark-end` only the class of the claim's
/// release ([`bongos_hosted::finish::mark_end`]), set before the job's deadline cancels its run.
/// It needs no lane to run: the claim is read from the remote, and a task's work is pushed by git
/// alone.
pub fn give_back(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let ask = match GiveBackAsk::parse(&payload) {
        Ok(ask) => ask,
        Err(error) => return Task::ready(Err(error)),
    };
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let runner = bongos_lanes::hosted_support::EngineScope::current(cx).runner;
    let run = HostedRun::from_env();
    let executor = cx.background_executor().clone();
    let local_state = repo
        .state()
        .map(|state| state.read(bongos_lanes::hosted_support::read_pick_state));
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": "no shared state: nothing to give back" }));
        };
        let kind = ask
            .kind
            .clone()
            .or_else(|| kind_of_engine(remote.engine.as_str()))
            .with_context(|| format!("{} is not a hosted engine; name --kind", remote.engine))?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let local_state = match local_state {
            Some(Ok(read)) => Some(read.state),
            Some(Err(error)) => {
                log::warn!("github give-back: the lanes' state: {error:#}");
                None
            }
            None => None,
        };
        let state = local_state.clone().unwrap_or_default();
        let held = bongos_lanes::hosted_support::lane_holding(
            remote.state.as_ref(),
            &remote.engine,
            &lane,
        )
        .await
        .map_err(|error| error.to_string())
        .map(|held| {
            held.map(|(task, claim)| {
                let succeeded = state
                    .owners
                    .get(&task)
                    .is_some_and(|owner| owner.state == bongos_lanes_model::OwnerState::Done);
                let this_run =
                    runner.is_none() || run.is_none() || claim.run.as_ref() == run.as_ref();
                Held {
                    task: task.0,
                    usage_ends: claim.note.as_ref().map_or(0, |note| note.usage_ends),
                    run: claim.run,
                    this_run,
                    succeeded,
                }
            })
        });
        let local: Vec<String> = state
            .lanes
            .get(&lane)
            .and_then(|record| record.job.as_ref())
            .and_then(|job| match &job.subject {
                bongos_lanes_model::RunSubject::Task(task) => Some(task.0.clone()),
                bongos_lanes_model::RunSubject::Other(_) => None,
            })
            .into_iter()
            .collect();
        // The run of the lane's own job: its record's directory holds its documents view.
        let local_run: Option<String> = state
            .lanes
            .get(&lane)
            .and_then(|record| record.job.as_ref())
            .map(|job| job.run_id.clone());
        // The leaf the lane works ahead of its parent, if any: its branch is pushed and its
        // record released as a task claim is.
        let ahead = bongos_lanes::hosted_support::lane_holding_ahead(
            remote.state.as_ref(),
            &remote.engine,
            &lane,
        )
        .await
        .map_err(|error| error.to_string())
        .map(|ahead| {
            ahead.map(|(leaf, claim)| {
                let this_run =
                    runner.is_none() || run.is_none() || claim.run.as_ref() == run.as_ref();
                Held {
                    task: leaf.0,
                    run: claim.run,
                    this_run,
                    succeeded: false,
                    usage_ends: 0,
                }
            })
        });
        let mut tasks = local.clone();
        if let Ok(Some(held)) = &held {
            tasks.push(held.task.clone());
        }
        if let Ok(Some(ahead)) = &ahead
            && !tasks.contains(&ahead.task)
        {
            tasks.push(ahead.task.clone());
        }
        let settings = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default();
        let project = repo.location().id.clone();
        let (targets, kept) = cx.update(|cx| {
            let mut targets = BTreeMap::new();
            let mut kept = BTreeMap::new();
            // The graph only confirms a done owner: finished work whose owner is done is
            // released marked done (left to merge); with no owner nothing is marked.
            let graph = bongos_work_engine::WorkStore::global(cx)
                .and_then(|store| store.read(cx).snapshot())
                .and_then(|tree| {
                    bongos_lanes_model::from_work_tree(
                        &tree,
                        &project,
                        &bongos_lanes::hosted_support::live_facts(&tree, cx),
                    )
                });
            for task in &tasks {
                let id = bongos_lanes_model::TaskId::new(task.clone());
                if let Some(owner_kept) = bongos_lanes::hosted_support::KeptState::at_release(
                    state.owners.get(&id),
                    graph.as_ref(),
                    &id,
                ) {
                    kept.insert(task.clone(), owner_kept);
                }
                let Some((target, branch)) =
                    bongos_work_engine::branch_sync::task_target(task, true, cx)
                else {
                    continue;
                };
                let is_local = local.contains(task);
                let work = is_local
                    .then(|| bongos_lanes::hosted_support::job_work(&lane, cx))
                    .flatten();
                let run_dir = local_run.as_deref().filter(|_| is_local).and_then(|run| {
                    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
                    let dir = engine.lifecycle().run_dir(run)?.to_path_buf();
                    Some(dir)
                });
                let guard = match (&work, local_run.as_deref()) {
                    (Some(_), Some(run)) => {
                        bongos_lanes::hosted_support::give_back_guard(run, run_dir.as_deref())
                    }
                    (Some(_), None) => {
                        log::warn!(
                            "github: a give-back of the lane's job has no run; its snapshot \
                             guards no documents"
                        );
                        bongos_lanes::hosted_support::snapshot_guard_of(None)
                    }
                    (None, _) => {
                        bongos_lanes::hosted_support::snapshot_guard_of(run_dir.as_deref())
                    }
                };
                let base = bongos_work_engine::branch_sync::task_default_branch(task, cx);
                targets.insert(
                    task.clone(),
                    PushTarget {
                        target,
                        branch,
                        work,
                        guard,
                        base,
                    },
                );
            }
            (targets, kept)
        });
        let last_runs = cx.update(|cx| last_runs_of(&tasks, cx));
        let tests_scrub = cx.update(|cx| tests_scrub(cx));
        // Stops are filed only with self-healing on; off, no sink is even asked for.
        let sink = if settings.self_healing.enabled {
            cx.update(|cx| {
                let stop_sink = HostedServices::get(cx).parts.healing.stop_sink.clone();
                stop_sink(
                    &project,
                    &settings.self_healing,
                    settings.approvals.unattended,
                    cx,
                )
            })
        } else {
            None
        };
        // The project's own halt and alert triggers fire on or off.
        let triggers = cx.update(|cx| {
            let stop_triggers = HostedServices::get(cx).parts.healing.stop_triggers.clone();
            stop_triggers(&project, cx)
        });
        // The final evidence is written only with self-healing on; off, no run is even read.
        let evidence = if settings.self_healing.enabled {
            let sources = cx.update(|cx| {
                last_runs
                    .iter()
                    .filter_map(|(task, last)| {
                        evidence_source_of(&last.run, cx).map(|source| (task.clone(), source))
                    })
                    .collect()
            });
            Some(GiveBackEvidence {
                writer: process_evidence_writer(),
                healing: settings.self_healing.clone(),
                sources,
                scrub: process_scrub(),
                now: unix_now(),
                waiter: Arc::new(bongos_lanes::hosted_support::ExecutorWaiter::new(
                    executor.clone(),
                )),
            })
        } else {
            None
        };
        let repository = std::env::var("GITHUB_REPOSITORY")
            .ok()
            .and_then(|slug| RepoRef::parse(&slug));
        // Asked once here, on the app's thread; the seam reads only the answer.
        let changed_records = cx.update(|cx| {
            let changed_records = HostedServices::get(cx)
                .parts
                .healing
                .changed_records
                .clone();
            changed_records(cx)
        });
        let mut seams = HostGiveBack {
            changed_records,
            pushed: BTreeSet::new(),
            evidence,
            last_runs,
            tests_scrub,
            remote,
            lane,
            held,
            ahead,
            local,
            targets,
            kept,
            max_attempts: settings.timing.max_attempts,
            max_limit_ends: settings.timing.max_limit_ends,
            max_give_backs: settings.timing.max_give_backs,
            waiter: bongos_lanes::hosted_support::ExecutorWaiter::new(executor),
            forge: GhForge::new(),
            call: ambient_actions_options(),
            repository: repository.clone(),
            wants_refresh: false,
            wants_dispatch: false,
            run_id: run.as_ref().map(|run| run.run_id.clone()),
            sink,
            triggers,
        };
        let request = ask.caller.map(|caller| GiveBackRequest {
            caller,
            outcome: ask.outcome,
            pause_until: ask.pause_until,
            now: unix_now(),
            no_reset_pause_minutes: settings.timing.no_reset_pause_minutes,
            max_pause_minutes: settings.timing.max_pause_minutes,
        });
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let answer = match (&request, ask.outcome) {
                (Some(request), _) => bongos_hosted::finish::give_back(&mut seams, request)
                    .map(|done| done.text())
                    .map_err(|error| error.to_string()),
                (None, JobOutcome::Ended(class)) => {
                    bongos_hosted::finish::mark_end(&mut seams, class, ask.pause_until).map(
                        |task| {
                            if task.is_some() {
                                "the end class of the claim's release is set".to_string()
                            } else {
                                "no claim to set an end class for".to_string()
                            }
                        },
                    )
                }
                (None, _) => Err("github give-back mark-end needs an end class".to_string()),
            };
            tx.send((answer, seams.wants_refresh, seams.wants_dispatch))
                .ok();
        });
        let (answer, wants_refresh, wants_dispatch) = rx
            .await
            .map_err(|_| anyhow!("the give-back ended without an answer"))?;
        let mut message = answer.map_err(|error| anyhow!(error))?;
        if wants_refresh && let Some(system) = repo.opened_authority() {
            if let Err(error) = system.refresh().await {
                message.push_str(&format!("; the refresh failed: {error:#}"));
            }
        }
        if wants_dispatch {
            match dispatch_dispatcher(repository).await {
                Ok(()) => message.push_str("; dispatched the dispatcher"),
                Err(error) => {
                    message.push_str(&format!("; the dispatcher was not dispatched: {error}"))
                }
            }
        }
        Ok(json!({ "message": message }))
    })
}

/// Dispatches the dispatcher workflow on the default branch of the repository the workflows run
/// in, so its next pass does not wait for the timer.
async fn dispatch_dispatcher(repository: Option<RepoRef>) -> Result<(), String> {
    let repository =
        repository.ok_or_else(|| "the repository the workflows run in is not known".to_string())?;
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let forge = GhForge::new();
        let call = ambient_actions_options();
        let git_ref = match std::env::var(DEFAULT_BRANCH_ENV) {
            Ok(branch) if !branch.is_empty() => Ok(branch),
            _ => forge
                .repo_view(&call, &repository)
                .map(|info| info.default_branch)
                .map_err(|error| error.to_string()),
        };
        let file = bongos_hosted_model::generate::DISPATCH_FILE
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let result = git_ref.and_then(|git_ref| {
            forge
                .workflow_dispatch(&call, &repository, &file, &git_ref, &[])
                .map_err(|error| error.to_string())
        });
        tx.send(result).ok();
    });
    rx.await
        .map_err(|_| "the dispatch ended without an answer".to_string())?
}
