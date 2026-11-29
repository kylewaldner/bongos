//! Queues: items kept in the `queues` namespace of a project's state store, pushed by
//! [`Queues::push`] and claimed by lanes in the pick through [`QueuePulls`].
//!
//! - An item is kept at `item/<queue>/<seq, 20 digits>` and each queue's last sequence number at
//!   `seq/<queue>`, so a prefix scan returns push order.
//! - [`Queues::push`] checks the fields against the queue's declaration at the verified commit
//!   ([`QueueBook`]), refuses a field whose text matches a `project_repository.secret_patterns`
//!   pattern with "item fields hold no secret", and writes the item and its sequence number in one
//!   writer transaction. A refused push writes nothing. A push is never a landing and makes no
//!   working copy; the state store tells its subscribers with `StateEvent::Changed` naming the
//!   namespace `queues`.
//! - [`QueuePulls`] is a pick extension. For a free lane it walks the lane kind's `pulls` entries
//!   of one priority in the order written (`before_picker` before the picker, `after_picker` only
//!   when the picker found nothing) and takes the oldest open item that is eligible: its task (when
//!   the queue sets `task_field`) is in master, no move holds it, no lane job, active run or other
//!   claim is on it; and the entry's workflow has room under its instances, counted in the same
//!   transaction. The claim (`state = Claimed`, the lane, a new run id) is written in the pick's
//!   transaction, so it commits with the lane's job or not at all, and two lanes never take one
//!   item. The lane's owner record is left as it is, and area rules do not apply.
//! - [`QueueClaims`] mirrors the claimed items' tasks of each project, and its live source makes
//!   such a task started while the claim lasts.
//! - The job of an item with no task runs on a run branch of the entry's `repo` from its `base`
//!   (by default the branch the repository's checkout has out), merged into its `merge_into` at
//!   success (nothing is merged with none): a fresh run worktree, since a run with no task does
//!   not run in a lane's tree. An item with a task runs where the lane's jobs on that task run.
//! - Every change of an item's job is settled in the transaction that records it
//!   ([`PickExtension::job_changed`] of [`QueuePulls`]): a success makes the item `Done`; a
//!   failure closes the run first (20's cancel), and on that `Cancelled` the attempt is counted,
//!   the failure recorded and the item reopened, or exhausted once its attempts ran out; a cancel
//!   with no failure reopens it with no attempt; a halted or waiting run keeps the claim; a
//!   refused start reopens it with `refused` set, which pulls skip until a run of its workflow
//!   ends, a verified commit changes, or a pulling lane leaves `Waiting`; a job that never
//!   reached the run engine reopens it with `refused` unset. A failed item job never halts the
//!   lane.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use bongos_lanes::{
    ExtensionPick, JobChange, LaneAfterJob, PickContext, PickExtension, instance_room,
    pick_context, read_state, run_failure, task_active_run, transaction_project,
};
use bongos_lanes_model::{
    AssignedWork, Assignment, ExtensionTree, JobRecord, LaneId, LanesState, RankKey, RunSubject,
    TaskId, short_run,
};
use bongos_pools_model::{
    Claim, ClaimBy, Ended, Failure, Item, ItemRefusal, ItemState, Priority, PullsEntry,
    QUEUES_NAMESPACE, QueueDecl, Stamp, UnattendedFrom, check_fields, item_inputs, item_prefix,
    oldest_takeable, parse_pulls, parse_queues, queue_unattended, secret_field, seq_key,
};
use bongos_project_repo::{
    KvRead, LiveSource, MOVE_CLAIMS_NAMESPACE, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::checks::compile_secret_patterns;
use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};

/// The kind of the work a queue item gives a lane (`AssignedWork::Extension`).
pub const QUEUE_WORK: &str = "queue";

/// The name of the live source of the queue claims.
pub const CLAIMS_SOURCE: &str = "queue claims";

/// The time now, as the records keep it (RFC 3339).
pub type Clock = Arc<dyn Fn() -> String + Send + Sync>;

