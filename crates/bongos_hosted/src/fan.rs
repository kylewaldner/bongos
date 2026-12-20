//! The driver of a fan-out spread over hosted jobs, run by the job that starts the fan.
//!
//! [`Driver::place`] pushes the fan's head commit to its `head` ref first and only then writes
//! the request record (or adopts the same one a restarted driver wrote), so a request never
//! names a head that is not on the code repository. [`Driver::poll`] reads the requests and the
//! results of their dispatched indexes, at most once per `fan.poll_seconds`, and reports each
//! result once, in branch order, after its branch was fetched into the local fan-out branch.
//! [`Driver::cleanup`] deletes a fan's refs, then its results, then its request.
//!
//! A restarted driver that adopts a request starts with an empty reported set, so its caller
//! deduplicates the news by key.
//!
//! Every record changes by a swap at the version read; nothing here panics on a failed call: a
//! failure is reported and the next call tries again.

use std::collections::{BTreeMap, BTreeSet};

use bongos_hosted_model::FanSettings;
use bongos_hosted_model::fan::{
    self, Failure, FanRequest, FanResult, IndexState, Requested, branch_ref, head_ref, ref_prefix,
    request_record, result_record,
};
use bongos_hosted_model::note::HostedRun;
use bongos_project_repo_model::authority::RecordKey;
use serde_json::Value;

use crate::dispatch::{PassWrite, Records};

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
    pub items: Vec<Value>,
    pub inputs: BTreeMap<String, Value>,
    pub upstream: BTreeMap<String, Value>,
    pub driver: HostedRun,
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

/// What a poll learned about one branch.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// The branch finished; its work is fetched into its local fan-out branch.
    Finished {
        key: BranchKey,
        result: Option<Value>,
        failure: Option<Failure>,
        cost_usd: f64,
        elapsed_ms: u64,
    },
    /// The branch job could not run it; the starting job runs it itself.
    Returned {
        key: BranchKey,
        reason: String,
        lost: bool,
    },
}

/// What one [`Driver::poll`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollReport {
    pub news: Vec<News>,
    /// What could not be read or fetched, or a request refused, one line each.
    pub problems: Vec<String>,
}

/// A placed fan as the driver keeps it.
struct Fan {
    head: String,
    branch_list: String,
    definition_commit: String,
    local_branch: Box<dyn Fn(u32) -> String>,
    /// The indexes whose news was emitted.
    reported: BTreeSet<u32>,
}

/// The fan-out driver of one run.
pub struct Driver<'a> {
    store: &'a dyn FanStore,
    git: &'a dyn FanGit,
    clock: &'a dyn FanClock,
    settings: FanSettings,
    fans: BTreeMap<String, Fan>,
    last_poll: Option<u64>,
}

fn parse_stored<T>(
    records: &Records,
    key: &RecordKey,
    parse: impl Fn(&str) -> Result<T, String>,
) -> Option<Result<T, String>> {
    records.get(key).map(|stored| parse(&stored.body))
}

impl<'a> Driver<'a> {
    pub fn new(
        store: &'a dyn FanStore,
        git: &'a dyn FanGit,
        clock: &'a dyn FanClock,
        settings: FanSettings,
    ) -> Self {
        Self {
            store,
            git,
            clock,
            settings,
            fans: BTreeMap::new(),
            last_poll: None,
        }
    }

