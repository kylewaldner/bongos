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
//! - The job of a claimed item and the ends of that job are not settled here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use bongos_lanes::{
    ExtensionPick, PickContext, PickExtension, instance_room, pick_context, read_state,
    task_active_run,
};
use bongos_lanes_model::{AssignedWork, Assignment, LaneId, RankKey, RunSubject, TaskId};
use bongos_pools_model::{
    Claim, ClaimBy, Item, ItemState, Priority, PullsEntry, QUEUES_NAMESPACE, QueueDecl, Stamp,
    UnattendedFrom, check_fields, item_inputs, item_prefix, oldest_takeable, parse_pulls,
    parse_queues, queue_unattended, secret_field, seq_key,
};
use bongos_project_repo::{
    KvRead, LiveSource, MOVE_CLAIMS_NAMESPACE, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::checks::compile_secret_patterns;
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
}

impl QueuePulls {
    pub fn new(book: QueueBook, now: Clock) -> QueuePulls {
        QueuePulls { book, now }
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
        let assignment = Assignment {
            work: AssignedWork::Extension {
                kind: QUEUE_WORK.to_string(),
                task,
                payload: serde_json::json!({
                    "queue": queue.name,
                    "item": claimed_item.id,
                    "seq": claimed_item.seq,
                }),
                tree: None,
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
        log::info!(
            "queues: {lane} of {} claims item {} of {}",
            context.project,
            claimed_item.seq,
            queue.name
        );
        Ok(Some(assignment))
    }
}

impl PickExtension for QueuePulls {
    fn before_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pull(tx, lane, Priority::BeforePicker)
    }

    fn after_pick(&self, tx: &mut StateTx, lane: &LaneId) -> ExtensionPick {
        self.pull(tx, lane, Priority::AfterPicker)
    }
}

/// The tasks of each project's claimed items, as last read from its store.
#[derive(Clone, Default)]
pub struct QueueClaims(Arc<Mutex<BTreeMap<String, BTreeMap<String, String>>>>);

impl QueueClaims {
    /// Reads the claimed items' tasks of `project` from `read`, with the queues of `book`.
    pub fn refresh(&self, project: &str, read: &StateRead, book: &QueueBook) -> Result<()> {
        let items = read_all_items(&read.kv(QUEUES_NAMESPACE))?;
        let claimed = claimed_tasks(&items, &book.queues(project));
        self.0.lock().unwrap().insert(project.to_string(), claimed);
        Ok(())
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
            .find_map(|tasks| tasks.get(task).cloned())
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
