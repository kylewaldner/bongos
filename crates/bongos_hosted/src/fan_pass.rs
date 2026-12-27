//! The fan-out half of the dispatcher pass: the branch jobs the pass starts for the requests of
//! spread fans, and the cleanup of requests whose driver is gone.
//!
//! Each pass reads the `hosted/fan-*` records with the rest of its records. A request's indexes
//! that are `requested` or `retry` are one demand ([`demands`]), served whole or not at all by
//! the plan against `caps.fan_out` and the total; the branch jobs live now are the indexes
//! `dispatched` with no result ([`live`]). Nothing is reserved: both are derived from the records
//! each pass.
//!
//! A demand the plan starts is marked first ([`mark`]): `mark_dispatched` swapped at the version
//! the pass read, so of two passes that read one version only one marks it. Only then is one run
//! of [`FAN_FILE`] dispatched ([`dispatch`]) with the inputs `request`, `round`, `indexes` (a
//! compact JSON list) and `label`. A dispatch that fails leaves the indexes `dispatched`: the
//! driver's grace rule finds the round with no run and retries them in a new round. Before a
//! later round of a request is marked, the pass lists the runs of [`FAN_FILE`]: a run named for
//! one of the request's rounds that has not completed (a dispatch that errored yet created its
//! run) holds the new round back, so that work never runs twice.
//!
//! Under the job budget the plan may start a demand in part ([`mark_parts`]): the lowest of its
//! waiting indexes, the rest left for a later round. A round of only `requested` indexes, which
//! no earlier run carries, starts once every earlier round has its results or a listed run; a
//! round carrying `retry` indexes waits as above.
//!
//! The cleanup ([`clean_up`], the pass's `fans` step) removes each request whose driver run is
//! not live by `run_view` and which is older than `fan.wait_minutes`: it cancels the request's
//! live round runs, deletes its refs on the code repository, then its results with their
//! evidence records, then the request, each at the version read, stopping at the first step that
//! fails. A driver whose state the forge cannot tell is left alone. With `health_actions` off, or for `--report`, it only says
//! what it would remove.

use std::collections::BTreeMap;

use bongos_forge::{ForgeError, RunInfo};
use bongos_hosted_model::dispatch::FanDemand;
use bongos_hosted_model::fan::{
    self, FAN_FILE, FanRecordName, FanRequest, FanResult, IndexState, live_jobs, parse_record_name,
    ref_prefix, request_record, round_run_name,
};
use bongos_project_repo_model::authority::RecordKey;
use serde::{Deserialize, Serialize};

use crate::dispatch::{
    HOSTING_RATE_LIMIT, PassOptions, PassStore, PassWrite, RUNS_LIMIT, Records, SeamInput,
    SeamReport,
};
use crate::fan::file_records;

/// One request as the pass read it, with its results.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedFan {
    pub id: String,
    /// The version of the request record read.
    pub version: String,
    pub request: FanRequest,
    /// The results read for it, with the version of each.
    pub results: Vec<(FanResult, RecordKey, String)>,
}

/// A run of branch jobs the pass started, or meant to start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanStarted {
    pub request: String,
    pub round: u32,
    pub indexes: Vec<u32>,
    /// When the pass marked it, in unix seconds.
    pub at: u64,
    /// Why its dispatch failed; the indexes stay `dispatched` and the driver's grace rule
    /// recovers them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// A request the plan could not start, and the cap that held it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanWaiting {
    pub request: String,
    /// `"fan-out"` or `"total"`.
    pub cap: String,
}

