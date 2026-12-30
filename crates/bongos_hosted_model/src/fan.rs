//! The records of a fan-out spread over hosted jobs, and the pure rules that change them.
//!
//! A run that spreads a fan writes one request record, `hosted/fan-<id>` ([`FanRequest`]), and
//! each branch job writes one result record, `hosted/fan-<id>-<i>` ([`FanResult`]), create-only,
//! so the first result of an index stands. The id ([`request_id`]) is a hash of the run, its
//! attempt, the fan key, the node and the head commit, so no node or task text reaches a public
//! host. The code under test lives on the code repository under `refs/bongos/fan/<id>/`.
//! A fan whose indexes run different nodes lists them in `nodes`, which the id then hashes too;
//! a branch may also write an evidence record ([`evidence_key`]) its result names.
//!
//! Every transition ([`request`], [`mark_dispatched`], [`retry`], [`take_local`],
//! [`cancel_all`]) takes the request the caller read and returns the record to swap at that
//! version. Two transitions computed from one version cannot both land: the second swap fails
//! on the version, and computed again from the new record it is refused here.
//!
//! [`branch_dropped`] is the one rule for the profile variables a branch node does not receive;
//! only an agent branch ([`BranchKind`]) keeps the agent credential.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use bongos_project_profile_model::format::Variable;
use bongos_project_repo_model::DeclaredRepository;
use bongos_project_repo_model::authority::RecordKey;
use bongos_project_repo_model::authority::refs::PREFIX;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::HostedSettings;
use crate::dispatch::WorkClass;
use crate::note::HostedRun;
use crate::plan::engine_only_names;

/// The name of the generated workflow file that runs branch jobs.
pub const FAN_FILE: &str = "bongos-fan.yml";

/// The start of every fan record name under `hosted/`.
pub const FAN_RECORD_PREFIX: &str = "fan-";

/// How many hex characters of the hash a request id keeps.
const ID_HEX: usize = 20;

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Appends `part` with its length first, so no two lists of parts encode the same.
fn push_part(out: &mut Vec<u8>, part: &[u8]) {
    out.extend_from_slice(&(part.len() as u64).to_be_bytes());
    out.extend_from_slice(part);
}

/// The id of the request of one fan: `f` and 20 lowercase hex characters of the SHA-256 of the
/// run, its attempt, the fan key, the node and the head commit. It holds none of their text.
pub fn request_id(
    run_id: &str,
    attempt: u32,
    fan_key: &str,
    node: &str,
    head_commit: &str,
) -> String {
    request_id_with_nodes(run_id, attempt, fan_key, node, head_commit, &[])
}

/// [`request_id`] of a fan whose indexes run the nodes `nodes`. An empty list hashes nothing
/// more, so the id is [`request_id`]'s; a list is hashed after the head, its length first.
pub fn request_id_with_nodes(
    run_id: &str,
    attempt: u32,
    fan_key: &str,
    node: &str,
    head_commit: &str,
    nodes: &[String],
) -> String {
    request_id_with_sides(run_id, attempt, fan_key, node, head_commit, nodes, &[])
}

/// [`request_id_with_nodes`] of a fan that also runs the side nodes `sides`. An empty list hashes
/// nothing more, so every request without sides keeps its id; a list is hashed after the nodes,
/// its length first.
pub fn request_id_with_sides(
    run_id: &str,
    attempt: u32,
    fan_key: &str,
    node: &str,
    head_commit: &str,
    nodes: &[String],
    sides: &[String],
) -> String {
    let mut encoded = Vec::new();
    push_part(&mut encoded, run_id.as_bytes());
    push_part(&mut encoded, attempt.to_string().as_bytes());
    push_part(&mut encoded, fan_key.as_bytes());
    push_part(&mut encoded, node.as_bytes());
    push_part(&mut encoded, head_commit.as_bytes());
    if !nodes.is_empty() {
        push_part(&mut encoded, nodes.len().to_string().as_bytes());
        for node in nodes {
            push_part(&mut encoded, node.as_bytes());
        }
    }
    if !sides.is_empty() {
        push_part(&mut encoded, sides.len().to_string().as_bytes());
        for side in sides {
            push_part(&mut encoded, side.as_bytes());
        }
    }
    let hash = sha256_hex(&encoded);
    format!("f{}", &hash[..ID_HEX])
}

