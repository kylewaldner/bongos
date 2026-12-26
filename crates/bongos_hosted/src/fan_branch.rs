//! The branch job of a fan-out spread over hosted jobs: `github branch --request <id> --round
//! <r> --index <i>`, one matrix job of the fan workflow, run by the engine host of the job's
//! checkout.
//!
//! [`run_branch`] reads the request `hosted/fan-<id>` and refuses one whose recorded
//! `branch_list` or `definition_commit` differs from what this job computes, before it reads
//! anything else ("request f... mismatch: branch_list"). It skips (exit 0) a request or index that
//! is not there and an index whose state is not `dispatched` in this round (a `local`, `canceled`,
//! `retry` or `requested` index, or one dispatched to another round). It then fetches the fan's
//! `head` ref from the task's code repository, refuses a head that is not the recorded one, and
//! only then reads the index's result record: an index that has a result is skipped. The node
//! runs detached ([`BranchHost::run_node`]) with the profile's environment less every variable
//! [`fan::branch_dropped`] drops ([`branch_env`]), so the node holds no repository token, project
//! token, wake token or Actions credential, whatever the profile binds. A node that finished is
//! pushed to `branch-<i>-r<round>` create-only, and only then is the result written create-only,
//! so a result always names a ref that exists.
//!
//! A fetch, push or read that fails writes no result: the driver's loss rule runs the index
//! again. A head ref that is not there is no transient failure: its result is the failure
//! `RepositoryUnavailable`. Of two jobs of one index one stands: a ref another job pushed at
//! another commit, or a result another job wrote, makes this one change nothing and exit 0.
//!
//! The index runs [`FanRequest::index_node`]: `nodes[i]` of a list fan (it gets no item then),
//! else the request's `node` with its item; an index past the items runs its side node with no
//! item.
//! A program or checks branch ([`BranchKind`]) holds no agent credential either, and what it
//! reports (its result, its failure and its evidence bundle) passes through the job's
//! [`Scrub`] first; with no scrub the branch answers [`UNSCRUBBED`] and runs nothing. An agent
//! branch reports as it always has. A bundle is written create-only to the round's evidence
//! record ([`fan::evidence_record`]) before the result, which names it: a result never names
//! evidence that is not there, and a failed evidence write writes no result.

use std::collections::BTreeSet;

use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::fan::{
    self, BranchKind, Failure, FanRequest, FanResult, FileReport, IndexState, branch_ref,
    evidence_key, evidence_record, file_key, file_record, head_ref, request_record, result_record,
};
use bongos_project_profile_model::format::Variable;
use bongos_project_repo_model::DeclaredRepository;
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow_model::branch_files::{CollectedFile, FILE_BYTES_DEFAULT, FileDecl};
use bongos_workflow_model::{EnvEdit, FailureReason};
use serde_json::Value;

use crate::dispatch::{PassWrite, Records};
use crate::fan::FanStore;
use crate::scrub::Scrub;
use bongos_workflow_model::branch_files::{sha256_text, size_text};

/// The answer of a program or checks branch when the job has no scrub for what it would report.
pub const UNSCRUBBED: &str = "evidence cannot be scrubbed";

/// The job ran its node and wrote its result, or had nothing to do.
pub const EXIT_DONE: i32 = 0;
/// The job wrote no result: a read, fetch, push or write failed, or the request was refused.
pub const EXIT_FAILED: i32 = 1;

/// Which branch of which request this job runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchJob {
    pub request: String,
    pub round: u32,
    pub index: u32,
}

/// What a create-only push of the branch ref did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// The ref is at the commit now (it was created, or was already there at that commit).
    At,
    /// Another job's push holds the ref at another commit: that job stands.
    Taken,
}

/// The one branch the node runs as: everything [`BranchHost::run_node`] needs.
#[derive(Clone, Debug, PartialEq)]
pub struct BranchRun {
    pub request: FanRequest,
    pub id: String,
    pub index: u32,
    pub round: u32,
    /// The head commit, fetched into the task repository's clone.
    pub head: String,
    /// The node this index runs: `nodes[index]` of a list fan, the side node of a side index,
    /// else the request's `node`.
    pub node: String,
    /// What that node is.
    pub kind: BranchKind,
    /// The item of this index; `None` for a list fan, whose branches are its nodes, and for a
    /// side index.
    pub item: Option<Value>,
    /// The local branch the node's work lands on.
    pub branch: String,
    /// The node's environment edits: the profile's, less what [`branch_env`] drops.
    pub env: Vec<EnvEdit>,
}

