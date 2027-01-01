//! The driver of a fan-out spread over hosted jobs, run by the job that starts the fan.
//!
//! [`Driver::place`] pushes the fan's head commit to its `head` ref first and only then writes
//! the request record (or adopts the same one a restarted driver wrote), so a request never
//! names a head that is not on the code repository. [`Driver::poll`] reads the requests, lists
//! the runs of the fan workflow (each round's run is named [`round_run_name`]) and then reads
//! the results of the dispatched indexes, at most once per `fan.poll_seconds`, and reports each
//! result once, in branch order, after its branch was fetched into the local fan-out branch.
//!
//! A result may name the evidence record its branch job wrote in its round
//! ([`fan::evidence_key`]); the poll reads that record, of the result's own round only, before the
//! branch is finished with it as its [`News::Finished`] `bundle`. A lost round's evidence is never
//! read. A record a result names that is missing loses the round: the result is deleted and the
//! index goes the way of a lost job. A read that fails decides nothing; the next poll tries again.
//!
//! A poll also finds the lost branches. An index of a round whose run completed with no result
//! of that round, or of a round with no run listed `timing.start_grace_minutes` after its
//! dispatch, is lost: `RunnerLost`, `JobTimeLimit` when the run timed out, or `Cancelled` when a
//! cancel record names the run. A lost index is retried (`retry`) until it was in
//! `fan.retries + 1` rounds, and then taken local (`take_local`) before its
//! [`News::Returned`] is emitted, so a driver that dies in between finds a `local` index and
//! returns it. A `Cancelled` index is not retried: it finishes with the failure `Cancelled`.
//! The runs are listed before the results are read, so a result written just before its run
//! completed is never missed. A run listing that fails decides no loss. Waiting indexes (and the
//! indexes of a round whose run is still queued) go local after `fan.wait_minutes`, each with
//! [`News::Waited`]; the queued run is canceled.
//!
//! Under the hosted job budget ([`Driver::with_budget`]) those fallbacks follow
//! `fan.wait_policy`. Under `local` they stay as above. Under `wait` a branch waiting past
//! `fan.wait_minutes` stays as it is (a queued run is left queued) and [`News::WaitedLong`] is
//! told once per request. Under `give_back` the request is ended as [`Driver::cancel`] ends it
//! and [`News::GiveBack`] (class [`EndClass::FanWaited`], which does not count) is told only
//! once it is gone; a failed end is tried again at the next poll, so the news comes once. A
//! branch lost past its retries goes local only under `local`; otherwise the run gives back
//! with the loss's class, which counts.
//!
//! [`Driver::cancel`] and [`Driver::cleanup`] swap the request to `canceled` first, then (for a
//! cancel) cancel each round's run that has not completed, then delete the refs, the results with
//! their evidence records, and the request.
//!
//! A restarted driver that adopts a request starts with an empty reported set, so its caller
//! deduplicates the news by key.
//!
//! Every record changes by a swap at the version read; a swap that loses to another writer (the
//! dispatcher's `mark_dispatched`, another driver) is decided again once from a fresh read.
//! Nothing here panics on a failed call: a failure is reported and the next call tries again.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{CallOptions, Forge, JobInfo, RepoRef, RunInfo};
use bongos_hosted_model::dispatch::WorkClass;
use bongos_hosted_model::fan::{
    self, FAN_FILE, Failure, FanRequest, FanResult, FileReport, IndexState, Requested,
    branch_job_name, branch_ref, evidence_key, evidence_record, file_key, file_record, head_ref,
    ref_prefix, request_record, result_record, round_run_name,
};
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_hosted_model::{FanSettings, HostedSettings, WaitPolicy};
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow_model::branch_files::FILES_PER_NODE_MAX;
use serde_json::Value;

use crate::dispatch::{PassWrite, RUNS_LIMIT, Records};
use crate::progress::cancel_name;

/// The file records of `index` in `round` that may exist: one per file its node declares when
/// the request is known, else every slot a node may have.
pub(crate) fn file_records(
    id: &str,
    index: u32,
    round: u32,
    request: Option<&FanRequest>,
) -> Vec<RecordKey> {
    let slots = request
        .and_then(|request| {
            let (node, _) = request.index_node(index as usize)?;
            Some(request.files.get(node).map_or(0, Vec::len))
        })
        .unwrap_or(FILES_PER_NODE_MAX)
        .min(FILES_PER_NODE_MAX);
    (0..slots as u8)
        .map(|slot| file_record(id, index, round, slot))
        .collect()
}

/// The failure reason of a branch whose run a cancel record named.
pub const CANCELLED: &str = "Cancelled";

/// The shared state as the driver uses it. Every method blocks.
pub trait FanStore {
    /// Reads `keys` from the remote itself (a fetch), never from a cache.
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String>;
    /// Applies all writes as one atomic change, or none.
    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String>;
    /// Deletes records, each at the version given, as one atomic change.
    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String>;
}

/// The code repository as the driver uses it. Every method blocks.
pub trait FanGit {
    /// Creates `ref_name` at `commit` on the remote, create-only (`--force-with-lease=<ref>:`):
    /// a ref already at `commit` is success, one at another commit an error.
    fn push_create(&self, ref_name: &str, commit: &str) -> Result<(), String>;
    /// Fetches the remote `ref_name` into the local branch `branch`.
    fn fetch(&self, ref_name: &str, branch: &str) -> Result<(), String>;
    /// The remote refs whose names start with `prefix`.
    fn list_refs(&self, prefix: &str) -> Result<Vec<String>, String>;
    /// Deletes the remote ref `ref_name`.
    fn delete_ref(&self, ref_name: &str) -> Result<(), String>;
}

/// The driver's clock.
pub trait FanClock {
    /// The time now, in unix seconds.
    fn now(&self) -> u64;
}

/// The host the branch jobs run on, as the driver uses it.
pub struct FanHost<'a> {
    pub forge: &'a dyn Forge,
    /// The repository the fan workflow runs in.
    pub repo: RepoRef,
    pub call: CallOptions,
}

/// One fan to place: what its request records, and where its branches land locally.
pub struct FanSpec {
    pub run: String,
    pub attempt: u32,
    pub workflow: String,
    pub layer: String,
    pub definition_commit: String,
    pub fan: String,
    pub node: String,
    /// The tip of the run branch, which every branch starts from.
    pub head: String,
    pub repository: String,
    pub label: String,
    /// The class of the job placing the fan ([`FanRequest::class`]).
    pub class: WorkClass,
    pub items: Vec<Value>,
    pub inputs: BTreeMap<String, Value>,
    pub upstream: BTreeMap<String, Value>,
    pub driver: HostedRun,
    /// Who started the run ([`FanRequest::started_by`]).
    pub started_by: String,
    /// The node of each index ([`FanRequest::nodes`]); empty when every index runs `node`.
    pub nodes: Vec<String>,
    /// The side nodes beside the fan ([`FanRequest::sides`]), each one more index after the
    /// items, run with no item; empty for a fan with none.
    pub sides: Vec<String>,
    /// The run's task, when it has one.
    pub task: Option<String>,
    /// The results of the run's nodes the branches read, by node ([`FanRequest::results`]).
    pub results: BTreeMap<String, Value>,
    /// The branch the run's checkout is on.
    pub branch: String,
    /// The run branch.
    pub run_branch: String,
    /// The task's base branch.
    pub base_branch: String,
    /// What each detached built-in node froze for its branches, by node.
    pub frozen: BTreeMap<String, String>,
    /// The file names each node declares, by node ([`FanRequest::files`]).
    pub files: BTreeMap<String, Vec<String>>,
    /// The local fan-out branch of an index, which its branch is fetched into.
    pub local_branch: Box<dyn Fn(u32) -> String>,
}