/// The clock of the system: the time now in UTC, to the second.
pub fn system_clock() -> Clock {
    Arc::new(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// The queue declarations of each project, as its verified commit's `queues/queues.toml` gives
/// them. A project not set yet declares no queue.
#[derive(Clone, Default)]
pub struct QueueBook(Arc<Mutex<BTreeMap<String, Arc<Vec<QueueDecl>>>>>);

impl QueueBook {
    /// Sets the queues of `project` from the text of its `queues/queues.toml` (empty when the
    /// commit has none). A file that does not parse declares no queue; the landing check refuses
    /// such a file.
    pub fn set_text(&self, project: &str, text: &str) {
        let decls = match parse_queues(text) {
            Ok(parsed) => parsed.decls,
            Err(error) => {
                log::warn!(
                    "queues: the queues of {project} do not parse (line {}: {}); none is declared",
                    error.line,
                    error.message
                );
                Vec::new()
            }
        };
        self.set(project, decls);
    }

    pub fn set(&self, project: &str, decls: Vec<QueueDecl>) {
        self.0
            .lock()
            .unwrap()
            .insert(project.to_string(), Arc::new(decls));
    }

    /// The queues `project` declares.
    pub fn queues(&self, project: &str) -> Arc<Vec<QueueDecl>> {
        self.0
            .lock()
            .unwrap()
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    pub fn queue(&self, project: &str, name: &str) -> Option<QueueDecl> {
        self.queues(project)
            .iter()
            .find(|queue| queue.name == name)
            .cloned()
    }
}

fn parse_item(key: &str, value: toml::Value) -> Option<Item> {
    match value.try_into::<Item>() {
        Ok(item) => Some(item),
        Err(error) => {
            log::error!("queues: the item at {key} cannot be read, so it is skipped: {error}");
            None
        }
    }
}

fn parse_items(entries: Vec<(String, toml::Value)>) -> Vec<Item> {
    entries
        .into_iter()
        .filter_map(|(key, value)| parse_item(&key, value))
        .collect()
}

/// The items of `queue`, in push order.
pub fn read_items(kv: &KvRead, queue: &str) -> Result<Vec<Item>> {
    Ok(parse_items(kv.scan(&item_prefix(queue))?))
}

/// Every item of every queue, by queue and then push order.
pub fn read_all_items(kv: &KvRead) -> Result<Vec<Item>> {
    Ok(parse_items(kv.scan("item/")?))
}

fn put_item(tx: &mut StateTx, item: &Item) -> Result<()> {
    let value = toml::Value::try_from(item).context("serializing a queue item")?;
    tx.kv(QUEUES_NAMESPACE).put(&item.key(), value)
}

/// The tasks of the claimed items of `items`, with the claim's text, by task.
fn claimed_tasks(items: &[Item], queues: &[QueueDecl]) -> BTreeMap<String, String> {
    items
        .iter()
        .filter(|item| item.is_claimed())
        .filter_map(|item| {
            let queue = queues.iter().find(|queue| queue.name == item.queue)?;
            let task = item.task(queue)?;
            Some((task.to_string(), claim_text(item)))
        })
        .collect()
}

fn claim_text(item: &Item) -> String {
    let by = match item.claim.as_ref().map(|claim| &claim.by) {
        Some(ClaimBy::Lane(lane)) => format!("lane {lane}"),
        Some(ClaimBy::Trigger(trigger)) => format!("trigger {trigger}"),
        None => "nobody".to_string(),
    };
    format!("queue {} item {} claimed by {by}", item.queue, item.seq)
}

/// Why a push was refused. A refused push writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushRefused {
    /// The verified commit declares no such queue.
    NoQueue(String),
    /// The fields do not follow the queue's declaration.
    Fields(String),
    /// A field's text matches a secret pattern.
    Secret { field: String },
    /// The secret patterns do not compile, so no push can be judged.
    Patterns(String),
    /// The store could not be written.
    Store(String),
}

impl fmt::Display for PushRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PushRefused::NoQueue(queue) => write!(f, "no queue `{queue}` is declared"),
            PushRefused::Fields(text) => f.write_str(text),
            PushRefused::Secret { field } => write!(
                f,
                "{}: field `{field}` matches a secret pattern",
                bongos_pools_model::NO_SECRET
            ),
            PushRefused::Patterns(error) => {
                write!(f, "the secret patterns do not compile: {error}")
            }
            PushRefused::Store(error) => write!(f, "writing the item: {error}"),
        }
    }
}