/// What the node did.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeOutcome {
    Finished {
        result: Option<Value>,
        failure: Option<Failure>,
        cost_usd: f64,
        elapsed_ms: u64,
        /// The commit the node's branch is at; `None` when git could not say.
        branch_tip: Option<String>,
        /// The evidence a detached built-in left for the starting job to adopt.
        bundle: Option<String>,
        /// The files the node declares, read from its worktree, in declared order; empty for a
        /// node that declares none or that failed.
        files: Vec<CollectedFile>,
    },
    /// The node needs what a branch job does not have; the starting job runs it.
    Unavailable(String),
}

/// The engine host as the branch job uses it: the shared state ([`FanStore`]), the definitions,
/// the task's code repository and the node runner. Every method blocks.
pub trait BranchHost: FanStore {
    /// The commit this job reads the request's workflow definition at.
    fn definition_commit(&self, request: &FanRequest) -> Result<String, String>;
    /// Fetches `ref_name` from the request's code repository; the commit it is at, or `None`
    /// when the repository has no such ref.
    fn fetch_head(&self, request: &FanRequest, ref_name: &str) -> Result<Option<String>, String>;
    /// The environment edits the profile gives a lane job of the request's runner label.
    fn profile_env(&self, request: &FanRequest) -> Vec<EnvEdit>;
    /// What the definition's node `node` is; `None` when the definition has no such node.
    fn node_kind(&self, node: &str) -> Option<BranchKind>;
    /// The files the definition's node `node` declares, in declared order.
    fn file_decls(&self, _node: &str) -> Vec<FileDecl> {
        Vec::new()
    }
    /// Runs the node, blocking until it ends.
    fn run_node(&self, run: &BranchRun) -> NodeOutcome;
    /// Creates `ref_name` at `commit` on the request's code repository, create-only.
    fn push_create(
        &self,
        request: &FanRequest,
        ref_name: &str,
        commit: &str,
    ) -> Result<Pushed, String>;
}

/// What the job did, with the line its log gets.
#[derive(Clone, Debug, PartialEq)]
pub enum BranchEnd {
    /// Nothing to do, or another job stands; nothing was written.
    Skipped(String),
    /// The result was written.
    Wrote(FanResult),
    /// The request is not the one this job computes; nothing was read past it.
    Refused(String),
    /// A call failed; no result was written.
    Failed(String),
}

impl BranchEnd {
    pub fn code(&self) -> i32 {
        match self {
            BranchEnd::Skipped(_) | BranchEnd::Wrote(_) => EXIT_DONE,
            BranchEnd::Refused(_) | BranchEnd::Failed(_) => EXIT_FAILED,
        }
    }

    /// The line for the job's log: ids, indexes and reasons, never node or task text.
    pub fn text(&self) -> String {
        match self {
            BranchEnd::Skipped(why) => format!("skipped: {why}"),
            BranchEnd::Wrote(result) => {
                let what = if result.unavailable.is_some() {
                    "unavailable here".to_string()
                } else if let Some(failure) = &result.failure {
                    format!("failed ({})", failure.reason)
                } else {
                    "finished".to_string()
                };
                format!(
                    "request {} index {} round {}: {what}; the result is written",
                    result.request, result.index, result.round
                )
            }
            BranchEnd::Refused(why) => format!("refused: {why}"),
            BranchEnd::Failed(why) => format!("failed, no result written: {why}"),
        }
    }
}

/// The local branch the node of `index` works on in `round`.
pub fn local_branch(id: &str, index: u32, round: u32) -> String {
    format!("bongos-fan/{id}/branch-{index}-r{round}")
}