/// What [`Driver::place`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placed {
    /// The request with this id is written (or adopted); its branches are the hosted jobs'.
    Request(String),
    /// Nothing was placed, for this reason; the caller runs the fan itself.
    Kept(String),
}

/// One index of one request.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BranchKey {
    pub request: String,
    pub index: u32,
}

/// One declared file of a finished branch: its report and the body of the record it names.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedFile {
    pub report: FileReport,
    pub body: Option<String>,
}

/// What a poll learned about one branch.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The branch finished; its work is fetched into its local fan-out branch. A branch whose
    /// run a cancel record named finishes with the failure [`CANCELLED`] and no work.
    Finished {
        key: BranchKey,
        result: Option<Value>,
        failure: Option<Failure>,
        cost_usd: f64,
        elapsed_ms: u64,
        /// The evidence record its result names, as the branch job wrote it in its round.
        bundle: Option<String>,
        /// The declared files its result reports, in slot order, each with the record body its
        /// round's job wrote (none for a report that names no record, as a missing file's).
        files: Vec<FinishedFile>,
    },
    /// The branch job could not run it, or it was lost past its retries, or a driver before
    /// this one took it local; the starting job runs it itself.
    Returned {
        key: BranchKey,
        reason: String,
        lost: bool,
        /// How its last job was lost, when it was.
        class: Option<EndClass>,
    },
    /// No hosted job took the branch within `fan.wait_minutes`; it is local now and the
    /// starting job runs it itself.
    Waited { key: BranchKey },
    /// Under the job budget with `fan.wait_policy = "wait"`: the branch (the first of its
    /// request found so) has waited `minutes` for a hosted job and still waits. Told once per
    /// request by this driver; nothing changes for the branch.
    WaitedLong {
        key: BranchKey,
        minutes: u32,
        policy: WaitPolicy,
    },
    /// Under the job budget: the request is gone (every live round's run and the request were
    /// canceled, then its refs, results and record deleted), and the run gives back with
    /// `class`: [`EndClass::FanWaited`] when no hosted job took a branch in time under
    /// `give_back`, or the loss's class when a branch was lost past `fan.retries` and the
    /// policy is not `local`. `key` names the branch that decided it.
    GiveBack {
        key: BranchKey,
        class: EndClass,
        reason: String,
    },
}

impl News {
    pub fn key(&self) -> &BranchKey {
        match self {
            News::Finished { key, .. }
            | News::Returned { key, .. }
            | News::Waited { key }
            | News::WaitedLong { key, .. }
            | News::GiveBack { key, .. } => key,
        }
    }
}

/// What one [`Driver::poll`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollReport {
    pub news: Vec<News>,
    /// What could not be read or fetched, or a request refused, one line each.
    pub problems: Vec<String>,
}

/// Where the job of one index stands, as the host last showed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchProgress {
    /// The job's conclusion once it completed, else its status; the run's status while the
    /// run lists no job of the index.
    pub status: String,
    /// The provider's timestamp text of the job's start.
    pub started_at: Option<String>,
    /// The job's link, or the round's run link while the run lists no job of the index.
    pub url: String,
}

/// What the driver last knew of a placed request: each index's state, as last read or written,
/// and the link of each round's run it saw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FanView {
    pub states: Vec<IndexState>,
    /// The node of each side index, after the items' indexes ([`FanRequest::sides`]).
    pub sides: Vec<String>,
    pub run_urls: BTreeMap<u32, String>,
}

/// A placed fan as the driver keeps it.
struct Fan {
    head: String,
    branch_list: String,
    definition_commit: String,
    count: u32,
    /// Each index's state, as last read or written.
    states: Vec<IndexState>,
    /// The request's side nodes ([`FanRequest::sides`]).
    sides: Vec<String>,
    local_branch: Box<dyn Fn(u32) -> String>,
    /// The indexes whose news was emitted.
    reported: BTreeSet<u32>,
    /// The last run seen of each round.
    runs: BTreeMap<u32, RunInfo>,
    progress: BTreeMap<u32, BranchProgress>,
    /// When this driver first saw each `retry` index waiting, in unix seconds.
    retry_seen: BTreeMap<u32, u64>,
    /// Whether this driver told [`News::WaitedLong`] for the request.
    waited_long: bool,
}

/// What a poll knows of a round's run.
#[derive(Clone, Debug)]
enum RunSeen {
    /// The host could not be asked: nothing is decided from it.
    Unknown,
    /// No run of the round is listed.
    Missing,
    Listed(RunInfo),
}

/// What one result came to.
enum Acted {
    News(News),
    /// Nothing now, for this reason; the next poll tries again.
    Problem(String),
    /// The result names an evidence record of its round that is not there: the round is lost.
    EvidenceMissing(String),
}

/// What the results of one request answered.
#[derive(Default)]
struct Answered {
    /// The indexes with a result for their round (acted on or not), which are not lost.
    answered: BTreeSet<u32>,
    /// The indexes whose round is lost now: their result named evidence that is missing.
    lost: BTreeSet<u32>,
}

/// The changes one poll decided for one request.
#[derive(Default)]
struct Decided {
    /// The request to swap in; `None` when nothing changes.
    next: Option<FanRequest>,
    /// The news that stand only once `next` landed.
    after: Vec<News>,
    /// The queued runs to cancel once `next` landed.
    cancel_runs: BTreeSet<u64>,
    /// The request gives back: nothing is swapped in, the request is ended, and this
    /// [`News::GiveBack`] is told once it is gone.
    give_back: Option<News>,
}

/// What `decide` does with a branch that waited past `fan.wait_minutes`, or one lost past
/// `fan.retries`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    /// Take it local (today's behavior, and the budget's `local` policy).
    Local,
    /// Leave it as it is and tell [`News::WaitedLong`] once.
    Wait,
    /// End the request and tell [`News::GiveBack`].
    GiveBack,
}

/// The fan-out driver of one run.
pub struct Driver<'a> {
    store: &'a dyn FanStore,
    git: &'a dyn FanGit,
    clock: &'a dyn FanClock,
    host: FanHost<'a>,
    settings: FanSettings,
    start_grace_minutes: u32,
    fans: BTreeMap<String, Fan>,
    /// The index counts of fans being canceled or cleaned up, for a call that must try again.
    ended: BTreeMap<String, u32>,
    /// The highest round known of each fan being canceled or cleaned up, which bounds its
    /// evidence records.
    ended_rounds: BTreeMap<String, u32>,
    last_poll: Option<u64>,
    /// Whether the hosted job budget is on, so `fan.wait_policy` is followed.
    budget: bool,
    /// The requests giving back, each with the news told once it is gone; a failed end is
    /// tried again at the next poll.
    giving_back: BTreeMap<String, News>,
}