/// The fan requests among `records`, oldest first (by `created_at`, then id), and a note for
/// each request record that could not be read.
pub fn listed_fans(records: &Records) -> (Vec<ListedFan>, Vec<String>) {
    let mut requests: BTreeMap<String, (String, FanRequest)> = BTreeMap::new();
    let mut results: BTreeMap<String, Vec<(FanResult, RecordKey, String)>> = BTreeMap::new();
    let mut notes = Vec::new();
    for (key, stored) in records {
        let RecordKey::Hosted(name) = key else {
            continue;
        };
        match parse_record_name(name) {
            Some(FanRecordName::Request(id)) => match FanRequest::parse(&stored.body) {
                Ok(request) if request.id() == id => {
                    requests.insert(id, (stored.version.clone(), request));
                }
                Ok(_) => notes.push(format!(
                    "fan request {id}: its record describes another request; left as it is"
                )),
                Err(error) => notes.push(format!(
                    "fan request {id}: unreadable ({error}); left as it is"
                )),
            },
            Some(FanRecordName::Result { request, index }) => {
                if let Ok(result) = FanResult::parse(&stored.body)
                    && result.request == request
                    && result.index == index
                {
                    results.entry(request).or_default().push((
                        result,
                        key.clone(),
                        stored.version.clone(),
                    ));
                }
            }
            None => {}
        }
    }
    let mut fans: Vec<ListedFan> = requests
        .into_iter()
        .map(|(id, (version, request))| ListedFan {
            results: results.remove(&id).unwrap_or_default(),
            id,
            version,
            request,
        })
        .collect();
    fans.sort_by(|a, b| (a.request.created_at, &a.id).cmp(&(b.request.created_at, &b.id)));
    (fans, notes)
}

/// The indexes of `request` waiting for a branch job: `requested` or `retry`, in order.
pub fn wanted_indexes(request: &FanRequest) -> Vec<u32> {
    request
        .indexes
        .iter()
        .enumerate()
        .filter(|(_, state)| matches!(state, IndexState::Requested | IndexState::Retry))
        .map(|(index, _)| index as u32)
        .collect()
}

/// The round the next dispatch of `request` gets: one past the highest so far, 1 for the first.
pub fn next_round(request: &FanRequest) -> u32 {
    request
        .rounds
        .iter()
        .map(|round| round.round)
        .max()
        .unwrap_or(0)
        + 1
}

/// The plan's demands, oldest first; a request with nothing waiting asks for nothing.
pub fn demands(fans: &[ListedFan]) -> Vec<FanDemand> {
    fans.iter()
        .filter_map(|fan| {
            let wanted = wanted_indexes(&fan.request).len() as u32;
            (wanted > 0).then(|| FanDemand {
                id: fan.id.clone(),
                wanted,
                label: fan.request.label.clone(),
                class: fan.request.class,
                since: Some(fan.request.created_at),
            })
        })
        .collect()
}

/// The branch jobs live now: indexes `dispatched` with no result, over every request.
pub fn live(fans: &[ListedFan]) -> u32 {
    let results: Vec<(&FanRequest, Vec<FanResult>)> = fans
        .iter()
        .map(|fan| {
            (
                &fan.request,
                fan.results
                    .iter()
                    .map(|(result, _, _)| result.clone())
                    .collect(),
            )
        })
        .collect();
    let count = live_jobs(
        results
            .iter()
            .map(|(request, results)| (*request, results.as_slice())),
    );
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Whether `run` is a run of a round of the request `id` (of `rounds`) that has not completed.
fn live_round_run(run: &RunInfo, id: &str, rounds: impl IntoIterator<Item = u32>) -> bool {
    run.status != "completed"
        && rounds
            .into_iter()
            .any(|round| run.name == round_run_name(id, round))
}

/// The runs of [`FAN_FILE`], listed at most once per pass.
struct FanRuns<'a> {
    input: &'a PassOptions,
    forge: &'a dyn bongos_forge::Forge,
    listed: Option<Result<Vec<RunInfo>, String>>,
}

impl FanRuns<'_> {
    fn get(&mut self) -> Result<&[RunInfo], String> {
        let listed = self.listed.get_or_insert_with(|| {
            self.forge
                .runs_list(&self.input.call, &self.input.repo, FAN_FILE, RUNS_LIMIT)
                .map_err(|error| error.to_string())
        });
        listed.as_deref().map_err(Clone::clone)
    }
}