/// The profile variable an environment edit stands for, as [`fan::branch_dropped`] reads it.
fn variable_of(edit: &EnvEdit) -> Option<Variable> {
    let (name, secret) = match edit {
        EnvEdit::SetSecret { name, secret, .. } | EnvEdit::Refused { name, secret } => {
            (name, Some(secret.clone()))
        }
        EnvEdit::Set { name, .. } | EnvEdit::Unset { name } => (name, None),
        EnvEdit::PrependPath { .. } => return None,
    };
    Some(Variable {
        name: name.clone(),
        secret,
        ..Variable::default()
    })
}

/// The node's environment of a branch job: `edits` (the profile's) less every edit of a variable
/// [`fan::branch_dropped`] drops for a node of `kind`, by name, so no scope sets it again.
/// Answers the kept edits and the dropped names.
pub fn branch_env(
    settings: &HostedSettings,
    repositories: &[DeclaredRepository],
    edits: Vec<EnvEdit>,
    kind: BranchKind,
) -> (Vec<EnvEdit>, BTreeSet<String>) {
    let variables: Vec<Variable> = edits.iter().filter_map(variable_of).collect();
    let split = fan::branch_dropped(settings, repositories, &variables, kind);
    let dropped: BTreeSet<String> = split.dropped.into_iter().map(|v| v.name).collect();
    let kept = edits
        .into_iter()
        .filter(|edit| match edit {
            EnvEdit::Set { name, .. }
            | EnvEdit::Unset { name }
            | EnvEdit::SetSecret { name, .. }
            | EnvEdit::Refused { name, .. } => !dropped.contains(name),
            EnvEdit::PrependPath { .. } => true,
        })
        .collect();
    (kept, dropped)
}

/// What the branch job reads besides the request: the hosted settings and the declared code
/// repositories ([`fan::branch_dropped`]'s inputs), and the job's scrub (`None` when it has none
/// to build: a program or checks branch then answers [`UNSCRUBBED`]).
pub struct BranchContext<'a> {
    pub settings: &'a HostedSettings,
    pub repositories: &'a [DeclaredRepository],
    pub scrub: Option<&'a Scrub>,
}

/// The node index `index` of `request` runs ([`FanRequest::index_node`]): `nodes[index]` of a
/// list fan, the side node of a side index, else `node`. A request with no sides names `node`
/// past its items too, as it always has.
pub fn node_of(request: &FanRequest, index: u32) -> Option<&str> {
    match request.index_node(index as usize) {
        Some((node, _)) => Some(node),
        None if request.sides.is_empty() && request.nodes.is_empty() => Some(request.node.as_str()),
        None => None,
    }
}

/// `value` with every string in it, and every object key, scrubbed.
fn scrub_value(scrub: &Scrub, value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(scrub.text(&text)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| scrub_value(scrub, item))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, item)| (scrub.text(&name), scrub_value(scrub, item)))
                .collect(),
        ),
        other => other,
    }
}

fn scrub_toml(scrub: &Scrub, value: toml::Value) -> toml::Value {
    match value {
        toml::Value::String(text) => toml::Value::String(scrub.text(&text)),
        toml::Value::Array(items) => toml::Value::Array(
            items
                .into_iter()
                .map(|item| scrub_toml(scrub, item))
                .collect(),
        ),
        toml::Value::Table(table) => toml::Value::Table(
            table
                .into_iter()
                .map(|(name, item)| (name, scrub_toml(scrub, item)))
                .collect(),
        ),
        other => other,
    }
}

/// The bundle `bundle` (a TOML document) with every string in it scrubbed; `None` when it is not
/// TOML, so it cannot be scrubbed.
fn scrub_bundle(scrub: &Scrub, bundle: &str) -> Option<String> {
    let table: toml::Table = toml::from_str(bundle).ok()?;
    let toml::Value::Table(table) = scrub_toml(scrub, toml::Value::Table(table)) else {
        return None;
    };
    toml::to_string(&table).ok()
}