impl std::error::Error for PushRefused {}

/// What [`Queues`] works with.
pub struct QueuesParts {
    pub project: String,
    pub writer: Arc<StateWriter>,
    pub book: QueueBook,
    /// The user setting `project_repository.secret_patterns`.
    pub secret_patterns: Vec<String>,
    pub now: Clock,
}

/// The queues of one project this process is the writer of.
pub struct Queues {
    parts: QueuesParts,
}

impl Queues {
    pub fn new(parts: QueuesParts) -> Queues {
        Queues { parts }
    }

    /// Pushes an item with `fields` (by name, as text) onto `queue`, by `by`; see the module
    /// documentation. `unattended` is the item's own unattended choice, when given.
    pub fn push(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        by: &str,
    ) -> Result<Item, PushRefused> {
        let parts = &self.parts;
        let decl = parts
            .book
            .queue(&parts.project, queue)
            .ok_or_else(|| PushRefused::NoQueue(queue.to_string()))?;
        let master = parts.writer.definitions();
        check_fields(&decl, &fields, |task| master.task(task).is_some())
            .map_err(PushRefused::Fields)?;
        let patterns =
            compile_secret_patterns(&parts.secret_patterns).map_err(PushRefused::Patterns)?;
        if let Some(field) = secret_field(&fields, |text| {
            patterns.iter().any(|pattern| pattern.is_match(text))
        }) {
            return Err(PushRefused::Secret {
                field: field.to_string(),
            });
        }
        let at = (parts.now)();
        let item = parts
            .writer
            .transact(|tx| {
                let last = match tx.kv(QUEUES_NAMESPACE).get(&seq_key(queue))? {
                    Some(toml::Value::Integer(last)) => u64::try_from(last).unwrap_or(0),
                    _ => 0,
                };
                let seq = last + 1;
                let item = Item {
                    id: bongos_work_model::new_id(),
                    queue: queue.to_string(),
                    seq,
                    fields,
                    state: ItemState::Open,
                    attempts: 0,
                    claim: None,
                    failures: Vec::new(),
                    pushed: Stamp {
                        by: by.to_string(),
                        at,
                    },
                    ended: None,
                    unattended,
                    refused: None,
                };
                let seq_value = i64::try_from(seq).context("the sequence of the queue ran out")?;
                tx.kv(QUEUES_NAMESPACE)
                    .put(&seq_key(queue), toml::Value::Integer(seq_value))?;
                put_item(tx, &item)?;
                Ok(item)
            })
            .map_err(|error| PushRefused::Store(format!("{error:#}")))?;
        log::info!(
            "queues: {by} pushed item {} onto {queue} of {}",
            item.seq,
            parts.project
        );
        Ok(item)
    }

    /// The items of `queue`, in push order.
    pub fn items(&self, queue: &str) -> Result<Vec<Item>> {
        self.parts
            .writer
            .read(|read| read_items(&read.kv(QUEUES_NAMESPACE), queue))
    }
}

/// The unattended choice an item's run takes from the queue side (the item, the `pulls` entry, the
/// queue), recorded with source `Queue`; `None` when none of them states one.
pub fn item_unattended(
    item: &Item,
    entry: &PullsEntry,
    queue: &QueueDecl,
) -> Option<UnattendedChoice> {
    queue_unattended(item.unattended, entry.unattended, queue.unattended).map(|stated| {
        UnattendedChoice {
            value: stated.value,
            source: unattended_source(stated.from),
        }
    })
}