/// Marks each request the plan started (`starts`, its demand ids) by a swap of
/// `mark_dispatched` at the version read. A request that may not be marked is skipped with a
/// note: a lost swap (another pass marked it), a refused transition, or a later round whose
/// earlier round still has a live run (or whose runs could not be listed). Each demand is
/// marked whole; [`mark_parts`] marks the plan's parts.
pub fn mark(
    store: &dyn PassStore,
    forge: &dyn bongos_forge::Forge,
    options: &PassOptions,
    fans: &[ListedFan],
    starts: &[String],
) -> (Vec<FanStarted>, Vec<String>) {
    mark_parts(store, forge, options, fans, starts, &[])
}

/// The earlier round of `fan` that holds back a new round made only of `requested` indexes,
/// under the job budget: a round with neither a result for each of its indexes nor a listed run
/// (its dispatch may not have happened). A listed run, running or not, frees the new round,
/// whose indexes no earlier run carries.
fn unserved_round(fan: &ListedFan, listed: &[RunInfo]) -> Option<u32> {
    fan.request
        .rounds
        .iter()
        .find(|round| {
            let answered = round.indexes.iter().all(|index| {
                fan.results
                    .iter()
                    .any(|(result, _, _)| result.index == *index)
            });
            let run = round_run_name(&fan.id, round.round);
            !answered && !listed.iter().any(|listed| listed.name == run)
        })
        .map(|round| round.round)
}

/// [`mark`], with the plan's `counts` (demand id, indexes it takes this pass). Under the job
/// budget ([`PassOptions::budget`]) a demand with a count marks that many of its waiting
/// indexes, lowest first, and leaves the rest for a later round; a round made only of
/// `requested` indexes starts once every earlier round has its results or a listed run
/// ([`unserved_round`]). A round carrying `retry` indexes waits as without the budget. Without
/// the budget `counts` is ignored.
pub fn mark_parts(
    store: &dyn PassStore,
    forge: &dyn bongos_forge::Forge,
    options: &PassOptions,
    fans: &[ListedFan],
    starts: &[String],
    counts: &[(String, u32)],
) -> (Vec<FanStarted>, Vec<String>) {
    let mut marked = Vec::new();
    let mut notes = Vec::new();
    let mut runs = FanRuns {
        input: options,
        forge,
        listed: None,
    };
    for id in starts {
        let Some(fan) = fans.iter().find(|fan| &fan.id == id) else {
            continue;
        };
        let mut indexes = wanted_indexes(&fan.request);
        if options.budget
            && let Some((_, count)) = counts.iter().find(|(demand, _)| demand == id)
        {
            indexes.truncate(*count as usize);
        }
        let round = next_round(&fan.request);
        let only_requested = indexes
            .iter()
            .all(|&index| fan.request.indexes[index as usize] == IndexState::Requested);
        if !fan.request.rounds.is_empty() {
            let listed = match runs.get() {
                Ok(listed) => listed,
                Err(error) => {
                    notes.push(format!(
                        "fan request {id}: round {round} not dispatched: the runs of {FAN_FILE} \
                         could not be listed: {error}"
                    ));
                    continue;
                }
            };
            if options.budget && only_requested {
                if let Some(run) = listed
                    .iter()
                    .find(|run| run.name == round_run_name(id, round))
                {
                    notes.push(format!(
                        "fan request {id}: round {round} not dispatched: the run \"{}\" is \
                         listed already",
                        run.name
                    ));
                    continue;
                }
                if let Some(earlier) = unserved_round(fan, listed) {
                    notes.push(format!(
                        "fan request {id}: round {round} not dispatched: round {earlier} has \
                         no listed run and not all its results"
                    ));
                    continue;
                }
            } else if let Some(run) = listed.iter().find(|run| {
                let rounds = fan.request.rounds.iter().map(|r| r.round);
                live_round_run(run, id, rounds) || run.name == round_run_name(id, round)
            }) {
                notes.push(format!(
                    "fan request {id}: round {round} not dispatched: the run \"{}\" is listed \
                     and has not completed",
                    run.name
                ));
                continue;
            }
        }
        let next = match fan::mark_dispatched(&fan.request, &indexes, round, options.now) {
            Ok(next) => next,
            Err(refused) => {
                notes.push(format!("fan request {id}: not dispatched: {refused}"));
                continue;
            }
        };
        match store.swap(vec![PassWrite {
            key: request_record(id),
            expected: Some(fan.version.clone()),
            body: next.to_toml_string(),
        }]) {
            Ok(()) => marked.push(FanStarted {
                request: id.clone(),
                round,
                indexes,
                at: options.now,
                failed: None,
            }),
            Err(error) => notes.push(format!(
                "fan request {id}: not marked (another writer changed it): {error}"
            )),
        }
    }
    (marked, notes)
}