/// Whether `text` has the shape of a [`request_id`].
pub fn is_request_id(text: &str) -> bool {
    text.strip_prefix('f').is_some_and(|hex| {
        hex.len() == ID_HEX && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The hash of a fan's items, in order: what both sides compare to know they split the same list.
pub fn branch_list(items: &[Value]) -> String {
    let mut encoded = Vec::new();
    push_part(&mut encoded, items.len().to_string().as_bytes());
    for item in items {
        push_part(&mut encoded, item.to_string().as_bytes());
    }
    sha256_hex(&encoded)
}

/// The prefix of every ref of the fan `id` on the code repository, for listing or deleting them.
pub fn ref_prefix(id: &str) -> String {
    format!("{PREFIX}fan/{id}/")
}

/// The ref the driver pushes the fan's head commit to.
pub fn head_ref(id: &str) -> String {
    format!("{}head", ref_prefix(id))
}

/// The ref the branch job of `index` pushes its work to in `round`.
pub fn branch_ref(id: &str, index: u32, round: u32) -> String {
    format!("{}branch-{index}-r{round}", ref_prefix(id))
}

/// The run name the fan workflow gives the run of `round` of the request `id`.
pub fn round_run_name(id: &str, round: u32) -> String {
    format!("bongos fan {id} r{round}")
}

/// The name of the job that runs `index` in a round's run.
pub fn branch_job_name(index: u32) -> String {
    format!("branch {index}")
}

/// The record of the request `id`: `hosted/fan-<id>`.
pub fn request_record(id: &str) -> RecordKey {
    RecordKey::Hosted(format!("{FAN_RECORD_PREFIX}{id}"))
}

/// The record of the result of `index` of the request `id`: `hosted/fan-<id>-<index>`.
pub fn result_record(id: &str, index: u32) -> RecordKey {
    RecordKey::Hosted(format!("{FAN_RECORD_PREFIX}{id}-{index}"))
}

/// The key of the evidence record the branch job of `index` writes in `round`:
/// `hosted/fan-<id>-<index>-r<round>-evidence`.
pub fn evidence_key(id: &str, index: u32, round: u32) -> String {
    format!("hosted/{}", evidence_name(id, index, round))
}

fn evidence_name(id: &str, index: u32, round: u32) -> String {
    format!("{FAN_RECORD_PREFIX}{id}-{index}-r{round}-evidence")
}

/// The record [`evidence_key`] names.
pub fn evidence_record(id: &str, index: u32, round: u32) -> RecordKey {
    RecordKey::Hosted(evidence_name(id, index, round))
}

/// The key of the record holding file `slot` (the entry's declared position, 0 to 7) the branch
/// job of `index` wrote in `round`: `hosted/fan-<id>-<index>-r<round>-file-<slot>`.
pub fn file_key(id: &str, index: u32, round: u32, slot: u8) -> String {
    format!("hosted/{}", file_name(id, index, round, slot))
}

fn file_name(id: &str, index: u32, round: u32, slot: u8) -> String {
    format!("{FAN_RECORD_PREFIX}{id}-{index}-r{round}-file-{slot}")
}

/// The record [`file_key`] names.
pub fn file_record(id: &str, index: u32, round: u32, slot: u8) -> RecordKey {
    RecordKey::Hosted(file_name(id, index, round, slot))
}

/// What a fan record's name under `hosted/` stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FanRecordName {
    Request(String),
    Result { request: String, index: u32 },
}

/// Reads a `hosted/` record name as a fan record; `None` for any other name.
pub fn parse_record_name(name: &str) -> Option<FanRecordName> {
    let rest = name.strip_prefix(FAN_RECORD_PREFIX)?;
    if is_request_id(rest) {
        return Some(FanRecordName::Request(rest.to_string()));
    }
    let (id, index) = rest.split_once('-')?;
    let canonical = !index.is_empty()
        && index.bytes().all(|b| b.is_ascii_digit())
        && (index == "0" || !index.starts_with('0'));
    if !is_request_id(id) || !canonical {
        return None;
    }
    Some(FanRecordName::Result {
        request: id.to_string(),
        index: index.parse().ok()?,
    })
}

/// Where one index of a fan stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum IndexState {
    /// Written with the request, not yet given to a hosted job.
    Requested,
    /// Given to the hosted jobs of this round.
    Dispatched(u32),
    /// Its job ended without a result; it waits for another round.
    Retry,
    /// The starting job runs it itself; no hosted job may.
    Local,
    /// The fan ended before it ran.
    Canceled,
}

impl IndexState {
    fn name(self) -> &'static str {
        match self {
            IndexState::Requested => "requested",
            IndexState::Dispatched(_) => "dispatched",
            IndexState::Retry => "retry",
            IndexState::Local => "local",
            IndexState::Canceled => "canceled",
        }
    }
}