    /// Pushes the fan's head, then writes its request (or adopts the same one).
    pub fn place(&mut self, spec: FanSpec) -> Placed {
        if spec.items.is_empty() {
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
            branch_list: fan::branch_list(&spec.items),
            indexes: vec![IndexState::Requested; spec.items.len()],
            items: spec.items,
            inputs: spec.inputs,
            upstream: spec.upstream,
            driver: spec.driver,
            rounds: Vec::new(),
        };
        let id = new.id();
        if let Err(error) = self.git.push_create(&head_ref(&id), &new.head) {
            return Placed::Kept(format!("request {id}: the head was not pushed: {error}"));
        }
        if let Err(reason) = self.write_request(&id, new.clone()) {
            // The swap may have landed: read once more and adopt it, or else give the head up
            // unless a request already owns it.
            if self.write_request(&id, new.clone()).is_err() {
                let key = request_record(&id);
                let owned = self
                    .store
                    .read_fresh(std::slice::from_ref(&key))
                    .is_ok_and(|records| records.contains_key(&key));
                if !owned {
                    let _ = self.git.delete_ref(&head_ref(&id));
                }
                return Placed::Kept(reason);
            }
        }
        self.fans.entry(id.clone()).or_insert(Fan {
            head: new.head,
            branch_list: new.branch_list,
            definition_commit: new.definition_commit,
            local_branch: spec.local_branch,
            reported: BTreeSet::new(),
        });
        Placed::Request(id)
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

    /// Reads the placed requests and their dispatched results, at most once per
    /// `fan.poll_seconds`; an earlier call reads nothing and finds nothing.
    pub fn poll(&mut self) -> PollReport {
        let now = self.clock.now();
        let period = u64::from(self.settings.poll_seconds);
        if self.fans.is_empty() || self.last_poll.is_some_and(|last| now < last + period) {
            return PollReport::default();
        }
        self.last_poll = Some(now);
        let mut report = PollReport::default();
        let keys: Vec<RecordKey> = self.fans.keys().map(|id| request_record(id)).collect();
        let requests = match self.store.read_fresh(&keys) {
            Ok(records) => records,
            Err(error) => {
                report.problems.push(format!("requests not read: {error}"));
                return report;
            }
        };
        let mut wanted: Vec<(BranchKey, u32)> = Vec::new();
        for (id, fan) in &self.fans {
            let request = match parse_stored(&requests, &request_record(id), FanRequest::parse) {
                Some(Ok(request)) => request,
                Some(Err(error)) => {
                    report
                        .problems
                        .push(format!("request {id}: unreadable: {error}"));
                    continue;
                }
                None => {
                    report.problems.push(format!("request {id}: missing"));
                    continue;
                }
            };
            if let Some(text) = fan::mismatch(
                &request,
                &fan.head,
                &fan.branch_list,
                &fan.definition_commit,
            ) {
                report.problems.push(text);
                continue;
            }
            for (index, state) in request.indexes.iter().enumerate() {
                let index = index as u32;
                if let IndexState::Dispatched(round) = state
                    && !fan.reported.contains(&index)
                {
                    let key = BranchKey {
                        request: id.clone(),
                        index,
                    };
                    wanted.push((key, *round));
                }
            }
        }
        if wanted.is_empty() {
            return report;
        }
        let keys: Vec<RecordKey> = wanted
            .iter()
            .map(|(key, _)| result_record(&key.request, key.index))
            .collect();
        let results = match self.store.read_fresh(&keys) {
            Ok(records) => records,
            Err(error) => {
                report.problems.push(format!("results not read: {error}"));
                return report;
            }
        };
        for ((key, round), record) in wanted.into_iter().zip(&keys) {
            match parse_stored(&results, record, FanResult::parse) {
                None => {}
                Some(Err(error)) => report.problems.push(format!(
                    "request {} index {}: result unreadable: {error}",
                    key.request, key.index
                )),
                Some(Ok(result)) => match self.act_on(&key, round, result) {
                    Ok(news) => {
                        if let Some(fan) = self.fans.get_mut(&key.request) {
                            fan.reported.insert(key.index);
                        }
                        report.news.push(news);
                    }
                    Err(problem) => report.problems.push(problem),
                },
            }
        }
        report
    }

    /// The news of one result; a branch with work is fetched first.
    fn act_on(&self, key: &BranchKey, round: u32, result: FanResult) -> Result<News, String> {
        if result.request != key.request || result.index != key.index {
            return Err(format!(
                "request {} index {}: the result names another branch",
                key.request, key.index
            ));
        }
        if let Some(reason) = result.unavailable {
            return Ok(News::Returned {
                key: key.clone(),
                reason,
                lost: false,
            });
        }
        if let Some(ref_name) = &result.branch_ref {
            if result.round != round || *ref_name != branch_ref(&key.request, key.index, round) {
                return Err(format!(
                    "request {} index {}: the result names {ref_name}, not its round {round} branch",
                    key.request, key.index
                ));
            }
            let branch = self
                .fans
                .get(&key.request)
                .map(|fan| (fan.local_branch)(key.index))
                .ok_or_else(|| format!("request {}: not placed", key.request))?;
            self.git.fetch(ref_name, &branch).map_err(|error| {
                format!(
                    "request {} index {}: {ref_name} not fetched: {error}",
                    key.request, key.index
                )
            })?;
        }
        Ok(News::Finished {
            key: key.clone(),
            result: result.result,
            failure: result.failure,
            cost_usd: result.cost_usd,
            elapsed_ms: result.elapsed_ms,
        })
    }

    /// Deletes the refs, then the results, then the request of `id`, after its join or at the
    /// run's end. Each step runs only when the one before it succeeded; what failed is returned,
    /// and calling again picks up where it stopped. An empty answer means all is gone.
    pub fn cleanup(&mut self, id: &str) -> Vec<String> {
        self.fans.remove(id);
        let refs = match self.git.list_refs(&ref_prefix(id)) {
            Ok(refs) => refs,
            Err(error) => return vec![format!("request {id}: refs not listed: {error}")],
        };
        let problems: Vec<String> = refs
            .iter()
            .filter_map(|ref_name| {
                let error = self.git.delete_ref(ref_name).err()?;
                Some(format!("request {id}: {ref_name} not deleted: {error}"))
            })
            .collect();
        if !problems.is_empty() {
            return problems;
        }
        self.delete_records(id).err().into_iter().collect()
    }

    fn delete_records(&self, id: &str) -> Result<(), String> {
        let key = request_record(id);
        let records = self
            .store
            .read_fresh(std::slice::from_ref(&key))
            .map_err(|error| format!("request {id}: not read: {error}"))?;
        let Some(stored) = records.get(&key) else {
            return Ok(());
        };
        let request = FanRequest::parse(&stored.body)
            .map_err(|error| format!("request {id}: unreadable: {error}"))?;
        let result_keys: Vec<RecordKey> = (0..request.indexes.len() as u32)
            .map(|index| result_record(id, index))
            .collect();
        let results = self
            .store
            .read_fresh(&result_keys)
            .map_err(|error| format!("request {id}: results not read: {error}"))?;
        let present: Vec<(RecordKey, String)> = result_keys
            .into_iter()
            .filter_map(|key| {
                let version = results.get(&key)?.version.clone();
                Some((key, version))
            })
            .collect();
        if !present.is_empty() {
            self.store
                .delete(present)
                .map_err(|error| format!("request {id}: results not deleted: {error}"))?;
        }
        self.store
            .delete(vec![(key, stored.version.clone())])
            .map_err(|error| format!("request {id}: not deleted: {error}"))
    }
}