/// The run record's source of a choice made at `from`.
pub fn unattended_source(from: UnattendedFrom) -> UnattendedSource {
    match from {
        UnattendedFrom::Start => UnattendedSource::Start,
        UnattendedFrom::Item | UnattendedFrom::Pulls | UnattendedFrom::Queue => {
            UnattendedSource::Queue
        }
        UnattendedFrom::Lane => UnattendedSource::Lane,
        UnattendedFrom::Project => UnattendedSource::Project,
    }
}

/// The pick extension that lets lanes take queue items; see the module documentation.
pub struct QueuePulls {
    book: QueueBook,
    now: Clock,
    /// The claims mirror a claim is noted in at once (before the store event refreshes it).
    claims: Option<QueueClaims>,
    limits: Mutex<QueueLimits>,
}

/// The `queues` settings the settling of a job end reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueLimits {
    /// Attempts at an item when its queue sets no `max_attempts`.
    pub max_attempts: u32,
    /// Failures kept with each item.
    pub failures_kept: u32,
}

impl Default for QueueLimits {
    fn default() -> Self {
        QueueLimits {
            max_attempts: 3,
            failures_kept: 10,
        }
    }
}

impl QueuePulls {
    pub fn new(book: QueueBook, now: Clock) -> QueuePulls {
        QueuePulls {
            book,
            now,
            claims: None,
            limits: Mutex::new(QueueLimits::default()),
        }
    }

    /// Notes each claim in `claims` as it is written, so a claimed item's task is started for the
    /// landings from the claim's own transaction on.
    pub fn with_claims(mut self, claims: QueueClaims) -> QueuePulls {
        self.claims = Some(claims);
        self
    }

    pub fn set_limits(&self, limits: QueueLimits) {
        *self.limits.lock().unwrap() = limits;
    }

    fn pull(&self, tx: &mut StateTx, lane: &LaneId, priority: Priority) -> ExtensionPick {
        let Some(context) = pick_context() else {
            return ExtensionPick::Pass;
        };
        match self.try_pull(tx, lane, priority, &context) {
            Ok(Some(assignment)) => ExtensionPick::Assign(assignment),
            Ok(None) => ExtensionPick::Pass,
            Err(error) => {
                log::error!(
                    "queues: {lane} of {} takes no item: {error:#}",
                    context.project
                );
                ExtensionPick::Pass
            }
        }
    }