impl fmt::Display for IndexState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexState::Dispatched(round) => write!(f, "dispatched-{round}"),
            other => f.write_str(other.name()),
        }
    }
}

impl From<IndexState> for String {
    fn from(state: IndexState) -> String {
        state.to_string()
    }
}

impl TryFrom<String> for IndexState {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Ok(match text.as_str() {
            "requested" => IndexState::Requested,
            "retry" => IndexState::Retry,
            "local" => IndexState::Local,
            "canceled" => IndexState::Canceled,
            other => match other.strip_prefix("dispatched-").map(str::parse) {
                Some(Ok(round)) => IndexState::Dispatched(round),
                _ => return Err(format!("unknown index state \"{other}\"")),
            },
        })
    }
}

/// One dispatch of branch jobs: the indexes it gave out and when (unix seconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub round: u32,
    pub indexes: Vec<u32>,
    pub dispatched_at: u64,
}

/// JSON values kept as JSON text inside a TOML body, so nulls and nesting survive.
mod json_text {
    use serde::de::{DeserializeOwned, Error as _};
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let text = serde_json::to_string(value).map_err(S::Error::custom)?;
        serializer.serialize_str(&text)
    }

    pub fn deserialize<'de, T: DeserializeOwned, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        let text = String::deserialize(deserializer)?;
        serde_json::from_str(&text).map_err(D::Error::custom)
    }
}

/// The body of `hosted/fan-<id>`: everything a branch job needs to run one item of the fan
/// without the starting job's state, and where each index stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FanRequest {
    /// The workflow run that spreads the fan.
    pub run: String,
    /// The attempt of that run.
    pub attempt: u32,
    pub workflow: String,
    pub layer: String,
    /// The commit the workflow definition is read at.
    pub definition_commit: String,
    /// The fan key in the run.
    pub fan: String,
    /// The node each branch runs.
    pub node: String,
    /// The commit each branch starts from (pushed to [`head_ref`]).
    pub head: String,
    /// The declared code repository the refs live on.
    pub repository: String,
    /// The runner label the branch jobs run on.
    pub label: String,
    /// When the request was written, in unix seconds.
    pub created_at: u64,
    /// The class of the job that wrote the request, which its demand takes in the fair order.
    /// Not part of [`FanRequest::id`]; a request written without one is a `step`.
    #[serde(default)]
    pub class: WorkClass,
    /// [`branch_list`] of `items`, recorded so both sides can compare.
    pub branch_list: String,
    /// One item per branch, in branch order.
    #[serde(with = "json_text")]
    pub items: Vec<Value>,
    /// The run's inputs the node reads, frozen at request time.
    #[serde(with = "json_text")]
    pub inputs: BTreeMap<String, Value>,
    /// The results of the keys upstream of the fan the node reads, by key.
    #[serde(with = "json_text")]
    pub upstream: BTreeMap<String, Value>,
    /// One state per item, then one per side.
    pub indexes: Vec<IndexState>,
    /// The hosted job that wrote the request.
    pub driver: HostedRun,
    #[serde(default)]
    pub rounds: Vec<Round>,
    /// Who started the run, as its record words it (`lane`, `person`, `healer`, ...); empty when
    /// it was not known. A branch job runs its node under it, so a branch of a run whose starter
    /// is unknown or the healer is refused until the rules added to such a run are read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub started_by: String,
    /// The node of each index, in branch order; empty when every index runs `node`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    /// The node of each side index, which run with no item. Indexes `0..items.len()` run `node`
    /// (or `nodes[i]` when `nodes` is non-empty) with their item; indexes
    /// `items.len()..items.len() + sides.len()` run `sides[i - items.len()]` with no item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sides: Vec<String>,
    /// The task the run works on, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The results of the run's nodes the branches read, by node, each as JSON.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "json_text"
    )]
    pub results: BTreeMap<String, Value>,
    /// The branch the run's checkout is on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The branch of the run's worktree.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_branch: String,
    /// The task's base branch.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_branch: String,
    /// The frozen text of each builtin node, by node.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frozen: BTreeMap<String, String>,
    /// The file names each node declares, by node. Not part of [`FanRequest::id`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, Vec<String>>,
}