fn parse_stored<T>(
    records: &Records,
    key: &RecordKey,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Option<Result<T, String>> {
    records.get(key).map(|stored| parse(&stored.body))
}

/// A request as an end finds it.
enum Standing {
    Gone,
    Request(FanRequest),
    /// Its record does not parse; how many indexes it seems to have and its highest round, each
    /// 0 when that is unknown.
    Unreadable(u32, u32),
}

/// The index count a request record that does not parse seems to have: the longest of its
/// `indexes` and `items` arrays, 0 when it is not TOML at all.
fn lenient_count(body: &str) -> u32 {
    let Ok(table) = body.parse::<toml::Table>() else {
        return 0;
    };
    ["indexes", "items"]
        .iter()
        .filter_map(|field| Some(table.get(*field)?.as_array()?.len() as u32))
        .max()
        .unwrap_or(0)
}

/// The index and round of the branch ref `ref_name` of the request `id`, when it is one.
fn branch_index(id: &str, ref_name: &str) -> Option<(u32, u32)> {
    let rest = ref_name
        .strip_prefix(&ref_prefix(id))?
        .strip_prefix("branch-")?;
    let (index, round) = rest.split_once("-r")?;
    Some((index.parse().ok()?, round.parse().ok()?))
}

/// The highest round number of a request record that does not parse, 0 when it tells none.
fn lenient_rounds(body: &str) -> u32 {
    let Ok(table) = body.parse::<toml::Table>() else {
        return 0;
    };
    table
        .get("rounds")
        .and_then(|rounds| rounds.as_array())
        .into_iter()
        .flatten()
        .filter_map(|round| u32::try_from(round.get("round")?.as_integer()?).ok())
        .max()
        .unwrap_or(0)
}

fn cancel_key(run_id: u64) -> RecordKey {
    RecordKey::Hosted(cancel_name(&run_id.to_string()))
}

/// Whether a run's status means no job of it started yet.
fn queued(status: &str) -> bool {
    matches!(status, "queued" | "requested" | "pending" | "waiting")
}

pub(crate) fn class_text(class: EndClass) -> &'static str {
    match class {
        // A branch job's time limit is `fan.job_minutes`; the text names the setting to raise.
        EndClass::JobTimeLimit => "job time limit reached (fan.job_minutes)",
        EndClass::Cancelled => "cancelled",
        EndClass::RunnerLost => "runner lost",
        EndClass::UsageLimit => "usage limit",
        EndClass::FanWaited => "waited for a free hosted job",
        EndClass::GivenBack => "given back by the workflow",
        EndClass::AgentLoggedOut => "agent logged out (replace the agent token)",
    }
}

/// How many rounds `index` was given to.
fn rounds_of(request: &FanRequest, index: u32) -> u32 {
    request
        .rounds
        .iter()
        .filter(|round| round.indexes.contains(&index))
        .count() as u32
}

fn minutes(count: u32) -> u64 {
    u64::from(count) * 60
}

impl<'a> Driver<'a> {
    /// A driver with the `fan` settings and `timing.start_grace_minutes` of `settings`.
    pub fn new(
        store: &'a dyn FanStore,
        git: &'a dyn FanGit,
        clock: &'a dyn FanClock,
        host: FanHost<'a>,
        settings: &HostedSettings,
    ) -> Self {
        Self {
            store,
            git,
            clock,
            host,
            settings: settings.fan.clone(),
            start_grace_minutes: settings.timing.start_grace_minutes,
            fans: BTreeMap::new(),
            ended: BTreeMap::new(),
            ended_rounds: BTreeMap::new(),
            last_poll: None,
            budget: false,
            giving_back: BTreeMap::new(),
        }
    }

    /// The driver with the hosted job budget on or off. With it off (the default) a branch
    /// that waits past `fan.wait_minutes`, or is lost past `fan.retries`, is taken local as
    /// before; with it on, `fan.wait_policy` decides.
    pub fn with_budget(mut self, budget: bool) -> Self {
        self.budget = budget;
        self
    }

    /// What a branch that waited too long becomes.
    fn on_wait(&self) -> Fallback {
        if !self.budget {
            return Fallback::Local;
        }
        match self.settings.wait_policy {
            WaitPolicy::Local if self.settings.allow_local => Fallback::Local,
            // `local` without `allow_local` is refused when the settings are read; a driver
            // given it anyway never falls back silently.
            WaitPolicy::Local | WaitPolicy::Wait => Fallback::Wait,
            WaitPolicy::GiveBack => Fallback::GiveBack,
        }
    }

    /// What a branch lost past its retries becomes: local only under `local`.
    fn on_loss(&self) -> Fallback {
        match self.on_wait() {
            Fallback::Local => Fallback::Local,
            Fallback::Wait | Fallback::GiveBack => Fallback::GiveBack,
        }
    }

    /// Pushes the fan's head, then writes its request (or adopts the same one).
    pub fn place(&mut self, spec: FanSpec) -> Placed {
        if spec.items.is_empty() && spec.sides.is_empty() {
            return Placed::Kept("no items".to_string());
        }
        let new = FanRequest {
            run: spec.run,
            attempt: spec.attempt,
            workflow: spec.workflow,
            layer: spec.layer,
            definition_commit: spec.definition_commit,
            fan: spec.fan,
            node: spec.node,
            head: spec.head,
            repository: spec.repository,
            label: spec.label,
            created_at: self.clock.now(),
            class: spec.class,
            branch_list: fan::branch_list(&spec.items),
            indexes: vec![IndexState::Requested; spec.items.len() + spec.sides.len()],
            items: spec.items,
            inputs: spec.inputs,
            upstream: spec.upstream,
            driver: spec.driver,
            rounds: Vec::new(),
            started_by: spec.started_by,
            nodes: spec.nodes,
            sides: spec.sides,
            task: spec.task.filter(|task| !task.is_empty()),
            results: spec.results,
            branch: spec.branch,
            run_branch: spec.run_branch,
            base_branch: spec.base_branch,
            frozen: spec.frozen,
            files: spec.files,
        };
        let id = new.id();
        if let Err(error) = self.git.push_create(&head_ref(&id), &new.head) {
            return Placed::Kept(format!("request {id}: the head was not pushed: {error}"));
        }
        if let Err(reason) = self.write_request(&id, new.clone()) {
            // The swap may have landed: read once more and adopt it, or else give the head up
            // when no request owns it. A head whose owner cannot be read is kept (a cleanup of
            // the id deletes it).
            if self.write_request(&id, new.clone()).is_err() {
                return Placed::Kept(self.give_up_head(&id, reason));
            }
        }
        self.fans.entry(id.clone()).or_insert(Fan {
            head: new.head,
            branch_list: new.branch_list,
            definition_commit: new.definition_commit,
            count: new.indexes.len() as u32,
            states: new.indexes,
            sides: new.sides,
            local_branch: spec.local_branch,
            reported: BTreeSet::new(),
            runs: BTreeMap::new(),
            progress: BTreeMap::new(),
            retry_seen: BTreeMap::new(),
            waited_long: false,
        });
        Placed::Request(id)
    }