/// The job: read, check, fetch, run, push, then write. See the module's documentation.
pub fn run_branch(host: &dyn BranchHost, job: &BranchJob, context: &BranchContext) -> BranchEnd {
    let id = job.request.as_str();
    let index = job.index;
    let round = job.round;
    let key = request_record(id);
    let records = match host.read_fresh(std::slice::from_ref(&key)) {
        Ok(records) => records,
        Err(error) => return BranchEnd::Failed(format!("request {id}: not read: {error}")),
    };
    let Some(stored) = records.get(&key) else {
        return BranchEnd::Skipped(format!("request {id} is not there"));
    };
    let request = match FanRequest::parse(&stored.body) {
        Ok(request) => request,
        Err(error) => return BranchEnd::Failed(format!("request {id}: unreadable: {error}")),
    };
    if request.id() != id {
        return BranchEnd::Refused(format!("request {id} mismatch: id"));
    }
    let definition_commit = match host.definition_commit(&request) {
        Ok(commit) => commit,
        Err(error) => {
            return BranchEnd::Failed(format!("request {id}: the definition is not read: {error}"));
        }
    };
    let items = fan::branch_list(&request.items);
    if let Some(text) = fan::mismatch(&request, &request.head, &items, &definition_commit) {
        return BranchEnd::Refused(text);
    }
    let Some(state) = request.indexes.get(index as usize).copied() else {
        return BranchEnd::Skipped(format!("request {id} has no index {index}"));
    };
    if state != IndexState::Dispatched(round) {
        return BranchEnd::Skipped(format!(
            "request {id} index {index} is {state}, not dispatched-{round}"
        ));
    }
    let Some((node, item)) = request
        .index_node(index as usize)
        .map(|(node, item)| (node.to_string(), item.cloned()))
    else {
        return BranchEnd::Skipped(format!("request {id} has no item {index}"));
    };
    let head = match host.fetch_head(&request, &head_ref(id)) {
        Ok(Some(head)) => head,
        Ok(None) => {
            let failure = Failure {
                reason: FailureReason::RepositoryUnavailable.label().to_string(),
                detail: format!(
                    "the head ref {} is not on the code repository",
                    head_ref(id)
                ),
            };
            let result = FanResult {
                failure: Some(failure),
                ..empty_result(id, index, round)
            };
            return finish(host, job, result);
        }
        Err(error) => {
            return BranchEnd::Failed(format!("request {id}: the head was not fetched: {error}"));
        }
    };
    if let Some(text) = fan::mismatch(&request, &head, &items, &definition_commit) {
        return BranchEnd::Refused(text);
    }
    match existing_result(host, id, index) {
        Ok(None) => {}
        Ok(Some(_)) => {
            return BranchEnd::Skipped(format!("request {id} index {index} has a result"));
        }
        Err(error) => return BranchEnd::Failed(error),
    }
    // A node the definition does not know fails in the run; until then it is held to a
    // program's rules, which give it the least.
    let kind = host.node_kind(&node).unwrap_or(BranchKind::Program);
    let scrub = match (kind, context.scrub) {
        (BranchKind::Agent, _) => None,
        (_, Some(scrub)) => Some(scrub),
        (_, None) => {
            let result = FanResult {
                unavailable: Some(UNSCRUBBED.to_string()),
                ..empty_result(id, index, round)
            };
            return finish(host, job, result);
        }
    };
    // An agent node with declared files and no scrub could not bring them back: refuse before
    // the agent runs and is paid for.
    if kind == BranchKind::Agent && context.scrub.is_none() && !host.file_decls(&node).is_empty() {
        let result = FanResult {
            unavailable: Some(UNSCRUBBED.to_string()),
            ..empty_result(id, index, round)
        };
        return finish(host, job, result);
    }
    let (env, _) = branch_env(
        context.settings,
        context.repositories,
        host.profile_env(&request),
        kind,
    );
    let run = BranchRun {
        id: id.to_string(),
        index,
        round,
        head,
        node,
        kind,
        // A list fan's branches are its nodes, and a side has none: there is no item to give.
        item: item.filter(|_| request.nodes.is_empty()),
        branch: local_branch(id, index, round),
        env,
        request,
    };
    let result = match host.run_node(&run) {
        // A program or checks branch's reason is scrubbed like the rest of what it reports.
        NodeOutcome::Unavailable(reason) => FanResult {
            unavailable: Some(match scrub {
                Some(scrub) => scrub.text(&reason),
                None => reason,
            }),
            ..empty_result(id, index, round)
        },
        NodeOutcome::Finished {
            mut result,
            mut failure,
            cost_usd,
            elapsed_ms,
            branch_tip,
            mut bundle,
            files,
        } => {
            if let Some(scrub) = scrub {
                result = result.map(|value| scrub_value(scrub, value));
                if let Some(failure) = &mut failure {
                    failure.detail = scrub.text(&failure.detail);
                }
                if let Some(text) = bundle {
                    let Some(scrubbed) = scrub_bundle(scrub, &text) else {
                        let result = FanResult {
                            unavailable: Some(UNSCRUBBED.to_string()),
                            ..empty_result(id, index, round)
                        };
                        return finish(host, job, result);
                    };
                    // The scrub and the rewrite may lengthen a bundle the node fitted to the
                    // limit: one past it fails, as a bundle that does not fit does on the node.
                    let limit = context.settings.fan.evidence_bytes as usize;
                    if scrubbed.len() > limit {
                        result = None;
                        failure = Some(Failure {
                            reason: FailureReason::ProgramResultInvalid.label().to_string(),
                            detail: format!(
                                "its scrubbed evidence is {} bytes, above the limit of {limit} \
                                 (fan.evidence_bytes)",
                                scrubbed.len()
                            ),
                        });
                        bundle = None;
                    } else {
                        bundle = Some(scrubbed);
                    }
                }
            } else {
                // An agent node leaves no evidence; nothing unscrubbed is written for one.
                bundle = None;
            }
            // The files of a node that finished: scrubbed, and held to their limits as scrubbed.
            let mut file_bodies: Vec<(u8, String)> = Vec::new();
            let mut reports: Vec<FileReport> = Vec::new();
            if failure.is_none() && !files.is_empty() {
                let Some(scrub) = context.scrub else {
                    let result = FanResult {
                        unavailable: Some(UNSCRUBBED.to_string()),
                        ..empty_result(id, index, round)
                    };
                    return finish(host, job, result);
                };
                let decls = host.file_decls(&run.node);
                for (at, file) in files.iter().enumerate() {
                    let slot = at as u8;
                    let mut report = FileReport {
                        slot,
                        name: file.name.clone(),
                        path: file.path.clone(),
                        bytes: file.bytes,
                        missing: file.missing,
                        sha256: file.sha256.clone(),
                        record: None,
                    };
                    if let Some(text) = &file.text {
                        let scrubbed = scrub.text(text);
                        let limit = decls
                            .iter()
                            .find(|decl| decl.name == file.name)
                            .map_or(FILE_BYTES_DEFAULT, FileDecl::limit);
                        if scrubbed.len() as u64 > limit {
                            result = None;
                            failure = Some(Failure {
                                reason: FailureReason::OutputFileInvalid.label().to_string(),
                                detail: format!(
                                    "{}: {}: {} is {} after the scrub, above max_bytes {}",
                                    run.node,
                                    file.name,
                                    file.path,
                                    size_text(scrubbed.len() as u64),
                                    size_text(limit)
                                ),
                            });
                            break;
                        }
                        // The report describes the scrubbed body, never the unscrubbed text.
                        report.bytes = scrubbed.len() as u64;
                        report.sha256 = sha256_text(scrubbed.as_bytes());
                        report.record = Some(file_key(id, index, round, slot));
                        file_bodies.push((slot, scrubbed));
                    }
                    reports.push(report);
                }
            }
            let mut done = FanResult {
                result,
                failure,
                cost_usd,
                elapsed_ms,
                ..empty_result(id, index, round)
            };
            // Only a branch that finished brings its work back; a failure is run again by the
            // starting job from the head, as on a PC.
            if done.failure.is_none() {
                let Some(tip) = branch_tip else {
                    return BranchEnd::Failed(format!(
                        "request {id} index {index}: the node's branch tip is not known"
                    ));
                };
                let name = branch_ref(id, index, round);
                match host.push_create(&run.request, &name, &tip) {
                    Ok(Pushed::At) => {}
                    Ok(Pushed::Taken) => {
                        return BranchEnd::Skipped(format!(
                            "request {id} index {index}: another job pushed {name}"
                        ));
                    }
                    Err(error) => {
                        return BranchEnd::Failed(format!(
                            "request {id} index {index}: {name} was not pushed: {error}"
                        ));
                    }
                }
                done.branch_ref = Some(name);
                done.branch_sha = Some(tip);
            }
            if done.failure.is_none() {
                for (slot, body) in file_bodies {
                    let key = file_record(id, index, round, slot);
                    match write_create_only(host, job, key, body, "a file") {
                        Ok(true) => {}
                        Ok(false) => {
                            return BranchEnd::Skipped(format!(
                                "request {id} index {index}: another job's file stands"
                            ));
                        }
                        Err(error) => return BranchEnd::Failed(error),
                    }
                }
                done.files = reports;
            }
            if let Some(bundle) = bundle {
                let key = evidence_record(id, index, round);
                match write_create_only(host, job, key, bundle, "the evidence") {
                    Ok(true) => {}
                    Ok(false) => {
                        return BranchEnd::Skipped(format!(
                            "request {id} index {index}: another job's evidence stands"
                        ));
                    }
                    Err(error) => return BranchEnd::Failed(error),
                }
                done.evidence = Some(evidence_key(id, index, round));
            }
            done
        }
    };
    finish(host, job, result)
}