impl FanRequest {
    /// This request's [`request_id_with_sides`].
    pub fn id(&self) -> String {
        request_id_with_sides(
            &self.run,
            self.attempt,
            &self.fan,
            &self.node,
            &self.head,
            &self.nodes,
            &self.sides,
        )
    }

    /// The node index `i` runs and its item (none for a side index); `None` past the last index.
    pub fn index_node(&self, i: usize) -> Option<(&str, Option<&Value>)> {
        let items = self.items.len();
        if i < items {
            let node = if self.nodes.is_empty() {
                self.node.as_str()
            } else {
                self.nodes.get(i)?.as_str()
            };
            return Some((node, Some(&self.items[i])));
        }
        self.sides.get(i - items).map(|side| (side.as_str(), None))
    }

    /// Reads a TOML body.
    pub fn parse(body: &str) -> Result<Self, String> {
        toml::from_str(body).map_err(|error| error.to_string())
    }

    /// The TOML body.
    pub fn to_toml_string(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

/// Why a branch failed, as its result keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The failure reason's label.
    pub reason: String,
    #[serde(default)]
    pub detail: String,
}

/// One declared file of a branch, as its result reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReport {
    /// The entry's declared position.
    pub slot: u8,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub bytes: u64,
    /// Whether the file was absent when the branch finished.
    #[serde(default)]
    pub missing: bool,
    #[serde(default)]
    pub sha256: String,
    /// The key of the record holding the file ([`file_key`]), when the branch wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
}

/// The body of `hosted/fan-<id>-<i>`, written once by the branch job of index `i`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FanResult {
    /// The request id.
    pub request: String,
    pub index: u32,
    pub round: u32,
    /// The node's result, when it finished.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "json_text_option"
    )]
    pub result: Option<Value>,
    /// Why the branch job could not run it (the starting job runs it instead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// The ref the branch's work was pushed to, when it pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_sha: Option<String>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub elapsed_ms: u64,
    /// Why it failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    /// The key of the evidence record ([`evidence_key`]), when the branch wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// The declared files the branch reports, in slot order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileReport>,
}