    /// Takes up the request `id` an earlier driver of this run wrote (the engine restarted), as
    /// it is now; its branches land in `local_branch` of each index. Its items, or why it was not
    /// taken up (it is gone, unreadable or not read, it is another attempt's, or no index of it is
    /// left for a hosted job).
    pub fn adopt(
        &mut self,
        id: &str,
        run: &str,
        attempt: u32,
        driver: Option<HostedRun>,
        local_branch: Box<dyn Fn(u32) -> String>,
    ) -> Result<Vec<Value>, String> {
        let key = request_record(id);
        let records = self
            .store
            .read_fresh(std::slice::from_ref(&key))
            .map_err(|error| format!("request {id}: not read: {error}"))?;
        let mut request = parse_stored(&records, &key, FanRequest::parse)
            .ok_or_else(|| format!("request {id}: missing"))?
            .map_err(|error| format!("request {id}: unreadable: {error}"))?;
        if request.run != run || request.attempt != attempt {
            return Err(format!(
                "request {id}: it is run {} attempt {}, not run {run} attempt {attempt}",
                request.run, request.attempt
            ));
        }
        let open = request.indexes.iter().any(|state| {
            matches!(
                state,
                IndexState::Requested | IndexState::Retry | IndexState::Dispatched(_)
            )
        });
        if !open {
            return Err(format!("request {id}: no index is left for a hosted job"));
        }
        // The restarted job is the request's driver now, and its age counts from the adoption:
        // the dispatcher's clean-up must not see the old driver's run end and the request old.
        if let Some(driver) = driver.filter(|driver| *driver != request.driver) {
            let mut version = records.get(&key).map(|stored| stored.version.clone());
            let mut retried = false;
            loop {
                request.driver = driver.clone();
                request.created_at = self.clock.now();
                let swapped = self.store.swap(vec![PassWrite {
                    key: key.clone(),
                    expected: version,
                    body: request.to_toml_string(),
                }]);
                match swapped {
                    Ok(_) => break,
                    // A lost version race: read the request again and take it over once more.
                    Err(_) if !retried => {
                        retried = true;
                        let fresh = self
                            .store
                            .read_fresh(std::slice::from_ref(&key))
                            .map_err(|error| format!("request {id}: not read: {error}"))?;
                        request = parse_stored(&fresh, &key, FanRequest::parse)
                            .ok_or_else(|| format!("request {id}: missing"))?
                            .map_err(|error| format!("request {id}: unreadable: {error}"))?;
                        if request.run != run || request.attempt != attempt {
                            return Err(format!("request {id}: it is no longer run {run}"));
                        }
                        version = fresh.get(&key).map(|stored| stored.version.clone());
                    }
                    Err(error) => {
                        return Err(format!("request {id}: not taken over: {error}"));
                    }
                }
            }
        }
        let items = request.items.clone();
        self.fans.entry(id.to_string()).or_insert(Fan {
            head: request.head,
            branch_list: request.branch_list,
            definition_commit: request.definition_commit,
            count: request.indexes.len() as u32,
            states: request.indexes,
            sides: request.sides,
            local_branch,
            reported: BTreeSet::new(),
            runs: BTreeMap::new(),
            progress: BTreeMap::new(),
            retry_seen: BTreeMap::new(),
            waited_long: false,
        });
        Ok(items)
    }

    /// Deletes the head ref of `id` when no request owns it; the reason, with what happened to
    /// the head when it did not go.
    fn give_up_head(&self, id: &str, reason: String) -> String {
        let key = request_record(id);
        match self.store.read_fresh(std::slice::from_ref(&key)) {
            Ok(records) if records.contains_key(&key) => reason,
            Ok(_) => match self.git.delete_ref(&head_ref(id)) {
                Ok(()) => reason,
                Err(error) => format!("{reason}; the head ref was not deleted: {error}"),
            },
            Err(error) => {
                format!("{reason}; the head ref is kept, as the request could not be read: {error}")
            }
        }
    }

    fn write_request(&self, id: &str, new: FanRequest) -> Result<(), String> {
        let key = request_record(id);
        let records = self
            .store
            .read_fresh(std::slice::from_ref(&key))
            .map_err(|error| format!("request {id}: not read: {error}"))?;
        let existing = parse_stored(&records, &key, FanRequest::parse)
            .transpose()
            .map_err(|error| format!("request {id}: unreadable: {error}"))?;
        match fan::request(existing.as_ref(), new).map_err(|refused| refused.0)? {
            Requested::Adopted(_) => Ok(()),
            Requested::Write(request) => self
                .store
                .swap(vec![PassWrite {
                    key,
                    expected: None,
                    body: request.to_toml_string(),
                }])
                .map_err(|error| format!("request {id}: not written: {error}")),
        }
    }

    /// Where the job of each index of the request `id` stands, as last seen.
    pub fn progress(&self, id: &str) -> BTreeMap<u32, BranchProgress> {
        self.fans
            .get(id)
            .map(|fan| fan.progress.clone())
            .unwrap_or_default()
    }

    /// The index states of the request `id` as last read or written, and the run link of each
    /// round seen; `None` when it is not placed here.
    pub fn view(&self, id: &str) -> Option<FanView> {
        let fan = self.fans.get(id)?;
        Some(FanView {
            states: fan.states.clone(),
            sides: fan.sides.clone(),
            run_urls: fan
                .runs
                .iter()
                .map(|(round, run)| (*round, run.url.clone()))
                .collect(),
        })
    }

    fn keep_states(&mut self, id: &str, request: &FanRequest) {
        if let Some(fan) = self.fans.get_mut(id) {
            fan.states = request.indexes.clone();
        }
    }

    /// Reads the placed requests, the fan workflow's runs and the dispatched results, at most
    /// once per `fan.poll_seconds`; an earlier call reads nothing and finds nothing.
    pub fn poll(&mut self) -> PollReport {
        let now = self.clock.now();
        let period = u64::from(self.settings.poll_seconds);
        if (self.fans.is_empty() && self.giving_back.is_empty())
            || self.last_poll.is_some_and(|last| now < last + period)
        {
            return PollReport::default();
        }
        self.last_poll = Some(now);
        let mut report = PollReport::default();
        self.poll_fans(now, &mut report);
        self.give_back(&mut report);
        report.news.sort_by(|a, b| a.key().cmp(b.key()));
        report
    }

    /// Ends each request giving back, and tells its [`News::GiveBack`] once it is gone; a
    /// request whose end failed stays to be ended again at the next poll.
    fn give_back(&mut self, report: &mut PollReport) {
        let ids: Vec<String> = self.giving_back.keys().cloned().collect();
        for id in ids {
            let failed = self.end(&id, true);
            if failed.is_empty() {
                if let Some(news) = self.giving_back.remove(&id) {
                    report.news.push(news);
                }
            } else {
                report.problems.extend(failed);
            }
        }
    }