    fn try_pull(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        priority: Priority,
        context: &PickContext,
    ) -> Result<Option<Assignment>> {
        let Some(kind) = context
            .table
            .kinds
            .iter()
            .find(|kind| kind.name == lane.kind)
        else {
            return Ok(None);
        };
        let Some(pulls) = kind.raw.get("pulls") else {
            return Ok(None);
        };
        let queues = self.book.queues(&context.project);
        for entry in parse_pulls(&pulls.value, pulls.line) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log::warn!(
                        "queues: lanes/lanes.toml line {}: {error}; the entry is skipped",
                        pulls.line
                    );
                    continue;
                }
            };
            if entry.priority != priority {
                continue;
            }
            let Some(queue) = queues.iter().find(|queue| queue.name == entry.queue) else {
                log::warn!(
                    "queues: lane kind {} pulls queue `{}`, which {} does not declare",
                    lane.kind,
                    entry.queue,
                    context.project
                );
                continue;
            };
            if let Some(assignment) = self.take(tx, lane, context, &entry, queue, &queues)? {
                return Ok(Some(assignment));
            }
        }
        Ok(None)
    }

    /// Claims the oldest eligible item of `entry`'s queue for `lane`, if there is one.
    fn take(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        context: &PickContext,
        entry: &PullsEntry,
        queue: &QueueDecl,
        queues: &[QueueDecl],
    ) -> Result<Option<Assignment>> {
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        let items = read_items(&kv, &queue.name)?;
        if !items.iter().any(Item::is_takeable) {
            return Ok(None);
        }
        if let Err(reason) = instance_room(tx, &entry.workflow) {
            log::debug!(
                "queues: {lane} takes nothing from {}: {reason:?}",
                queue.name
            );
            return Ok(None);
        }
        let claimed = claimed_tasks(&read_all_items(&kv)?, queues);
        let lanes = read_state(&read)?;
        let lane_tasks: BTreeSet<&TaskId> = lanes
            .lanes
            .values()
            .filter_map(|lane| match &lane.job.as_ref()?.subject {
                RunSubject::Task(task) => Some(task),
                RunSubject::Other(_) => None,
            })
            .collect();
        let move_claims = read.kv(MOVE_CLAIMS_NAMESPACE);
        let mut eligible = |item: &Item| -> bool {
            let Some(task) = item.task(queue) else {
                return true;
            };
            let id = TaskId::new(task);
            context.graph.task(&id).is_some()
                && !matches!(move_claims.get(task), Ok(Some(_)))
                && !lane_tasks.contains(&id)
                && !claimed.contains_key(task)
                && task_active_run(task).is_none()
        };
        let Some(item) = oldest_takeable(&items, &mut eligible) else {
            return Ok(None);
        };
        let mut claimed_item = item.clone();
        let run = bongos_work_model::new_id();
        claimed_item.state = ItemState::Claimed;
        claimed_item.claim = Some(Claim {
            by: ClaimBy::Lane(lane.to_string()),
            run: run.clone(),
            since: (self.now)(),
        });
        let task = claimed_item.task(queue).map(TaskId::new);
        // A job with no task has no task branch: it runs on a run branch of the entry's
        // repository from its base, merged into its `merge_into` at success.
        let tree = task.is_none().then(|| ExtensionTree {
            repo: entry.repo.clone(),
            base: entry.base.clone(),
            merge_into: entry.merge_into.clone(),
        });
        let assignment = Assignment {
            work: AssignedWork::Extension {
                kind: QUEUE_WORK.to_string(),
                task,
                payload: serde_json::json!({
                    "queue": queue.name,
                    "item": claimed_item.id,
                    "seq": claimed_item.seq,
                }),
                tree,
            },
            workflow: entry.workflow.clone(),
            inputs: item_inputs(entry, &claimed_item),
            rank: RankKey { levels: Vec::new() },
            reason: format!("queue {} item {}", queue.name, claimed_item.seq),
            owner_change: Vec::new(),
            refresh_first: false,
            refresh: None,
            run_id: Some(run),
            unattended: item_unattended(&claimed_item, entry, queue),
        };
        put_item(tx, &claimed_item)?;
        if let Some(claims) = &self.claims {
            claims.note_claim(&context.project, &claimed_item, queue);
        }
        log::info!(
            "queues: {lane} of {} claims item {} of {}",
            context.project,
            claimed_item.seq,
            queue.name
        );
        Ok(Some(assignment))
    }
}