mod json_text_option {
    use serde::{Deserializer, Serializer};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(
        value: &Option<Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => super::json_text::serialize(value, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Value>, D::Error> {
        super::json_text::deserialize(deserializer).map(Some)
    }
}

impl FanResult {
    /// Reads a TOML body.
    pub fn parse(body: &str) -> Result<Self, String> {
        toml::from_str(body).map_err(|error| error.to_string())
    }

    /// The TOML body.
    pub fn to_toml_string(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

/// A transition that may not apply, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// What [`request`] decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Requested {
    /// No record exists: write this one create-only.
    Write(FanRequest),
    /// The same request exists (a restarted driver): use it as it is, write nothing.
    Adopted(FanRequest),
}

/// The first field in which `existing` and `new` describe different requests.
fn differing_field(existing: &FanRequest, new: &FanRequest) -> Option<&'static str> {
    [
        ("run", existing.run == new.run),
        ("attempt", existing.attempt == new.attempt),
        ("fan", existing.fan == new.fan),
        ("node", existing.node == new.node),
        ("head", existing.head == new.head),
        ("nodes", existing.nodes == new.nodes),
        ("sides", existing.sides == new.sides),
        ("files", existing.files == new.files),
        ("task", existing.task == new.task),
        ("branch_list", existing.branch_list == new.branch_list),
        (
            "definition_commit",
            existing.definition_commit == new.definition_commit,
        ),
    ]
    .into_iter()
    .find_map(|(field, same)| (!same).then_some(field))
}

/// Decides the write of `new` given the record `existing` read at its key (none when absent).
/// `new` must be whole: its `branch_list` that of its items and one `requested` state per item.
pub fn request(existing: Option<&FanRequest>, new: FanRequest) -> Result<Requested, Refused> {
    let id = new.id();
    if new.branch_list != branch_list(&new.items) {
        return Err(Refused(format!(
            "request {id}: branch_list does not match its items"
        )));
    }
    if new.indexes.len() != new.items.len() + new.sides.len()
        || new.indexes.iter().any(|s| *s != IndexState::Requested)
    {
        return Err(Refused(format!(
            "request {id}: it needs one requested state per item and side"
        )));
    }
    let Some(existing) = existing else {
        return Ok(Requested::Write(new));
    };
    match differing_field(existing, &new) {
        None => Ok(Requested::Adopted(existing.clone())),
        Some(field) => Err(Refused(format!("request {id} exists with another {field}"))),
    }
}

fn state_at(req: &FanRequest, index: u32) -> Result<IndexState, Refused> {
    req.indexes.get(index as usize).copied().ok_or_else(|| {
        Refused(format!(
            "request {}: no index {index} (it has {})",
            req.id(),
            req.indexes.len()
        ))
    })
}

fn refuse(req: &FanRequest, index: u32, action: &str, state: IndexState) -> Refused {
    Refused(format!(
        "request {}: index {index} cannot be {action}: it is {}",
        req.id(),
        state.name()
    ))
}

/// Gives `indexes` to the hosted jobs of `round`, dispatched at `dispatched_at` (unix seconds).
/// Each must be `requested` or `retry`; the round must be new.
pub fn mark_dispatched(
    req: &FanRequest,
    indexes: &[u32],
    round: u32,
    dispatched_at: u64,
) -> Result<FanRequest, Refused> {
    if indexes.is_empty() {
        return Err(Refused(format!(
            "request {}: a round needs at least one index",
            req.id()
        )));
    }
    if req.rounds.iter().any(|r| r.round == round) {
        return Err(Refused(format!(
            "request {}: round {round} was dispatched already",
            req.id()
        )));
    }
    let mut next = req.clone();
    let mut seen = BTreeSet::new();
    for &index in indexes {
        let state = state_at(req, index)?;
        if !matches!(state, IndexState::Requested | IndexState::Retry) || !seen.insert(index) {
            return Err(refuse(req, index, "dispatched", state));
        }
        next.indexes[index as usize] = IndexState::Dispatched(round);
    }
    next.rounds.push(Round {
        round,
        indexes: indexes.to_vec(),
        dispatched_at,
    });
    Ok(next)
}

/// Marks a dispatched `index` whose job ended without a result for another round.
pub fn retry(req: &FanRequest, index: u32) -> Result<FanRequest, Refused> {
    let state = state_at(req, index)?;
    if !matches!(state, IndexState::Dispatched(_)) {
        return Err(refuse(req, index, "retried", state));
    }
    let mut next = req.clone();
    next.indexes[index as usize] = IndexState::Retry;
    Ok(next)
}

/// Takes `index` back to the starting job, which runs it itself; no hosted job may run it then.
pub fn take_local(req: &FanRequest, index: u32) -> Result<FanRequest, Refused> {
    let state = state_at(req, index)?;
    if matches!(state, IndexState::Local | IndexState::Canceled) {
        return Err(refuse(req, index, "taken local", state));
    }
    let mut next = req.clone();
    next.indexes[index as usize] = IndexState::Local;
    Ok(next)
}

/// Ends the fan: every index not run by the starting job becomes `canceled`.
pub fn cancel_all(req: &FanRequest) -> FanRequest {
    let mut next = req.clone();
    for state in &mut next.indexes {
        if *state != IndexState::Local {
            *state = IndexState::Canceled;
        }
    }
    next
}

/// How many hosted branch jobs are live: indexes `dispatched` with no result yet, over every
/// request given with the results read for it.
pub fn live_jobs<'a>(
    records: impl IntoIterator<Item = (&'a FanRequest, &'a [FanResult])>,
) -> usize {
    records
        .into_iter()
        .map(|(req, results)| {
            let id = req.id();
            let done: BTreeSet<u32> = results
                .iter()
                .filter(|result| result.request == id)
                .map(|result| result.index)
                .collect();
            req.indexes
                .iter()
                .enumerate()
                .filter(|(index, state)| {
                    matches!(state, IndexState::Dispatched(_)) && !done.contains(&(*index as u32))
                })
                .count()
        })
        .sum()
}

/// The refusal of a request whose recorded head, branch list or definition commit differs from
/// what the reader computed ("request f... mismatch: head"), naming the first differing field.
pub fn mismatch(
    req: &FanRequest,
    head: &str,
    branch_list: &str,
    definition_commit: &str,
) -> Option<String> {
    let field = [
        ("head", req.head == head),
        ("branch_list", req.branch_list == branch_list),
        (
            "definition_commit",
            req.definition_commit == definition_commit,
        ),
    ]
    .into_iter()
    .find_map(|(field, same)| (!same).then_some(field))?;
    Some(format!("request {} mismatch: {field}", req.id()))
}

/// The profile variables of a branch node, split by [`branch_dropped`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BranchVariables {
    pub kept: Vec<Variable>,
    pub dropped: Vec<Variable>,
}