    fn poll_fans(&mut self, now: u64, report: &mut PollReport) {
        if self.fans.is_empty() {
            return;
        }
        let keys: Vec<RecordKey> = self.fans.keys().map(|id| request_record(id)).collect();
        let requests = match self.store.read_fresh(&keys) {
            Ok(records) => records,
            Err(error) => {
                report.problems.push(format!("requests not read: {error}"));
                return;
            }
        };
        let mut live: Vec<(String, FanRequest, String)> = Vec::new();
        for id in self.fans.keys() {
            match self.checked_request(id, &requests) {
                Ok((request, version)) => live.push((id.clone(), request, version)),
                Err(problem) => report.problems.push(problem),
            }
        }
        let any_dispatched = live.iter().any(|(_, request, _)| {
            request
                .indexes
                .iter()
                .any(|state| matches!(state, IndexState::Dispatched(_)))
        });
        // The runs are listed before any result is read: a job writes its result before its run
        // completes, so a completed run with no result read after it is a lost job.
        let listing = if any_dispatched {
            match self
                .host
                .forge
                .runs_list(&self.host.call, &self.host.repo, FAN_FILE, RUNS_LIMIT)
            {
                Ok(runs) => Some(runs),
                Err(error) => {
                    report
                        .problems
                        .push(format!("runs of {FAN_FILE} not listed: {error}"));
                    None
                }
            }
        } else {
            Some(Vec::new())
        };
        for (id, request, version) in live {
            self.keep_states(&id, &request);
            let runs = self.see_runs(&id, &request, listing.as_deref(), report);
            self.poll_request(&id, request, version, &runs, now, report);
        }
    }

    /// The request `id` from `records`, with its version, when it is there and is this fan's.
    fn checked_request(&self, id: &str, records: &Records) -> Result<(FanRequest, String), String> {
        let key = request_record(id);
        let stored = records
            .get(&key)
            .ok_or_else(|| format!("request {id}: missing"))?;
        let request = FanRequest::parse(&stored.body)
            .map_err(|error| format!("request {id}: unreadable: {error}"))?;
        let fan = self
            .fans
            .get(id)
            .ok_or_else(|| format!("request {id}: not placed"))?;
        if let Some(text) = fan::mismatch(
            &request,
            &fan.head,
            &fan.branch_list,
            &fan.definition_commit,
        ) {
            return Err(text);
        }
        Ok((request, stored.version.clone()))
    }

    /// The run of each live round of `request` (a round with an index still dispatched to it),
    /// and the progress of its indexes' jobs.
    fn see_runs(
        &mut self,
        id: &str,
        request: &FanRequest,
        listing: Option<&[RunInfo]>,
        report: &mut PollReport,
    ) -> BTreeMap<u32, RunSeen> {
        let mut seen = BTreeMap::new();
        let Some(fan) = self.fans.get_mut(id) else {
            return seen;
        };
        for round in &request.rounds {
            let live: Vec<u32> = round
                .indexes
                .iter()
                .copied()
                .filter(|&index| {
                    request.indexes.get(index as usize)
                        == Some(&IndexState::Dispatched(round.round))
                        && !fan.reported.contains(&index)
                })
                .collect();
            if live.is_empty() {
                continue;
            }
            let name = round_run_name(id, round.round);
            let run = match listing {
                None => RunSeen::Unknown,
                Some(runs) => match runs.iter().find(|run| run.name == name) {
                    Some(run) => RunSeen::Listed(run.clone()),
                    // A run seen before may have left the listing: ask for it by id.
                    None => match fan.runs.get(&round.round) {
                        None => RunSeen::Missing,
                        Some(known) => match self.host.forge.run_view(
                            &self.host.call,
                            &self.host.repo,
                            known.id,
                        ) {
                            Ok(run) => RunSeen::Listed(RunInfo {
                                name: name.clone(),
                                ..run
                            }),
                            Err(error) => {
                                report.problems.push(format!(
                                    "request {id} round {}: run {} not read: {error}",
                                    round.round, known.id
                                ));
                                RunSeen::Unknown
                            }
                        },
                    },
                },
            };
            if let RunSeen::Listed(run) = &run {
                fan.runs.insert(round.round, run.clone());
                // A completed run is read once more per poll, so its jobs end final.
                let jobs: Option<Vec<JobInfo>> =
                    match self
                        .host
                        .forge
                        .run_jobs(&self.host.call, &self.host.repo, run.id)
                    {
                        Ok(jobs) => Some(jobs),
                        Err(error) => {
                            report.problems.push(format!(
                                "request {id} round {}: jobs of run {} not read: {error}",
                                round.round, run.id
                            ));
                            None
                        }
                    };
                for &index in &live {
                    let job_name = branch_job_name(index);
                    let job = jobs
                        .as_ref()
                        .and_then(|jobs| jobs.iter().find(|job| job.name == job_name));
                    match job {
                        Some(job) => {
                            fan.progress.insert(
                                index,
                                BranchProgress {
                                    status: job.conclusion.clone().unwrap_or(job.status.clone()),
                                    started_at: job.started_at.clone(),
                                    url: job.url.clone(),
                                },
                            );
                        }
                        // A job not listed yet shows its run; when the jobs were not read (an
                        // error) an index keeps its last answer.
                        None => {
                            if jobs.is_some() || !fan.progress.contains_key(&index) {
                                fan.progress.insert(
                                    index,
                                    BranchProgress {
                                        status: run
                                            .conclusion
                                            .clone()
                                            .unwrap_or(run.status.clone()),
                                        started_at: None,
                                        url: run.url.clone(),
                                    },
                                );
                            }
                        }
                    }
                }
            }
            seen.insert(round.round, run);
        }
        seen
    }

    /// One request's results, losses and waits; a swap lost to another writer is decided once
    /// more from a fresh read.
    fn poll_request(
        &mut self,
        id: &str,
        mut request: FanRequest,
        mut version: String,
        runs: &BTreeMap<u32, RunSeen>,
        now: u64,
        report: &mut PollReport,
    ) {
        for attempt in 0..2 {
            let mut keys: Vec<RecordKey> = Vec::new();
            for (index, state) in request.indexes.iter().enumerate() {
                if matches!(state, IndexState::Dispatched(_)) && !self.is_reported(id, index as u32)
                {
                    keys.push(result_record(id, index as u32));
                }
            }
            keys.extend(runs.values().filter_map(|run| match run {
                RunSeen::Listed(run) if run.status == "completed" => Some(cancel_key(run.id)),
                _ => None,
            }));
            let records = if keys.is_empty() {
                Records::new()
            } else {
                match self.store.read_fresh(&keys) {
                    Ok(records) => records,
                    Err(error) => {
                        report
                            .problems
                            .push(format!("request {id}: results not read: {error}"));
                        return;
                    }
                }
            };
            let answered = self.report_results(id, &request, &records, report);
            let decided = self.decide(id, &request, runs, &records, &answered, now, report);
            if let Some(news) = decided.give_back {
                // Ended (and told) at the end of this poll, or again at a later one.
                self.giving_back.entry(id.to_string()).or_insert(news);
                return;
            }
            let Some(next) = decided.next else {
                self.emit(id, decided.after, report);
                return;
            };
            let swapped = self.store.swap(vec![PassWrite {
                key: request_record(id),
                expected: Some(version.clone()),
                body: next.to_toml_string(),
            }]);
            match swapped {
                Ok(()) => {
                    self.keep_states(id, &next);
                    self.emit(id, decided.after, report);
                    for run_id in decided.cancel_runs {
                        if let Err(error) =
                            self.host
                                .forge
                                .run_cancel(&self.host.call, &self.host.repo, run_id)
                        {
                            report.problems.push(format!(
                                "request {id}: queued run {run_id} not canceled: {error}"
                            ));
                        }
                    }
                    return;
                }
                Err(error) if attempt == 0 => {
                    // Another writer was first: read the request again and decide again.
                    let key = request_record(id);
                    let fresh = self
                        .store
                        .read_fresh(std::slice::from_ref(&key))
                        .map_err(|read| format!("request {id}: not read again: {read}"))
                        .and_then(|records| self.checked_request(id, &records));
                    match fresh {
                        Ok((fresh, fresh_version)) => {
                            self.keep_states(id, &fresh);
                            request = fresh;
                            version = fresh_version;
                        }
                        Err(problem) => {
                            report
                                .problems
                                .push(format!("request {id}: not written: {error}"));
                            report.problems.push(problem);
                            return;
                        }
                    }
                }
                Err(error) => {
                    report
                        .problems
                        .push(format!("request {id}: not written: {error}"));
                    return;
                }
            }
        }
    }