impl QueuePulls {
    /// Settles the item a queue job's change is about, in the change's transaction; see
    /// [`PickExtension::job_changed`] of [`QueuePulls`].
    fn settle(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        job: &JobRecord,
        change: &JobChange,
    ) -> Result<Option<LaneAfterJob>> {
        let now = (self.now)();
        let item = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?
            .into_iter()
            .find(|item| {
                item.is_claimed()
                    && item
                        .claim
                        .as_ref()
                        .is_some_and(|claim| claim.run == job.run_id)
            });
        let ended_by = format!("lane {lane}");
        let short = short_run(&job.run_id);
        // A change of a job whose item is settled already (or was never claimed by it): the
        // item is left as it is, so each end settles it once. A failed run is still closed, so it
        // never stays open beside the lane.
        let Some(mut item) = item else {
            return Ok(match change {
                JobChange::NotStarted { .. } => None,
                JobChange::Lifecycle(Lifecycle::Halted) => Some(LaneAfterJob::KeepRunning),
                JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed)) => {
                    Some(LaneAfterJob::CloseRun(
                        "closed by its queue: an attempt failed".to_string(),
                    ))
                }
                _ => Some(LaneAfterJob::Idle),
            });
        };
        let after = match change {
            JobChange::Lifecycle(Lifecycle::Ended(EndState::Succeeded)) => {
                item.state = ItemState::Done;
                item.claim = None;
                item.ended = Some(Ended {
                    by: ended_by,
                    at: now,
                    why: format!("run {short} succeeded"),
                });
                Some(LaneAfterJob::Idle)
            }
            // A failed run can still be retried, so the item never reopens beside it: the run is
            // closed first, and its `Cancelled` settles the attempt.
            JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed)) => {
                return Ok(Some(LaneAfterJob::CloseRun(format!(
                    "closed by queue {}: attempt {} failed",
                    item.queue,
                    item.attempts + 1
                ))));
            }
            JobChange::Lifecycle(Lifecycle::Cancelled) => {
                match run_failure(&job.run_id) {
                    Some(reason) => {
                        let limits = *self.limits.lock().unwrap();
                        let max_attempts = transaction_project()
                            .and_then(|project| self.book.queue(&project, &item.queue))
                            .and_then(|queue| queue.max_attempts)
                            .unwrap_or(limits.max_attempts);
                        item.attempts += 1;
                        item.failures.push(Failure {
                            attempt: item.attempts,
                            run: job.run_id.clone(),
                            reason,
                            at: now.clone(),
                        });
                        let kept = limits.failures_kept as usize;
                        if item.failures.len() > kept {
                            let excess = item.failures.len() - kept;
                            item.failures.drain(..excess);
                        }
                        item.claim = None;
                        if item.attempts >= max_attempts {
                            item.state = ItemState::Exhausted;
                            item.ended = Some(Ended {
                                by: ended_by,
                                at: now,
                                why: format!("attempt {} of {max_attempts} failed", item.attempts),
                            });
                        } else {
                            item.state = ItemState::Open;
                        }
                    }
                    // A person cancelled a run that had not failed: no attempt.
                    None => {
                        item.state = ItemState::Open;
                        item.claim = None;
                    }
                }
                Some(LaneAfterJob::Idle)
            }
            // Halted, paused or waiting on a person: the claim stays with the run.
            JobChange::Lifecycle(_) => return Ok(Some(LaneAfterJob::KeepRunning)),
            JobChange::Refused { reason } => {
                item.state = ItemState::Open;
                item.claim = None;
                item.refused = Some(ItemRefusal {
                    reason: reason.clone(),
                    at: now,
                    workflow: Some(job.workflow.clone()),
                });
                Some(LaneAfterJob::Idle)
            }
            // The lane follows 48's own handling (a refusing before-job hook leaves it waiting
            // with the hook's output, a drop idle), so a failing hook is not run again at once.
            JobChange::NotStarted { .. } => {
                item.state = ItemState::Open;
                item.claim = None;
                item.refused = None;
                None
            }
        };
        put_item(tx, &item)?;
        log::info!(
            "queues: item {} of {} is {:?} after run {short} ({change:?})",
            item.seq,
            item.queue,
            item.state
        );
        Ok(after)
    }
}

impl PickExtension for QueuePulls {
    fn before_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pull(tx, lane, Priority::BeforePicker)
    }

    fn after_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pull(tx, lane, Priority::AfterPicker)
    }

    /// Settles a queue job's item: a success makes it `Done`; a failure first closes the run
    /// (the lane keeps it), and that `Cancelled` counts the attempt, records the failure and
    /// reopens the item, or exhausts it once its attempts ran out; a cancel with no failure
    /// reopens it with no attempt; while the run is halted or waits on a person the claim stays
    /// and the lane keeps running; a refused start reopens it with `refused` set; a job that
    /// never reached the run engine reopens it with `refused` unset. Every end leaves the lane
    /// idle, never halted.
    fn job_changed(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        job: &JobRecord,
        change: JobChange,
    ) -> Option<LaneAfterJob> {
        if job.extension.as_deref() != Some(QUEUE_WORK) {
            return None;
        }
        match self.settle(tx, lane, job, &change) {
            Ok(after) => {
                // A run of the workflow ended, which may have freed an instance. A failed run
                // still holds its instance until it is closed, so its failure frees nothing.
                if matches!(
                    change,
                    JobChange::Lifecycle(
                        Lifecycle::Ended(EndState::Succeeded) | Lifecycle::Cancelled
                    )
                ) && let Err(error) = clear_refused_in(tx, Some(&job.workflow))
                {
                    log::error!(
                        "queues: clearing the refused items of {}: {error:#}",
                        job.workflow
                    );
                }
                after
            }
            Err(error) => {
                log::error!(
                    "queues: settling the item of run {} ({change:?}): {error:#}",
                    job.run_id
                );
                match change {
                    JobChange::NotStarted { .. } => None,
                    JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed)) => {
                        Some(LaneAfterJob::CloseRun(
                            "closed by its queue: an attempt failed".to_string(),
                        ))
                    }
                    JobChange::Lifecycle(
                        Lifecycle::Ended(EndState::Succeeded) | Lifecycle::Cancelled,
                    )
                    | JobChange::Refused { .. } => Some(LaneAfterJob::Idle),
                    JobChange::Lifecycle(_) => Some(LaneAfterJob::KeepRunning),
                }
            }
        }
    }

    /// The queue jobs the lanes run, and each queue's open, refused and exhausted items, as the
    /// claims mirror last read them, of `project` only.
    fn explain(&self, project: &str, state: &LanesState) -> Vec<String> {
        let Some(claims) = &self.claims else {
            return Vec::new();
        };
        claims.lines(project, state)
    }
}