/// The inputs of the dispatch of `started`, for a request whose branch jobs run on `label`.
pub fn dispatch_inputs(started: &FanStarted, label: &str) -> Vec<(String, String)> {
    vec![
        ("request".to_string(), started.request.clone()),
        ("round".to_string(), started.round.to_string()),
        (
            "indexes".to_string(),
            serde_json::to_string(&started.indexes).unwrap_or_else(|_| "[]".to_string()),
        ),
        ("label".to_string(), label.to_string()),
    ]
}

/// Dispatches one run of [`FAN_FILE`] for each marked request, once; a failure is kept on its
/// entry and never tried again by this pass. A rate limit stops the calls after it (`limited`).
/// Returns the failure reason to record when a rate limit was met.
pub fn dispatch(
    forge: &dyn bongos_forge::Forge,
    options: &PassOptions,
    fans: &[ListedFan],
    marked: &mut [FanStarted],
    limited: &mut bool,
) -> Option<String> {
    let mut failure = None;
    for started in marked.iter_mut() {
        if *limited {
            started.failed = Some("not dispatched: the provider's rate limit".to_string());
            continue;
        }
        let label = fans
            .iter()
            .find(|fan| fan.id == started.request)
            .map(|fan| fan.request.label.clone())
            .unwrap_or_default();
        if let Err(error) = forge.workflow_dispatch(
            &options.call,
            &options.repo,
            FAN_FILE,
            &options.git_ref,
            &dispatch_inputs(started, &label),
        ) {
            if matches!(error, ForgeError::RateLimited { .. }) {
                *limited = true;
                failure = Some(HOSTING_RATE_LIMIT.to_string());
            }
            started.failed = Some(error.to_string());
        }
    }
    failure
}

/// The code repository's refs, as the cleanup uses them. Every method blocks.
pub trait FanRefs {
    /// The refs of the declared code repository `repository` whose names start with `prefix`.
    fn list_refs(&self, repository: &str, prefix: &str) -> Result<Vec<String>, String>;
    /// Deletes the ref `ref_name` of the declared code repository `repository`.
    fn delete_ref(&self, repository: &str, ref_name: &str) -> Result<(), String>;
}

/// What the forge says of a request's driver run.
enum Driver {
    Live,
    Ended,
    Unknown(String),
}

fn driver_state(input: &SeamInput, request: &FanRequest) -> Driver {
    let Ok(run_id) = request.driver.run_id.parse::<u64>() else {
        return Driver::Unknown(format!(
            "run id {:?} is not a number",
            request.driver.run_id
        ));
    };
    match input.forge.run_view(input.call, input.repo, run_id) {
        Ok(info) if info.status == "completed" && info.attempt >= request.driver.attempt => {
            Driver::Ended
        }
        Ok(info) if info.status == "completed" => Driver::Unknown(format!(
            "run {run_id} completed at attempt {}, before the request's attempt {}",
            info.attempt, request.driver.attempt
        )),
        Ok(_) => Driver::Live,
        Err(ForgeError::NotFound) => Driver::Ended,
        Err(error) => Driver::Unknown(error.to_string()),
    }
}