/// Writes `body` to the record `key`, create-only; `false` when another job's body stands there.
/// A write that errs is read back: our own body (the answer was lost) is written, another body is
/// another job's. `what` names the record in the failure.
fn write_create_only(
    host: &dyn BranchHost,
    job: &BranchJob,
    key: RecordKey,
    body: String,
    what: &str,
) -> Result<bool, String> {
    let written = host.swap(vec![PassWrite {
        key: key.clone(),
        expected: None,
        body: body.clone(),
    }]);
    let Err(error) = written else {
        return Ok(true);
    };
    let failed = |why: String| {
        format!(
            "request {} index {}: {what} was not written: {why}",
            job.request, job.index
        )
    };
    let records = host
        .read_fresh(std::slice::from_ref(&key))
        .map_err(|read| failed(format!("{error}; reading it back: {read}")))?;
    match records.get(&key) {
        Some(stored) => Ok(stored.body == body),
        None => Err(failed(error)),
    }
}

fn empty_result(id: &str, index: u32, round: u32) -> FanResult {
    FanResult {
        request: id.to_string(),
        index,
        round,
        result: None,
        unavailable: None,
        branch_ref: None,
        branch_sha: None,
        cost_usd: 0.0,
        elapsed_ms: 0,
        failure: None,
        evidence: None,
        files: Default::default(),
    }
}