    fn is_reported(&self, id: &str, index: u32) -> bool {
        self.fans
            .get(id)
            .is_some_and(|fan| fan.reported.contains(&index))
    }

    fn emit(&mut self, id: &str, news: Vec<News>, report: &mut PollReport) {
        for news in news {
            if let Some(fan) = self.fans.get_mut(id) {
                fan.reported.insert(news.key().index);
            }
            report.news.push(news);
        }
    }

    /// Emits the results of the dispatched indexes and returns the indexes that have a result
    /// for their round (fetched or not), which are not lost, and those whose round a missing
    /// evidence record lost (their result is deleted, so the next round's job can write one);
    /// returns a `local` index a driver before this one took local.
    fn report_results(
        &mut self,
        id: &str,
        request: &FanRequest,
        records: &Records,
        report: &mut PollReport,
    ) -> Answered {
        let mut answered = Answered::default();
        let mut news = Vec::new();
        for (index, state) in request.indexes.iter().enumerate() {
            let index = index as u32;
            if self.is_reported(id, index) {
                continue;
            }
            let key = BranchKey {
                request: id.to_string(),
                index,
            };
            let round = match state {
                IndexState::Local => {
                    news.push(News::Returned {
                        key,
                        reason: "the request has it local".to_string(),
                        lost: false,
                        class: None,
                    });
                    continue;
                }
                IndexState::Dispatched(round) => *round,
                _ => continue,
            };
            let result_key = result_record(id, index);
            match parse_stored(records, &result_key, FanResult::parse) {
                None => {}
                Some(Err(error)) => {
                    // Not judged lost on an unreadable result.
                    answered.answered.insert(index);
                    report.problems.push(format!(
                        "request {id} index {index}: result unreadable: {error}"
                    ));
                }
                Some(Ok(result)) => {
                    let of_round = result.round == round;
                    match self.act_on(&key, round, result) {
                        Acted::News(item) => {
                            answered.answered.insert(index);
                            news.push(item);
                        }
                        Acted::Problem(problem) => {
                            // A result of an earlier round does not answer this one.
                            if of_round {
                                answered.answered.insert(index);
                            }
                            report.problems.push(problem);
                        }
                        Acted::EvidenceMissing(problem) => {
                            let version = records
                                .get(&result_key)
                                .map(|stored| stored.version.clone())
                                .unwrap_or_default();
                            match self.store.delete(vec![(result_key, version)]) {
                                Ok(()) => {
                                    answered.lost.insert(index);
                                    report
                                        .problems
                                        .push(format!("{problem}: round {round} is lost"));
                                }
                                // The result stays: nothing is decided until it goes.
                                Err(error) => {
                                    answered.answered.insert(index);
                                    report.problems.push(format!(
                                        "{problem}; its result was not deleted: {error}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
        self.emit(id, news, report);
        answered
    }

    /// The news of one result; the evidence it names is read and a branch with work is fetched
    /// first, so a branch is never finished before both.
    fn act_on(&self, key: &BranchKey, round: u32, result: FanResult) -> Acted {
        if result.request != key.request || result.index != key.index {
            return Acted::Problem(format!(
                "request {} index {}: the result names another branch",
                key.request, key.index
            ));
        }
        if result.round != round {
            return Acted::Problem(format!(
                "request {} index {}: the result is of round {}, not its round {round}",
                key.request, key.index, result.round
            ));
        }
        if let Some(reason) = result.unavailable {
            return Acted::News(News::Returned {
                key: key.clone(),
                reason,
                lost: false,
                class: None,
            });
        }
        let (bundle, files) = match self.reports(key, round, &result) {
            Ok(read) => read,
            Err(acted) => return *acted,
        };
        if let Some(ref_name) = &result.branch_ref {
            if *ref_name != branch_ref(&key.request, key.index, round) {
                return Acted::Problem(format!(
                    "request {} index {}: the result names {ref_name}, not its round {round} branch",
                    key.request, key.index
                ));
            }
            let Some(branch) = self
                .fans
                .get(&key.request)
                .map(|fan| (fan.local_branch)(key.index))
            else {
                return Acted::Problem(format!("request {}: not placed", key.request));
            };
            if let Err(error) = self.git.fetch(ref_name, &branch) {
                return Acted::Problem(format!(
                    "request {} index {}: {ref_name} not fetched: {error}",
                    key.request, key.index
                ));
            }
        }
        Acted::News(News::Finished {
            key: key.clone(),
            result: result.result,
            failure: result.failure,
            cost_usd: result.cost_usd,
            elapsed_ms: result.elapsed_ms,
            bundle,
            files,
        })
    }

    /// The evidence record and the file records `result` of `key` names in `round`, all read in
    /// one call. Every name is checked before anything is read: a name other than its round's
    /// record (or a slot past [`FILES_PER_NODE_MAX`]) is never read, and its round's record may
    /// never come, so the round is lost, as when a record it names is missing. Only that round's
    /// records are ever read, so a lost round's partial records are not. A read that failed is a
    /// problem, retried at the next poll.
    fn reports(
        &self,
        key: &BranchKey,
        round: u32,
        result: &FanResult,
    ) -> Result<(Option<String>, Vec<FinishedFile>), Box<Acted>> {
        let (id, index) = (&key.request, key.index);
        let lost = |what: String| {
            Box::new(Acted::EvidenceMissing(format!(
                "request {id} index {index}: {what}"
            )))
        };
        if let Some(named) = &result.evidence
            && *named != evidence_key(id, index, round)
        {
            return Err(lost(format!(
                "the result names the evidence {named}, not its round {round} record"
            )));
        }
        for file in &result.files {
            if usize::from(file.slot) >= FILES_PER_NODE_MAX {
                return Err(lost(format!(
                    "the result reports the file slot {}, past the {FILES_PER_NODE_MAX} a node has",
                    file.slot
                )));
            }
            if let Some(named) = &file.record
                && *named != file_key(id, index, round, file.slot)
            {
                return Err(lost(format!(
                    "the result names the file record {named}, not its round {round} slot {} \
                     record",
                    file.slot
                )));
            }
        }
        let mut wanted: Vec<RecordKey> = Vec::new();
        if result.evidence.is_some() {
            wanted.push(evidence_record(id, index, round));
        }
        for file in result.files.iter().filter(|file| file.record.is_some()) {
            let record = file_record(id, index, round, file.slot);
            if !wanted.contains(&record) {
                wanted.push(record);
            }
        }
        let stored = if wanted.is_empty() {
            Records::default()
        } else {
            self.store.read_fresh(&wanted).map_err(|error| {
                Box::new(Acted::Problem(format!(
                    "request {id} index {index}: its round {round} records were not read: {error}"
                )))
            })?
        };
        if let Some(missing) = wanted.iter().find(|record| !stored.contains_key(*record)) {
            return Err(lost(format!(
                "the record {missing:?} its result names is missing"
            )));
        }
        let bundle = result
            .evidence
            .is_some()
            .then(|| stored[&evidence_record(id, index, round)].body.clone());
        let files = result
            .files
            .iter()
            .map(|file| FinishedFile {
                report: file.clone(),
                body: file.record.is_some().then(|| {
                    stored[&file_record(id, index, round, file.slot)]
                        .body
                        .clone()
                }),
            })
            .collect();
        Ok((bundle, files))
    }

    /// The losses and waits of `request`: what to swap in, and the news that stand once it is.
    /// A `Cancelled` branch's news is emitted at once (nothing changes for it).
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &mut self,
        id: &str,
        request: &FanRequest,
        runs: &BTreeMap<u32, RunSeen>,
        records: &Records,
        answered: &Answered,
        now: u64,
        report: &mut PollReport,
    ) -> Decided {
        let wait = minutes(self.settings.wait_minutes);
        let grace = minutes(self.start_grace_minutes);
        let on_wait = self.on_wait();
        let on_loss = self.on_loss();
        let wait_minutes = self.settings.wait_minutes;
        let waited_text = || format!("no hosted job took a branch within {wait_minutes} minutes");
        let mut decided = Decided::default();
        let mut next = request.clone();
        let mut cancelled = Vec::new();
        // The first branch found waiting long under `wait`, and the request's give-back.
        let mut long: Option<BranchKey> = None;
        let mut give_back: Option<News> = None;
        for (index, state) in request.indexes.iter().enumerate() {
            let index = index as u32;
            if *state != IndexState::Retry
                && let Some(fan) = self.fans.get_mut(id)
            {
                fan.retry_seen.remove(&index);
            }
            if self.is_reported(id, index) || answered.answered.contains(&index) {
                continue;
            }
            let key = BranchKey {
                request: id.to_string(),
                index,
            };
            let loss = match state {
                IndexState::Requested | IndexState::Retry => {
                    // A requested index waits from the request's writing; a retried one from
                    // when this driver first saw it waiting for its next round (the record
                    // keeps no time for it).
                    let since = match (state, self.fans.get_mut(id)) {
                        (IndexState::Retry, Some(fan)) => {
                            *fan.retry_seen.entry(index).or_insert(now)
                        }
                        _ => request.created_at,
                    };
                    if now >= since + wait {
                        match on_wait {
                            Fallback::Local => match fan::take_local(&next, index) {
                                Ok(taken) => {
                                    next = taken;
                                    decided.after.push(News::Waited { key });
                                }
                                Err(refused) => report.problems.push(refused.0),
                            },
                            // It stays requested (or retry) for a later pass to start.
                            Fallback::Wait => {
                                long.get_or_insert(key);
                            }
                            Fallback::GiveBack => {
                                give_back = Some(News::GiveBack {
                                    key,
                                    class: EndClass::FanWaited,
                                    reason: waited_text(),
                                });
                                break;
                            }
                        }
                    }
                    continue;
                }
                // Its result named evidence that is missing: the round is lost as a dead job's.
                IndexState::Dispatched(_) if answered.lost.contains(&index) => {
                    Some(EndClass::RunnerLost)
                }
                IndexState::Dispatched(round) => {
                    let dispatched_at = request
                        .rounds
                        .iter()
                        .find(|r| r.round == *round)
                        .map_or(request.created_at, |r| r.dispatched_at);
                    match runs.get(round) {
                        Some(RunSeen::Listed(run)) if run.status == "completed" => {
                            Some(if records.contains_key(&cancel_key(run.id)) {
                                EndClass::Cancelled
                            } else if run.conclusion.as_deref() == Some("timed_out") {
                                EndClass::JobTimeLimit
                            } else {
                                EndClass::RunnerLost
                            })
                        }
                        Some(RunSeen::Listed(run))
                            if queued(&run.status) && now >= dispatched_at + wait =>
                        {
                            match on_wait {
                                Fallback::Local => match fan::take_local(&next, index) {
                                    Ok(taken) => {
                                        next = taken;
                                        decided.after.push(News::Waited { key });
                                        decided.cancel_runs.insert(run.id);
                                    }
                                    Err(refused) => report.problems.push(refused.0),
                                },
                                // The queued run is left queued.
                                Fallback::Wait => {
                                    long.get_or_insert(key);
                                }
                                Fallback::GiveBack => {
                                    give_back = Some(News::GiveBack {
                                        key,
                                        class: EndClass::FanWaited,
                                        reason: waited_text(),
                                    });
                                    break;
                                }
                            }
                            continue;
                        }
                        Some(RunSeen::Missing) if now >= dispatched_at + grace => {
                            Some(EndClass::RunnerLost)
                        }
                        _ => None,
                    }
                }
                IndexState::Local | IndexState::Canceled => None,
            };
            let Some(class) = loss else {
                continue;
            };
            if class == EndClass::Cancelled {
                cancelled.push(News::Finished {
                    key,
                    result: None,
                    failure: Some(Failure {
                        reason: CANCELLED.to_string(),
                        detail: "a cancel record named the branch's run".to_string(),
                    }),
                    cost_usd: 0.0,
                    elapsed_ms: 0,
                    bundle: None,
                    files: Vec::new(),
                });
            } else if rounds_of(request, index) <= self.settings.retries {
                match fan::retry(&next, index) {
                    Ok(retried) => next = retried,
                    Err(refused) => report.problems.push(refused.0),
                }
            } else if on_loss == Fallback::Local {
                match fan::take_local(&next, index) {
                    Ok(taken) => {
                        next = taken;
                        decided.after.push(News::Returned {
                            key,
                            reason: format!("the branch job was lost: {}", class_text(class)),
                            lost: true,
                            class: Some(class),
                        });
                    }
                    Err(refused) => report.problems.push(refused.0),
                }
            } else {
                // The loss counts: a fan that keeps losing its runners ends at `max_attempts`.
                give_back = Some(News::GiveBack {
                    key,
                    class,
                    reason: format!(
                        "a branch job was lost past its retries: {}",
                        class_text(class)
                    ),
                });
                break;
            }
        }
        self.emit(id, cancelled, report);
        if give_back.is_some() {
            // Nothing is swapped in: the whole request is ended instead.
            decided.give_back = give_back;
            return decided;
        }
        if let Some(key) = long
            && let Some(fan) = self.fans.get_mut(id)
            && !fan.waited_long
        {
            // Told at once: it changes nothing, so it needs no swap to stand.
            fan.waited_long = true;
            report.news.push(News::WaitedLong {
                key,
                minutes: self.settings.wait_minutes,
                policy: WaitPolicy::Wait,
            });
        }
        if next != *request {
            decided.next = Some(next);
        }
        decided
    }

    /// Ends the fan `id` early: swaps its request to `canceled`, cancels each round's run that
    /// has not completed, then deletes its refs, results, evidence and request. What failed is
    /// returned (when a run is not canceled nothing is deleted); calling again picks up where it
    /// stopped. An empty answer means all is gone.
    pub fn cancel(&mut self, id: &str) -> Vec<String> {
        self.end(id, true)
    }

    /// Ends the fan `id` after its join or at the run's end: swaps its request to `canceled`,
    /// then deletes its refs, then its results and evidence, then its request. Each step runs only when the
    /// one before it succeeded; what failed is returned, and calling again picks up where it
    /// stopped. An empty answer means all is gone.
    pub fn cleanup(&mut self, id: &str) -> Vec<String> {
        self.end(id, false)
    }

    fn end(&mut self, id: &str, cancel_runs: bool) -> Vec<String> {
        let mut known_runs = BTreeMap::new();
        if let Some(fan) = self.fans.remove(id) {
            self.ended.insert(id.to_string(), fan.count);
            known_runs = fan.runs;
        }
        let mut rounds = self.ended_rounds.get(id).copied().unwrap_or(0);
        rounds = rounds.max(known_runs.keys().copied().max().unwrap_or(0));
        // A request that cannot be read is not swapped (its rounds are unknown, so none is
        // canceled); its refs, results and record still go, or it would never end.
        let request = match self.cancel_request(id) {
            Ok(Standing::Request(request)) => {
                self.ended
                    .insert(id.to_string(), request.indexes.len() as u32);
                rounds = rounds.max(request.rounds.iter().map(|r| r.round).max().unwrap_or(0));
                Some(request)
            }
            Ok(Standing::Gone) => None,
            Ok(Standing::Unreadable(count, unread_rounds)) => {
                let known = self.ended.get(id).copied().unwrap_or(0);
                self.ended.insert(id.to_string(), known.max(count));
                rounds = rounds.max(unread_rounds);
                None
            }
            Err(problem) => return vec![problem],
        };
        self.ended_rounds.insert(id.to_string(), rounds);
        let mut problems = Vec::new();
        if cancel_runs && let Some(request) = &request {
            problems.extend(self.cancel_round_runs(id, request, &known_runs));
            // Live runs not canceled: keep the request (already `canceled`) so the next call
            // finds it and cancels them again.
            if !problems.is_empty() {
                return problems;
            }
        }
        let refs = match self.git.list_refs(&ref_prefix(id)) {
            Ok(refs) => refs,
            Err(error) => {
                problems.push(format!("request {id}: refs not listed: {error}"));
                return problems;
            }
        };
        let not_deleted: Vec<String> = refs
            .iter()
            .filter_map(|ref_name| {
                let error = self.git.delete_ref(ref_name).err()?;
                Some(format!("request {id}: {ref_name} not deleted: {error}"))
            })
            .collect();
        if !not_deleted.is_empty() {
            problems.extend(not_deleted);
            return problems;
        }
        // The branch refs bound the results and evidence too (a request that cannot be read
        // tells no count).
        let pushed: Vec<(u32, u32)> = refs
            .iter()
            .filter_map(|ref_name| branch_index(id, ref_name))
            .collect();
        let count = pushed
            .iter()
            .map(|(index, _)| index + 1)
            .fold(self.ended.get(id).copied().unwrap_or(0), u32::max);
        let rounds = pushed
            .iter()
            .map(|(_, round)| *round)
            .fold(rounds, u32::max);
        match self.delete_records(id, count, rounds, request.as_ref()) {
            Ok(()) => {
                if problems.is_empty() {
                    self.ended.remove(id);
                    self.ended_rounds.remove(id);
                }
            }
            Err(problem) => problems.push(problem),
        }
        problems
    }

    /// Swaps the request `id` to `canceled` (every index not `local`); the request as it now
    /// stands. A swap lost to another writer is tried once more.
    fn cancel_request(&self, id: &str) -> Result<Standing, String> {
        let key = request_record(id);
        let mut last = String::new();
        for _ in 0..2 {
            let records = self
                .store
                .read_fresh(std::slice::from_ref(&key))
                .map_err(|error| format!("request {id}: not read: {error}"))?;
            let Some(stored) = records.get(&key) else {
                return Ok(Standing::Gone);
            };
            let Ok(request) = FanRequest::parse(&stored.body) else {
                return Ok(Standing::Unreadable(
                    lenient_count(&stored.body),
                    lenient_rounds(&stored.body),
                ));
            };
            let next = fan::cancel_all(&request);
            if next == request {
                return Ok(Standing::Request(request));
            }
            match self.store.swap(vec![PassWrite {
                key: key.clone(),
                expected: Some(stored.version.clone()),
                body: next.to_toml_string(),
            }]) {
                Ok(()) => return Ok(Standing::Request(next)),
                Err(error) => last = error,
            }
        }
        Err(format!("request {id}: not canceled: {last}"))
    }

    /// Cancels the run of each round of `request` that has not completed.
    fn cancel_round_runs(
        &self,
        id: &str,
        request: &FanRequest,
        known: &BTreeMap<u32, RunInfo>,
    ) -> Vec<String> {
        if request.rounds.is_empty() {
            return Vec::new();
        }
        let listing =
            match self
                .host
                .forge
                .runs_list(&self.host.call, &self.host.repo, FAN_FILE, RUNS_LIMIT)
            {
                Ok(runs) => runs,
                Err(error) => {
                    return vec![format!(
                        "request {id}: runs of {FAN_FILE} not listed, none canceled: {error}"
                    )];
                }
            };
        let mut problems = Vec::new();
        for round in &request.rounds {
            let name = round_run_name(id, round.round);
            let run = listing
                .iter()
                .find(|run| run.name == name)
                .or_else(|| known.get(&round.round));
            let Some(run) = run else {
                continue;
            };
            if listing
                .iter()
                .any(|listed| listed.id == run.id && listed.status == "completed")
            {
                continue;
            }
            if let Err(error) = self
                .host
                .forge
                .run_cancel(&self.host.call, &self.host.repo, run.id)
            {
                problems.push(format!(
                    "request {id} round {}: run {} not canceled: {error}",
                    round.round, run.id
                ));
            }
        }
        problems
    }

    /// Deletes the results of the `count` indexes of `id` and their evidence records of rounds 1
    /// to `rounds`, then its request; results and evidence are deleted whether or not the
    /// request is still there.
    fn delete_records(
        &self,
        id: &str,
        count: u32,
        rounds: u32,
        request: Option<&FanRequest>,
    ) -> Result<(), String> {
        let key = request_record(id);
        let mut keys: Vec<RecordKey> = (0..count).map(|index| result_record(id, index)).collect();
        for index in 0..count {
            for round in 1..=rounds {
                keys.push(evidence_record(id, index, round));
                keys.extend(file_records(id, index, round, request));
            }
        }
        keys.push(key.clone());
        let records = self
            .store
            .read_fresh(&keys)
            .map_err(|error| format!("request {id}: not read: {error}"))?;
        let present: Vec<(RecordKey, String)> = keys
            .iter()
            .filter(|candidate| **candidate != key)
            .filter_map(|candidate| {
                let version = records.get(candidate)?.version.clone();
                Some((candidate.clone(), version))
            })
            .collect();
        if !present.is_empty() {
            self.store
                .delete(present)
                .map_err(|error| format!("request {id}: results not deleted: {error}"))?;
        }
        let Some(stored) = records.get(&key) else {
            return Ok(());
        };
        self.store
            .delete(vec![(key, stored.version.clone())])
            .map_err(|error| format!("request {id}: not deleted: {error}"))
    }
}