/// The pass's `fans` step: removes every request whose driver run ended (or is gone) and which
/// is older than `fan.wait_minutes`, with its live rounds, refs and results. `store` reads and
/// deletes the records; `refs` the code repository's refs. The ids removed are in
/// `fans_deleted`.
pub fn clean_up(store: &dyn PassStore, refs: &dyn FanRefs, input: &SeamInput) -> SeamReport {
    let mut report = SeamReport::default();
    let (fans, _) = listed_fans(input.records);
    let limit_seconds = u64::from(input.settings.fan.wait_minutes) * 60;
    let acts = input.settings.switches.health_actions && !input.report_only;
    let mut fan_runs: Option<Result<Vec<RunInfo>, String>> = None;
    for fan in &fans {
        let id = &fan.id;
        if input.now.saturating_sub(fan.request.created_at) <= limit_seconds {
            continue;
        }
        let run = &fan.request.driver.run_id;
        match driver_state(input, &fan.request) {
            Driver::Live => continue,
            Driver::Unknown(error) => {
                report.notes.push(format!(
                    "fan request {id}: its driver run {run} could not be read ({error}); \
                     nothing removed"
                ));
                continue;
            }
            Driver::Ended => {}
        }
        if !acts {
            report.notes.push(format!(
                "fan request {id}: its driver run {run} ended; would remove it (health_actions \
                 is off or --report)"
            ));
            continue;
        }
        match remove(store, refs, input, fan, &mut fan_runs, &mut report.canceled) {
            Ok(()) => {
                report.notes.push(format!(
                    "fan request {id}: removed with its refs and results (its driver run {run} \
                     ended)"
                ));
                report.fans_deleted.push(id.clone());
            }
            Err(problem) => report.notes.push(format!(
                "fan request {id}: not removed: {problem}; the next pass tries again"
            )),
        }
    }
    report
}

/// Cancels the live round runs of `fan`, deletes its refs, its results, then its request.
fn remove(
    store: &dyn PassStore,
    refs: &dyn FanRefs,
    input: &SeamInput,
    fan: &ListedFan,
    fan_runs: &mut Option<Result<Vec<RunInfo>, String>>,
    canceled: &mut Vec<String>,
) -> Result<(), String> {
    let id = &fan.id;
    if !fan.request.rounds.is_empty() {
        let listed = fan_runs.get_or_insert_with(|| {
            input
                .forge
                .runs_list(input.call, input.repo, FAN_FILE, RUNS_LIMIT)
                .map_err(|error| error.to_string())
        });
        let listed = listed
            .as_ref()
            .map_err(|error| format!("the runs of {FAN_FILE} could not be listed: {error}"))?;
        let rounds: Vec<u32> = fan.request.rounds.iter().map(|round| round.round).collect();
        for run in listed
            .iter()
            .filter(|run| live_round_run(run, id, rounds.iter().copied()))
        {
            input
                .forge
                .run_cancel(input.call, input.repo, run.id)
                .map_err(|error| format!("the run \"{}\" was not canceled: {error}", run.name))?;
            canceled.push(format!("{} (fan request {id}: its driver ended)", run.name));
        }
    }
    let repository = &fan.request.repository;
    let names = refs
        .list_refs(repository, &ref_prefix(id))
        .map_err(|error| format!("its refs on {repository} were not listed: {error}"))?;
    for name in names {
        refs.delete_ref(repository, &name)
            .map_err(|error| format!("{name} on {repository} was not deleted: {error}"))?;
    }
    let mut results: Vec<(RecordKey, String)> = fan
        .results
        .iter()
        .map(|(_, key, version)| (key.clone(), version.clone()))
        .collect();
    // The evidence records its rounds' jobs may have written go with the results.
    let evidence: Vec<RecordKey> =
        fan.request
            .rounds
            .iter()
            .flat_map(|round| {
                round.indexes.iter().flat_map(|index| {
                    std::iter::once(fan::evidence_record(id, *index, round.round))
                        .chain(file_records(id, *index, round.round, Some(&fan.request)))
                })
            })
            .collect();
    if !evidence.is_empty() {
        let stored = store
            .read_fresh(&evidence)
            .map_err(|error| format!("its evidence was not read: {error}"))?;
        results.extend(
            evidence
                .into_iter()
                .filter_map(|key| Some((key.clone(), stored.get(&key)?.version.clone()))),
        );
    }
    if !results.is_empty() {
        store
            .delete(results)
            .map_err(|error| format!("its results were not deleted: {error}"))?;
    }
    store
        .delete(vec![(request_record(id), fan.version.clone())])
        .map_err(|error| format!("the request was not deleted: {error}"))
}