/// The result record of `index` as it stands, `None` when there is none.
fn existing_result(host: &dyn BranchHost, id: &str, index: u32) -> Result<Option<String>, String> {
    let key = result_record(id, index);
    let records: Records = host
        .read_fresh(std::slice::from_ref(&key))
        .map_err(|error| format!("request {id} index {index}: the result is not read: {error}"))?;
    Ok(records.get(&key).map(|stored| stored.body.clone()))
}

/// Writes `result` create-only. A write that errs is read back: our own record (the answer was
/// lost) is written, another job's means that job stands.
fn finish(host: &dyn BranchHost, job: &BranchJob, result: FanResult) -> BranchEnd {
    let key: RecordKey = result_record(&job.request, job.index);
    let body = result.to_toml_string();
    let written = host.swap(vec![PassWrite {
        key,
        expected: None,
        body: body.clone(),
    }]);
    let Err(error) = written else {
        return BranchEnd::Wrote(result);
    };
    match existing_result(host, &job.request, job.index) {
        Ok(Some(stored)) if stored == body => BranchEnd::Wrote(result),
        Ok(Some(_)) => BranchEnd::Skipped(format!(
            "request {} index {}: another job's result stands",
            job.request, job.index
        )),
        Ok(None) | Err(_) => BranchEnd::Failed(format!(
            "request {} index {}: the result was not written: {error}",
            job.request, job.index
        )),
    }
}