/// Clears `refused` on the items whose refused start was of `workflow` (every refused item with
/// `None`), in `tx`. Returns how many were cleared.
pub fn clear_refused_in(tx: &mut StateTx, workflow: Option<&str>) -> Result<usize> {
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let mut cleared = 0;
    for mut item in items {
        let Some(refusal) = &item.refused else {
            continue;
        };
        if workflow.is_some_and(|workflow| refusal.workflow.as_deref() != Some(workflow)) {
            continue;
        }
        item.refused = None;
        put_item(tx, &item)?;
        cleared += 1;
    }
    Ok(cleared)
}

/// Clears `refused` on every refused item of the store `writer` writes, in one transaction (a
/// new verified commit, or a pulling lane that left `Waiting`). A store with none is not
/// written.
pub fn clear_refused(writer: &StateWriter, workflow: Option<&str>) -> Result<usize> {
    let any = writer.read(|read| {
        Ok(read_all_items(&read.kv(QUEUES_NAMESPACE))?
            .iter()
            .any(|item| item.refused.is_some()))
    })?;
    if !any {
        return Ok(0);
    }
    writer.transact(|tx| clear_refused_in(tx, workflow))
}

/// Clears `refused` on the refused items of `queues` in the store `writer` writes, in one
/// transaction (a lane pulling them left `Waiting`). Nothing is written when none is refused.
pub(crate) fn clear_refused_of_queues(writer: &StateWriter, queues: &BTreeSet<String>) -> Result<usize> {
    let refused = |item: &Item| item.refused.is_some() && queues.contains(&item.queue);
    let any = writer.read(|read| {
        Ok(read_all_items(&read.kv(QUEUES_NAMESPACE))?
            .iter()
            .any(refused))
    })?;
    if !any {
        return Ok(0);
    }
    writer.transact(|tx| {
        let mut cleared = 0;
        for mut item in read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))? {
            if refused(&item) {
                item.refused = None;
                put_item(tx, &item)?;
                cleared += 1;
            }
        }
        Ok(cleared)
    })
}

/// The queues the lanes of kind `kind` in `table` pull from.
pub(crate) fn pulled_queues(table: &bongos_lanes_model::LaneTable, kind: &str) -> BTreeSet<String> {
    table
        .kinds
        .iter()
        .filter(|declared| declared.name == kind)
        .filter_map(|declared| declared.raw.get("pulls"))
        .flat_map(|pulls| parse_pulls(&pulls.value, pulls.line))
        .filter_map(|entry| entry.ok().map(|entry| entry.queue))
        .collect()
}

/// What the mirror keeps of one project's items.
#[derive(Clone, Default)]
struct ProjectClaims {
    /// The claimed items' tasks, with the claim's text.
    tasks: BTreeMap<String, String>,
    /// The claimed items by their reserved run, as text.
    runs: BTreeMap<String, String>,
    /// Each queue's open (takeable), refused and exhausted items.
    counts: BTreeMap<String, (usize, usize, usize)>,
}