/// What a branch job runs, which decides whether it needs the agent credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchKind {
    /// An agent node: it keeps the agent credential.
    Agent,
    /// A program node.
    Program,
    /// A checks node.
    Checks,
}

/// The rule for what a branch node does not receive: every variable bound to a declared code
/// repository's token (any of its named tokens, or its read token) or to an engine-only secret of `settings` (the project
/// token, the wake token, the Actions credential and, with alerts on, the alert token) is dropped,
/// and so is the agent credential for any `kind` but [`BranchKind::Agent`]; the rest are kept, in
/// order.
pub fn branch_dropped(
    settings: &HostedSettings,
    repositories: &[DeclaredRepository],
    variables: &[Variable],
    kind: BranchKind,
) -> BranchVariables {
    let mut withheld = engine_only_names(settings);
    if kind != BranchKind::Agent {
        withheld.extend(settings.tokens.agent.as_deref());
    }
    // Every declared secret of each repository, `ship` as much as the default: a branch job holds
    // only the default token, and a node variable bound to another would read nothing or leak.
    let token_secrets: Vec<String> = repositories
        .iter()
        .flat_map(|repository| repository.token_secrets())
        .collect();
    withheld.extend(token_secrets.iter().map(String::as_str));
    for repository in repositories {
        withheld.extend(repository.token.as_deref());
        withheld.extend(repository.read_token.as_deref());
    }
    let (dropped, kept) = variables.iter().cloned().partition(|variable| {
        variable
            .secret
            .as_deref()
            .is_some_and(|secret| withheld.contains(secret))
    });
    BranchVariables { kept, dropped }
}