/// The tasks of each project's claimed items, as last read from its store.
#[derive(Clone, Default)]
pub struct QueueClaims(Arc<Mutex<BTreeMap<String, ProjectClaims>>>);

impl QueueClaims {
    /// Reads the claimed items' tasks of `project` from `read`, with the queues of `book`.
    pub fn refresh(&self, project: &str, read: &StateRead, book: &QueueBook) -> Result<()> {
        let items = read_all_items(&read.kv(QUEUES_NAMESPACE))?;
        let mut claims = ProjectClaims {
            tasks: claimed_tasks(&items, &book.queues(project)),
            ..ProjectClaims::default()
        };
        for item in &items {
            if let (true, Some(claim)) = (item.is_claimed(), &item.claim) {
                claims.runs.insert(claim.run.clone(), claim_text(item));
            }
            let counts = claims.counts.entry(item.queue.clone()).or_default();
            if item.is_takeable() {
                counts.0 += 1;
            } else if item.state == ItemState::Open && item.refused.is_some() {
                counts.1 += 1;
            } else if item.state == ItemState::Exhausted {
                counts.2 += 1;
            }
        }
        self.0.lock().unwrap().insert(project.to_string(), claims);
        Ok(())
    }

    /// Notes the claim of `item` (of `queue`) in `project` at once, from the claim's own
    /// transaction. Should that transaction not commit, the next refresh drops it again; until
    /// then its task only counts as started, which never lets a landing through.
    pub fn note_claim(&self, project: &str, item: &Item, queue: &QueueDecl) {
        let mut projects = self.0.lock().unwrap();
        let claims = projects.entry(project.to_string()).or_default();
        if let Some(task) = item.task(queue) {
            claims.tasks.insert(task.to_string(), claim_text(item));
        }
        if let Some(claim) = &item.claim {
            claims.runs.insert(claim.run.clone(), claim_text(item));
        }
    }

    /// The dry run's lines of `project`, whose lanes `state` holds: each lane's queue job, then
    /// each of its queues' items that wait.
    fn lines(&self, project: &str, state: &LanesState) -> Vec<String> {
        let projects = self.0.lock().unwrap();
        let none = ProjectClaims::default();
        let claims = projects.get(project).unwrap_or(&none);
        let mut lines: Vec<String> = state
            .lanes
            .iter()
            .filter_map(|(lane, record)| {
                let job = record.job.as_ref()?;
                (job.extension.as_deref() == Some(QUEUE_WORK)).then(|| {
                    let text = claims
                        .runs
                        .get(&job.run_id)
                        .cloned()
                        .unwrap_or_else(|| {
                            format!("a queue item (run {})", short_run(&job.run_id))
                        });
                    format!("{lane} runs {text}")
                })
            })
            .collect();
        for (queue, (open, refused, exhausted)) in &claims.counts {
            if open + refused + exhausted == 0 {
                continue;
            }
            lines.push(format!(
                "queue {queue}: {open} open, {refused} refused until a change, {exhausted} exhausted"
            ));
        }
        lines
    }

    /// Forgets `project` (its writer is gone).
    pub fn forget(&self, project: &str) {
        self.0.lock().unwrap().remove(project);
    }

    /// The claim on task `task`, in any project, as text.
    pub fn claim_on(&self, task: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .values()
            .find_map(|claims| claims.tasks.get(task).cloned())
    }

    /// The live source that makes a claimed item's task started.
    pub fn source(&self) -> QueueClaimsSource {
        QueueClaimsSource(self.clone())
    }
}

/// Makes the task of a claimed item started while the claim lasts, so a landing never changes the
/// shape of work an item's job is on.
pub struct QueueClaimsSource(QueueClaims);

impl LiveSource for QueueClaimsSource {
    fn name(&self) -> &str {
        CLAIMS_SOURCE
    }

    fn started(&self, task_id: &str) -> bool {
        self.0.claim_on(task_id).is_some()
    }
}
