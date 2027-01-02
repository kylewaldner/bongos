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
//!   namespace `queues`. On a queue that declares `dedupe`, a push whose dedupe field matches a
//!   live item folds into that item (a stop added, its count bumped) in the same transaction
//!   instead of writing a new one ([`Queues::push_folding`] says which it was).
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
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use bongos_lanes::{
    ExtensionPick, Holds, JobChange, JobEngine, LaneAfterJob, PickContext, PickExtension,
    StopCause, fix_holds, instance_room, pick_context, queue_plan, read_state, run_attempt_facts,
    run_failure, stop_lanes_in, task_active_run, transaction_project,
};
use bongos_lanes_model::{
    AssignedWork, Assignment, ExtensionTree, JobRecord, LaneId, LaneState, LaneTable, LanesState,
    PickGraph, RankKey, RunSubject, TaskId, short_run,
};
use bongos_pools_model::scope::{UNPLACED_GRACE_MINUTES, pull_rank};
use bongos_pools_model::{
    AttemptFacts, AttemptKind, Claim, ClaimBy, Ended, EnvironmentEnd, ExhaustReason,
    ExhaustedAction, Failure, FixWait, Item, ItemParts, ItemRefusal, ItemScrub, ItemStanding,
    ItemState, LinkKind, LostClass, Priority, PullsEntry, QUEUES_NAMESPACE, QueueDecl, Stamp,
    TaskBranch, UnattendedFrom, check_fields, classify, item_inputs, item_prefix, lane_fields,
    oldest_takeable, parse_pulls, parse_pulls_entry, parse_queues, queue_unattended,
    scrub_item_parts, secret_field, seq_key,
};
use bongos_project_repo::{
    KvRead, LiveSource, MOVE_CLAIMS_NAMESPACE, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};
use bongos_project_repo_model::checks::compile_secret_patterns;
use bongos_workflow::RunStatus;
use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::{App, Global, Task};

use crate::lanes::{ArrivedCheck, ArrivedFirst};
use crate::queue_links::{
    LINKS_OFF, LinkRefusal, LinkTasks, Links, TasksSource, add_links, link_refusal,
};
use crate::remote_queues::{QueueRecord, RemoteQueueStore};
use crate::scope_facts::{ChecksSource, GraphScopeFacts, ScopeFacts};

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

    /// Whether the queues of `project` were set since it was last forgotten.
    pub fn is_set(&self, project: &str) -> bool {
        self.0.lock().unwrap().contains_key(project)
    }

    /// The projects whose queues are set.
    pub fn projects(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }

    /// Forgets the queues of `project`, which then declares none until it is set again.
    pub fn forget(&self, project: &str) {
        self.0.lock().unwrap().remove(project);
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

pub(crate) fn put_item(tx: &mut StateTx, item: &Item) -> Result<()> {
    let value = toml::Value::try_from(item).context("serializing a queue item")?;
    tx.kv(QUEUES_NAMESPACE).put(&item.key(), value)
}

/// Reopens in `tx`, with no attempt, every item that trigger `trigger` claimed for run `run`:
/// a firing whose reserved run never started gives its item back as a claim of a lane that never
/// started its job does. Returns the items reopened; an item no longer claimed by that run is
/// left alone.
pub(crate) fn reopen_trigger_claims(
    tx: &mut StateTx,
    trigger: &str,
    run: &str,
) -> Result<Vec<Item>> {
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let mut reopened = Vec::new();
    for mut item in items {
        let ours = item.is_claimed()
            && item.claim.as_ref().is_some_and(|claim| {
                claim.run == run && matches!(&claim.by, ClaimBy::Trigger(by) if by == trigger)
            });
        if !ours {
            continue;
        }
        item.state = ItemState::Open;
        item.claim = None;
        put_item(tx, &item)?;
        reopened.push(item);
    }
    Ok(reopened)
}

/// Claims in `tx`, for trigger `trigger` and its reserved run `run`, the oldest item of `queue`
/// that is open with no claim and no refused start and whose task (when the queue sets
/// `task_field`) is in `master` with no other claimed item on it. `None` when there is none:
/// nothing is written. Lanes claim in their pick's transaction of the same writer, so the two
/// never take one item.
pub(crate) fn claim_for_trigger(
    tx: &mut StateTx,
    queue: &QueueDecl,
    queues: &[QueueDecl],
    master: &bongos_project_repo_model::DefinitionTree,
    trigger: &str,
    run: &str,
    now: &str,
) -> Result<Option<Item>> {
    let kv_items = {
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        (read_items(&kv, &queue.name)?, read_all_items(&kv)?)
    };
    let (items, all) = kv_items;
    let claimed = claimed_tasks(&all, queues);
    let Some(item) = oldest_takeable(&items, |item| match item.task(queue) {
        None => true,
        Some(task) => master.task(task).is_some() && !claimed.contains_key(task),
    }) else {
        return Ok(None);
    };
    let mut item = item.clone();
    item.state = ItemState::Claimed;
    item.claim = Some(Claim {
        by: ClaimBy::Trigger(trigger.to_string()),
        run: run.to_string(),
        since: now.to_string(),
    });
    put_item(tx, &item)?;
    log::info!(
        "queues: trigger {trigger} claims item {} of {}",
        item.seq,
        queue.name
    );
    Ok(Some(item))
}

/// [`claim_for_trigger`] under a remote authority, its first half: the oldest eligible item of
/// `queue` is taken on the remote for this engine (so no other engine, lane or trigger takes it),
/// with the store `writer` writes read for the eligibility. An item whose local copy has a
/// refused start is skipped, as a pull skips it. The swap is a network write, so this runs before
/// the claim's transaction, never inside it; [`keep_remote_trigger_claim`] then writes the claimed
/// copy in that transaction, and a taken item the transaction does not keep is given back with
/// [`give_back_remote_take`].
///
/// The swap is still awaited on the calling thread: the firing's claim is synchronous.
#[allow(clippy::too_many_arguments)]
pub(crate) fn take_remote_for_trigger(
    writer: &StateWriter,
    store: &RemoteQueueStore,
    queue: &QueueDecl,
    queues: &[QueueDecl],
    master: &bongos_project_repo_model::DefinitionTree,
    trigger: &str,
    run: &str,
) -> Result<Option<Item>> {
    let (refused, claimed) = writer.read(|read| {
        let kv = read.kv(QUEUES_NAMESPACE);
        let refused: BTreeSet<String> = read_items(&kv, &queue.name)?
            .into_iter()
            .filter(|item| item.refused.is_some())
            .map(|item| item.id)
            .collect();
        let claimed: BTreeSet<String> = claimed_tasks(&read_all_items(&kv)?, queues)
            .into_keys()
            .collect();
        Ok((refused, claimed))
    })?;
    let taken = futures::executor::block_on(store.take_where(
        &queue.name,
        ClaimBy::Trigger(trigger.to_string()),
        run,
        |item| {
            !refused.contains(&item.id)
                && match item.task(queue) {
                    None => true,
                    Some(task) => master.task(task).is_some() && !claimed.contains(task),
                }
        },
    ))?;
    if let Some(item) = &taken {
        log::info!(
            "queues: trigger {trigger} takes item {} of {} on the remote",
            item.seq,
            queue.name
        );
    }
    Ok(taken)
}

/// Writes in `tx` the claimed copy of `item`, which [`take_remote_for_trigger`] took on the
/// remote: its settling stays local until [`settle_remote_copy`] settles it on the remote.
pub(crate) fn keep_remote_trigger_claim(tx: &mut StateTx, item: &Item) -> Result<()> {
    put_item(tx, item)
}

/// Gives back on the remote `item`, which [`take_remote_for_trigger`] took for a claim that was
/// not recorded: it is open again with no holder, for any engine to take. A remote that cannot be
/// written is logged.
pub(crate) fn give_back_remote_take(store: &RemoteQueueStore, item: &Item) {
    let open = Item {
        state: ItemState::Open,
        claim: None,
        ..item.clone()
    };
    if let Err(error) = futures::executor::block_on(store.settle(&open)) {
        log::error!(
            "queues: giving back item {} of {} on the remote: {error:#}",
            item.seq,
            item.queue
        );
    }
}

/// Under a remote authority (`store`), settles on the remote the item whose local copy `item`
/// was just settled ([`RemoteQueueStore::settle`]); nothing without a store or an item. A remote
/// that cannot be written is logged: the copy is settled all the same.
pub(crate) async fn settle_remote_copy(store: Option<&RemoteQueueStore>, item: Option<&Item>) {
    let (Some(store), Some(item)) = (store, item) else {
        return;
    };
    if let Err(error) = store.settle(item).await {
        log::error!(
            "queues: settling item {} of {} on the remote: {error:#}",
            item.seq,
            item.queue
        );
    }
}

/// [`settle_remote_copy`] of each of `items`, from synchronous code: each swap is awaited here,
/// so a reopened item is takeable on the remote before the next evaluation.
pub(crate) fn settle_remote_copies(store: Option<&RemoteQueueStore>, items: &[Item]) {
    if store.is_none() {
        return;
    }
    for item in items {
        futures::executor::block_on(settle_remote_copy(store, Some(item)));
    }
}

/// How the run of an item a trigger claimed changed, for [`settle_trigger_claim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TriggerRunEnd {
    Succeeded,
    /// Closed (cancelled), with the failure of its last end when it had failed, and what the
    /// engine knows of that attempt.
    Cancelled {
        failure: Option<String>,
        facts: Option<bongos_pools_model::AttemptFacts>,
    },
}

/// Settles in `tx` the item a trigger claimed for run `run`, as a lane job's end settles its
/// item: a success makes it `Done`; a closed run that had failed counts an attempt with its
/// failure and reopens the item, or exhausts it (the notice owed) once its attempts ran out; a
/// closed run that had not failed reopens it with no attempt. An exhausted or done self-healing
/// item follows `repair` as a lane's does, so a trigger's claim and a lane's settle alike. The
/// item settled, `None` when no item is claimed by that run (settled already), so each end
/// settles it once.
pub(crate) fn settle_trigger_claim(
    tx: &mut StateTx,
    run: &str,
    end: &TriggerRunEnd,
    limits: QueueLimits,
    max_attempts: impl Fn(&str) -> u32,
    now: &str,
    repair: Repair<'_>,
) -> Result<Option<Item>> {
    let holds = |item: &Item| held_task_names(item, None);
    settle_claim(
        tx,
        run,
        end,
        limits,
        max_attempts,
        now,
        holds,
        repair,
        |by| matches!(by, ClaimBy::Trigger(_)),
    )
}

/// The repair rule a settling follows, and whether the queues live on the remote authority (whose
/// settle swap then files the repair and requeues the subject).
#[derive(Clone, Copy, Default)]
pub(crate) struct Repair<'a> {
    pub rule: Option<&'a RepairRule>,
    pub remote: bool,
}

/// [`settle_trigger_claim`] for the item a lane claimed for run `run`, when no lane holds the run
/// any more (so no job end settles it): the same settling, by `queues`, `holds` naming the tasks
/// an item it exhausts holds, and an exhausted item following `repair`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle_unheld_lane_claim(
    tx: &mut StateTx,
    run: &str,
    end: &TriggerRunEnd,
    limits: QueueLimits,
    max_attempts: impl Fn(&str) -> u32,
    now: &str,
    holds: impl Fn(&Item) -> Vec<String>,
    repair: Repair<'_>,
) -> Result<Option<Item>> {
    settle_claim(
        tx,
        run,
        end,
        limits,
        max_attempts,
        now,
        holds,
        repair,
        |by| matches!(by, ClaimBy::Lane(_)),
    )
}

#[allow(clippy::too_many_arguments)]
fn settle_claim(
    tx: &mut StateTx,
    run: &str,
    end: &TriggerRunEnd,
    limits: QueueLimits,
    max_attempts: impl Fn(&str) -> u32,
    now: &str,
    holds: impl Fn(&Item) -> Vec<String>,
    repair: Repair<'_>,
    claimed_by: impl Fn(&ClaimBy) -> bool,
) -> Result<Option<Item>> {
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let Some(mut item) = items.into_iter().find(|item| {
        item.is_claimed()
            && item
                .claim
                .as_ref()
                .is_some_and(|claim| claim.run == run && claimed_by(&claim.by))
    }) else {
        return Ok(None);
    };
    let by = match item.claim.as_ref().map(|claim| &claim.by) {
        Some(ClaimBy::Trigger(trigger)) => format!("trigger {trigger}"),
        _ => "queues".to_string(),
    };
    match end {
        TriggerRunEnd::Succeeded => {
            item.state = ItemState::Done;
            item.claim = None;
            item.ended = Some(Ended {
                by,
                at: now.to_string(),
                why: format!("run {} succeeded", short_run(run)),
            });
            if !repair.remote {
                requeue_subject_in(tx, &item, repair.rule)?;
            }
        }
        TriggerRunEnd::Cancelled {
            failure: Some(reason),
            facts,
        } => {
            let max = max_attempts(&item.queue);
            let (kind, bound) =
                attempt_kind_of(repair.rule, &item, repair.remote, facts.as_ref(), None);
            count_end(
                &mut item,
                run,
                reason.clone(),
                kind,
                limits,
                max,
                bound,
                by,
                now.to_string(),
            );
            if item.state == ItemState::Exhausted {
                exhaust_in(tx, &item, &holds(&item), repair.rule, repair.remote, now)?;
            }
        }
        TriggerRunEnd::Cancelled { failure: None, .. } => {
            item.state = ItemState::Open;
            item.claim = None;
        }
    }
    put_item(tx, &item)?;
    log::info!(
        "queues: item {} of {} is {:?} after run {} ({end:?})",
        item.seq,
        item.queue,
        item.state,
        short_run(run)
    );
    Ok(Some(item))
}

/// The sequence number of the last item pushed onto `queue`; 0 before the first.
pub(crate) fn last_seq(read: &StateRead, queue: &str) -> Result<u64> {
    Ok(match read.kv(QUEUES_NAMESPACE).get(&seq_key(queue))? {
        Some(toml::Value::Integer(last)) => u64::try_from(last).unwrap_or(0),
        _ => 0,
    })
}

/// The runs that hold an item a trigger claimed.
pub(crate) fn trigger_claim_runs(read: &StateRead) -> Result<Vec<String>> {
    Ok(read_all_items(&read.kv(QUEUES_NAMESPACE))?
        .into_iter()
        .filter(Item::is_claimed)
        .filter_map(|item| {
            let claim = item.claim?;
            matches!(claim.by, ClaimBy::Trigger(_)).then_some(claim.run)
        })
        .collect())
}

/// Reopens in `tx` the item `item` (its id) that a trigger claimed for run `run`, whose start was
/// refused for `reason`: no attempt, the claim cleared and `refused` set, so no consumer or pull
/// takes it again until something [`clear_refused`] names changes (a new verified commit, a run of
/// `workflow` ending, a requeue, a pulling lane leaving `Waiting`). The item reopened; `None` for
/// an item no longer claimed by that run, which is left alone.
pub(crate) fn refuse_trigger_claim(
    tx: &mut StateTx,
    item: &str,
    run: &str,
    reason: &str,
    workflow: Option<String>,
    now: &str,
) -> Result<Option<Item>> {
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let Some(mut item) = items.into_iter().find(|candidate| {
        candidate.id == item
            && candidate.is_claimed()
            && candidate
                .claim
                .as_ref()
                .is_some_and(|claim| claim.run == run && matches!(claim.by, ClaimBy::Trigger(_)))
    }) else {
        return Ok(None);
    };
    item.state = ItemState::Open;
    item.claim = None;
    item.refused = Some(ItemRefusal {
        reason: reason.to_string(),
        at: now.to_string(),
        workflow,
    });
    put_item(tx, &item)?;
    log::info!(
        "queues: item {} of {} reopened, its start refused: {reason}",
        item.seq,
        item.queue
    );
    Ok(Some(item))
}

/// The `ended.why` of an item a trigger's firing that reserved `run` consumed with no run of its
/// own (a `push` or `dispatcher` action): it names the run, so a later rewrite of that firing's
/// result to failed finds the item again ([`unconsume_trigger_item`]).
fn consumed_why(run: &str) -> String {
    format!("consumed by the firing that reserved run {run}")
}

/// Ends in `tx`, as `Done`, the item `item` (its id) that a trigger claimed for run `run`, when
/// the firing did its action with no run (a `push` or `dispatcher` action): that action consumed
/// it. The item ended; `None` for an item no longer claimed by that run, which is left alone.
pub(crate) fn consume_trigger_claim(
    tx: &mut StateTx,
    item: &str,
    run: &str,
    now: &str,
) -> Result<Option<Item>> {
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let Some(mut item) = items.into_iter().find(|candidate| {
        candidate.id == item
            && candidate.is_claimed()
            && candidate
                .claim
                .as_ref()
                .is_some_and(|claim| claim.run == run && matches!(claim.by, ClaimBy::Trigger(_)))
    }) else {
        return Ok(None);
    };
    let by = match item.claim.as_ref().map(|claim| &claim.by) {
        Some(ClaimBy::Trigger(trigger)) => format!("trigger {trigger}"),
        _ => "queues".to_string(),
    };
    item.state = ItemState::Done;
    item.claim = None;
    item.ended = Some(Ended {
        by,
        at: now.to_string(),
        why: consumed_why(run),
    });
    put_item(tx, &item)?;
    log::info!(
        "queues: item {} of {} consumed by the firing of run {}",
        item.seq,
        item.queue,
        short_run(run)
    );
    Ok(Some(item))
}

/// Reopens in `tx`, with `refused` set for `reason` and no attempt, the item that trigger
/// `trigger`'s firing that reserved `run` consumed ([`consume_trigger_claim`]), when that
/// firing's result is rewritten to failed (a `dispatcher` whose lanes did not start). Its sequence
/// number; `None` when no item was consumed by that firing.
pub(crate) fn unconsume_trigger_item(
    tx: &mut StateTx,
    trigger: &str,
    run: &str,
    reason: &str,
    now: &str,
) -> Result<Option<u64>> {
    let by = format!("trigger {trigger}");
    let why = consumed_why(run);
    let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
    let Some(mut item) = items.into_iter().find(|candidate| {
        candidate.state == ItemState::Done
            && candidate
                .ended
                .as_ref()
                .is_some_and(|ended| ended.by == by && ended.why == why)
    }) else {
        return Ok(None);
    };
    item.state = ItemState::Open;
    item.ended = None;
    item.refused = Some(ItemRefusal {
        reason: reason.to_string(),
        at: now.to_string(),
        workflow: None,
    });
    put_item(tx, &item)?;
    log::info!(
        "queues: item {} of {} reopened, the firing that consumed it failed: {reason}",
        item.seq,
        item.queue
    );
    Ok(Some(item.seq))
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
        Some(ClaimBy::Heal(engine)) => format!("a heal on {engine}"),
        None => "nobody".to_string(),
    };
    format!("queue {} item {} claimed by {by}", item.queue, item.seq)
}

/// The prefix of the exhaustion notices owed, `exhausted/<item id>`: written in the transaction
/// that exhausts an item, and taken (deleted) by the writer's queue watch as it sends them, so
/// each item's exhaustion is told once, also across a restart.
pub const EXHAUSTED_PREFIX: &str = "exhausted/";

/// Set by an import that restored a claimed item: the writer's queue watch then reconciles the
/// claims ([`QueuePulls::reconcile_claims`]) and deletes it.
pub const RECONCILE_KEY: &str = "reconcile";

/// What the queues tell the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueEvent {
    /// Item `item` (its sequence number) of `queue` in `project` ran out of attempts.
    Exhausted {
        project: String,
        queue: String,
        item: u64,
    },
}

/// The listeners of [`QueueEvent`]s. Cheap to clone; clones share their listeners.
#[derive(Clone, Default)]
pub struct QueueEvents(Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<QueueEvent>>>>);

impl gpui::Global for QueueEvents {}

impl QueueEvents {
    /// The events of this app's queues, once `pools.enabled` registered them.
    pub fn global(cx: &App) -> Option<QueueEvents> {
        cx.try_global::<QueueEvents>().cloned()
    }

    pub fn subscribe(&self) -> futures::channel::mpsc::UnboundedReceiver<QueueEvent> {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        self.0.lock().unwrap().push(sender);
        receiver
    }

    pub fn emit(&self, event: QueueEvent) {
        self.0
            .lock()
            .unwrap()
            .retain(|sender| sender.unbounded_send(event.clone()).is_ok());
    }
}

/// The text of the notice and of the stop of an exhausted item of `queue`.
pub fn exhausted_text(queue: &str) -> String {
    format!("queue {queue}: item exhausted")
}

/// An exhaustion notice owed, as [`take_exhausted_notices`] takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExhaustedNotice {
    pub queue: String,
    /// The item's sequence number.
    pub item: u64,
    /// The names of the tasks the item held when it became exhausted; empty when it held none.
    pub holds: Vec<String>,
}

impl ExhaustedNotice {
    /// The text a person is told.
    pub fn text(&self) -> String {
        let told = format!(
            "queue {}: item {} exhausted its attempts",
            self.queue, self.item
        );
        if self.holds.is_empty() {
            told
        } else {
            format!("{told}; it holds {}", self.holds.join(", "))
        }
    }
}

/// The names of the tasks exhausted fix `item` holds: its `before` task links not marked
/// `started` and, over `graph` when there is one, whose task exists and has not started (the
/// holds of the links' plan). Without a graph every such link counts.
pub(crate) fn held_task_names(item: &Item, graph: Option<&PickGraph>) -> Vec<String> {
    let held: Option<BTreeSet<String>> = graph.map(|graph| {
        queue_plan(graph, std::slice::from_ref(item))
            .holds
            .into_keys()
            .collect()
    });
    let mut names: Vec<String> = Vec::new();
    for link in &item.before {
        if link.kind == LinkKind::Task
            && !link.started
            && held.as_ref().is_none_or(|held| held.contains(&link.id))
            && !names.contains(&link.name)
        {
            names.push(link.name.clone());
        }
    }
    names
}

/// Records in `tx` that the exhaustion of `item` is still to be told, with `holds`, the names of
/// the tasks it holds (stored only when there are some).
fn owe_exhausted_notice(tx: &mut StateTx, item: &Item, holds: &[String]) -> Result<()> {
    let mut notice = toml::Table::new();
    notice.insert("queue".to_string(), toml::Value::String(item.queue.clone()));
    let seq = i64::try_from(item.seq).context("the sequence of the item is too large")?;
    notice.insert("item".to_string(), toml::Value::Integer(seq));
    if !holds.is_empty() {
        notice.insert(
            "holds".to_string(),
            toml::Value::Array(
                holds
                    .iter()
                    .map(|name| toml::Value::String(name.clone()))
                    .collect(),
            ),
        );
    }
    tx.kv(QUEUES_NAMESPACE).put(
        &format!("{EXHAUSTED_PREFIX}{}", item.id),
        toml::Value::Table(notice),
    )
}

/// The held task names of an owed notice record; none for a record written without them.
fn notice_holds(value: &toml::Value) -> Vec<String> {
    value
        .get("holds")
        .and_then(toml::Value::as_array)
        .map(|holds| {
            holds
                .iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Takes the exhaustion notices owed in the store `writer` writes, in one transaction, and
/// returns them, leaving out an item no longer exhausted (requeued or closed meanwhile). A store
/// with none is not written.
pub fn take_exhausted_notices(writer: &StateWriter) -> Result<Vec<ExhaustedNotice>> {
    let any =
        writer.read(|read| Ok(!read.kv(QUEUES_NAMESPACE).scan(EXHAUSTED_PREFIX)?.is_empty()))?;
    if !any {
        return Ok(Vec::new());
    }
    writer.transact(|tx| {
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        let owed = kv.scan(EXHAUSTED_PREFIX)?;
        let items = read_all_items(&kv)?;
        let mut notices = Vec::new();
        for (key, value) in &owed {
            let id = key.trim_start_matches(EXHAUSTED_PREFIX);
            if let Some(item) = items
                .iter()
                .find(|item| item.id == id && item.state == ItemState::Exhausted)
            {
                notices.push(ExhaustedNotice {
                    queue: item.queue.clone(),
                    item: item.seq,
                    holds: notice_holds(value),
                });
            } else {
                log::debug!("queues: the exhaustion notice {key} ({value}) is no longer owed");
            }
        }
        for (key, _) in owed {
            tx.kv(QUEUES_NAMESPACE).delete(&key)?;
        }
        Ok(notices)
    })
}

/// The prefix of the needs-you items owed in a project's own store, `needs-you/<item id>`:
/// written in the transaction that exhausts a self-healing item at the repair depth, naming it and
/// its subject. Under a remote authority the remote inbox item takes its place
/// ([`RemoteQueueStore::deliver_needs_you`]).
pub const NEEDS_YOU_PREFIX: &str = "needs-you/";

/// What self-healing does with an exhausted item of its fix queue while it is on (the queue then
/// acts as `on_exhausted = "repair"`): an item with a self-healing record below `depth` files a
/// repair of itself, one deeper; at `depth` a person is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairRule {
    /// The fix queue (`[self_healing] queue`).
    pub queue: String,
    /// `[self_healing] repair_depth`, at least 1.
    pub depth: u32,
    /// The field the fix queue de-duplicates on (its `dedupe`), which a repair sets apart from its
    /// subject's; `None` for a queue that de-duplicates on nothing.
    pub dedupe: Option<String>,
    /// `[self_healing] retry_rounds` while retries are on, else `None`: the needs-you inbox item
    /// then names the item's retry schedule.
    pub retry_rounds: Option<u32>,
    /// The retry settings while retries are on (`[self_healing] retries`), else `None`: only
    /// then does an attempt its environment ended, or a diagnosis, not count ([`count_end`]).
    pub retries: Option<RetryRule>,
}

/// The `[self_healing]` retry settings a [`RepairRule`] follows while retries are on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryRule {
    /// How many attempts its environment may end before the item is exhausted; at least 1.
    pub environment_failures: u32,
    /// The minutes before the first scheduled round.
    pub first_delay_minutes: u32,
    /// What each later delay is multiplied by.
    pub factor: u32,
    /// The scheduled rounds an item gets.
    pub rounds: u32,
    /// Whether a new engine release starts a round.
    pub on_release: bool,
    /// Whether changed definitions start a round.
    pub on_definitions: bool,
    /// The rounds a release or definitions change may start.
    pub change_rounds: u32,
    /// The queue an engine diagnosis files into, if any.
    pub engine_queue: Option<String>,
}

impl RetryRule {
    /// The retry settings of `settings`, `None` while retries are off.
    pub fn from_settings(settings: &bongos_hosted_model::SelfHealing) -> Option<RetryRule> {
        settings.retries_on().then(|| RetryRule {
            environment_failures: settings.environment_failures.max(1),
            first_delay_minutes: settings.retry_first_delay_minutes,
            factor: settings.retry_factor,
            rounds: settings.retry_rounds,
            on_release: settings.retry_on_release,
            on_definitions: settings.retry_on_definitions,
            change_rounds: settings.change_rounds,
            engine_queue: settings.engine_queue.clone(),
        })
    }
}

impl RepairRule {
    /// The rule of `settings`: `None` while self-healing is off or names no queue, so every queue
    /// is told as before. It de-duplicates on the field a fix queue must declare
    /// ([`RepairRule::declared_by`] follows the queue's own declaration).
    pub fn from_settings(settings: &bongos_hosted_model::SelfHealing) -> Option<RepairRule> {
        if !settings.enabled {
            return None;
        }
        Some(RepairRule {
            queue: settings.queue.clone()?,
            depth: settings.repair_depth.max(1),
            dedupe: Some(SIGNATURE_FIELD.to_string()),
            retry_rounds: settings.retries_on().then_some(settings.retry_rounds),
            retries: RetryRule::from_settings(settings),
        })
    }

    /// What an ended attempt at `item` counts as under this rule, and how many environment ends
    /// exhaust it: [`classify`] of `facts` and `lost` only when the queues are `remote`, retries
    /// are on and the rule repairs `item` (a self-healing item of the fix queue); otherwise a
    /// verdict, so every other end counts as before.
    pub fn attempt_kind(
        &self,
        item: &Item,
        remote: bool,
        facts: Option<&AttemptFacts>,
        lost: Option<LostClass>,
    ) -> (AttemptKind, Option<u32>) {
        match &self.retries {
            Some(retries) if remote && self.repairs(item) => (
                classify(facts, lost),
                Some(retries.environment_failures.max(1)),
            ),
            _ => (AttemptKind::Verdict, None),
        }
    }

    /// This rule with the `dedupe` field the fix queue declares in `decl`, when it is declared.
    pub fn declared_by(mut self, decl: Option<&QueueDecl>) -> RepairRule {
        if let Some(decl) = decl.filter(|decl| decl.name == self.queue) {
            self.dedupe = decl.dedupe.clone();
        }
        self
    }

    /// Whether the rule decides what becomes of `item`: an item of the fix queue with a
    /// self-healing record. Any other item keeps its queue's own `on_exhausted`.
    pub fn repairs(&self, item: &Item) -> bool {
        item.queue == self.queue && item.healing.is_some()
    }

    /// Whether exhausted `item` files a repair (its depth is below the bound) rather than telling
    /// a person.
    pub fn files_repair(&self, item: &Item) -> bool {
        repair_depth_of(item) < self.depth
    }
}

/// How deep a repair `item` is: 1 for a stop's own fix (a record that names no depth counts as 1).
pub fn repair_depth_of(item: &Item) -> u32 {
    item.healing
        .as_ref()
        .map_or(1, |healing| healing.depth.max(1))
}

/// What an exhausted item of `decl` does under `rule`: the fix queue repairs while self-healing is
/// on; a queue that declares `repair` anywhere else (or while self-healing is off) is told as
/// `notify`.
pub fn exhausted_action(decl: &QueueDecl, rule: Option<&RepairRule>) -> ExhaustedAction {
    match (decl.on_exhausted, rule) {
        (_, Some(rule)) if rule.queue == decl.name => ExhaustedAction::Repair,
        (ExhaustedAction::Repair, _) => ExhaustedAction::Notify,
        (action, _) => action,
    }
}

/// The field a fix queue must de-duplicate on for self-healing to file stops in it.
const SIGNATURE_FIELD: &str = "signature";
/// The field of an item that [`Queues::note_shared`] writes a note in.
pub const NOTE_FIELD: &str = "note";

/// The fields of the repair of `exhausted`: its own fields, naming the stopped work, with its
/// `reason` naming the exhausted item too, and its `dedupe` field (the fix queue's) a value of its
/// own, so no stop with the subject's value folds into it.
pub(crate) fn repair_fields(exhausted: &Item, dedupe: Option<&str>) -> BTreeMap<String, String> {
    let name = bongos_pools_model::links::item_name(exhausted);
    let mut fields = exhausted.fields.clone();
    let reason = match exhausted.fields.get("reason") {
        Some(reason) => format!("repair of {name}, which exhausted its attempts: {reason}"),
        None => format!("repair of {name}, which exhausted its attempts"),
    };
    fields.insert("reason".to_string(), reason);
    if let Some(field) = dedupe
        && fields.contains_key(field)
    {
        fields.insert(field.to_string(), format!("repair-of-{}", exhausted.id));
    }
    fields
}

/// Makes `repair`, a new open item, the repair of `exhausted`: one deeper, `exhausted` as its
/// subject, and linked before it.
pub(crate) fn mark_repair(repair: &mut Item, exhausted: &Item) {
    repair.healing = Some(bongos_pools_model::Healing {
        depth: repair_depth_of(exhausted) + 1,
        subject: Some(exhausted.id.clone()),
        ..Default::default()
    });
    repair.before = vec![bongos_pools_model::Link {
        kind: LinkKind::Item,
        id: exhausted.id.clone(),
        name: bongos_pools_model::links::item_name(exhausted),
        started: false,
        stopped: false,
        added: repair.pushed.clone(),
    }];
}

/// Who files a repair.
pub(crate) const REPAIR_BY: &str = "self-healing";

/// What follows in `tx` from `item` becoming exhausted, `holds` naming the tasks it holds: under
/// `rule`, a self-healing item of the fix queue below the repair depth files its repair (pushed in
/// this transaction) and owes no notice; one at the depth owes the notice and a needs-you item.
/// Every other item owes the notice as before. With `remote` set the queue lives on the remote
/// authority, whose settle swap files the repair and whose inbox carries the needs-you item, so
/// only the notice is written here. Answers whether the rule decided it (then the queue's own
/// `on_exhausted` does not apply).
pub(crate) fn exhaust_in(
    tx: &mut StateTx,
    item: &Item,
    holds: &[String],
    rule: Option<&RepairRule>,
    remote: bool,
    now: &str,
) -> Result<bool> {
    let Some(rule) = rule.filter(|rule| rule.repairs(item)) else {
        owe_exhausted_notice(tx, item, holds)?;
        return Ok(false);
    };
    if rule.files_repair(item) {
        if !remote {
            let pushed = push_in(
                tx,
                &item.queue,
                repair_fields(item, rule.dedupe.as_deref()),
                item.unattended,
                &Links::default(),
                &LinkTasks::default(),
                REPAIR_BY,
                now.to_string(),
                // The fields are copied from a stored item, which was scrubbed when it was pushed.
                None,
            )?;
            let mut repair = pushed;
            mark_repair(&mut repair, item);
            put_item(tx, &repair)?;
            log::info!(
                "queues: item {} of {} is exhausted at repair depth {}; repair {} filed",
                item.seq,
                item.queue,
                repair_depth_of(item),
                repair.seq
            );
        }
        return Ok(true);
    }
    owe_exhausted_notice(tx, item, holds)?;
    if !remote {
        owe_needs_you(tx, item)?;
    }
    Ok(true)
}

/// Records in `tx` the needs-you item of `item`, exhausted at the repair depth, naming it and its
/// subject; written again with the same key, so it is owed once.
fn owe_needs_you(tx: &mut StateTx, item: &Item) -> Result<()> {
    let items = read_items(&tx.as_read().kv(QUEUES_NAMESPACE), &item.queue)?;
    let mut owed = toml::Table::new();
    owed.insert("queue".to_string(), toml::Value::String(item.queue.clone()));
    let seq = i64::try_from(item.seq).context("the sequence of the item is too large")?;
    owed.insert("item".to_string(), toml::Value::Integer(seq));
    owed.insert(
        "text".to_string(),
        toml::Value::String(needs_you_text(item, &items)),
    );
    tx.kv(QUEUES_NAMESPACE).put(
        &format!("{NEEDS_YOU_PREFIX}{}", item.id),
        toml::Value::Table(owed),
    )
}

/// What a person is told of `item`, exhausted at the repair depth, its subject read from `items`.
pub fn needs_you_text(item: &Item, items: &[Item]) -> String {
    let name = bongos_pools_model::links::item_name(item);
    let subject = item
        .healing
        .as_ref()
        .and_then(|healing| healing.subject.as_ref())
        .map(|id| {
            items
                .iter()
                .find(|other| &other.id == id)
                .map_or_else(|| id.clone(), bongos_pools_model::links::item_name)
        });
    match subject {
        Some(subject) => format!(
            "repair {name} of {subject} exhausted its attempts at the repair depth: {name} and {subject} need you"
        ),
        None => format!("fix {name} exhausted its attempts at the repair depth: it needs you"),
    }
}

/// The needs-you items owed in the store `writer` writes, as `(item id, text)`.
pub fn owed_needs_you(writer: &StateWriter) -> Result<Vec<(String, String)>> {
    writer.read(|read| {
        Ok(read
            .kv(QUEUES_NAMESPACE)
            .scan(NEEDS_YOU_PREFIX)?
            .into_iter()
            .map(|(key, value)| {
                let id = key.trim_start_matches(NEEDS_YOU_PREFIX).to_string();
                let text = value
                    .get("text")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                (id, text)
            })
            .collect())
    })
}

/// Takes the needs-you items owed in the store `writer` writes, in one transaction, and returns
/// them as `(item id, text)`: each is delivered once, then its key is gone. A store with none is
/// not written.
pub fn take_owed_needs_you(writer: &StateWriter) -> Result<Vec<(String, String)>> {
    if owed_needs_you(writer)?.is_empty() {
        return Ok(Vec::new());
    }
    writer.transact(|tx| {
        let owed = tx.as_read().kv(QUEUES_NAMESPACE).scan(NEEDS_YOU_PREFIX)?;
        let mut taken = Vec::new();
        for (key, value) in owed {
            let text = value
                .get("text")
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .to_string();
            tx.kv(QUEUES_NAMESPACE).delete(&key)?;
            taken.push((key.trim_start_matches(NEEDS_YOU_PREFIX).to_string(), text));
        }
        Ok(taken)
    })
}

/// Opens `item` again with no attempt, as `queue: requeue` does an exhausted or closed one.
pub(crate) fn reopen(item: &mut Item) {
    item.state = ItemState::Open;
    item.attempts = 0;
    item.claim = None;
    item.ended = None;
    item.refused = None;
}

/// The subject of `repair`, a repair that just ended done under `rule`, requeued in place among
/// `items` when it is still exhausted: the repair's work lets it run again. `None` when `repair`
/// is no repair, or its subject is gone or no longer exhausted.
pub(crate) fn requeue_subject<'a>(
    repair: &Item,
    items: impl IntoIterator<Item = &'a mut Item>,
    rule: Option<&RepairRule>,
) -> Option<Item> {
    rule.filter(|rule| rule.repairs(repair))?;
    if repair.state != ItemState::Done {
        return None;
    }
    let subject = repair.healing.as_ref()?.subject.as_ref()?;
    let item = items.into_iter().find(|item| {
        &item.id == subject && item.queue == repair.queue && item.state == ItemState::Exhausted
    })?;
    reopen(item);
    Some(item.clone())
}

/// [`requeue_subject`] in `tx`, for a project whose queues are its own store's.
pub(crate) fn requeue_subject_in(
    tx: &mut StateTx,
    repair: &Item,
    rule: Option<&RepairRule>,
) -> Result<Option<Item>> {
    if rule.is_none_or(|rule| !rule.repairs(repair)) {
        return Ok(None);
    }
    let mut items = read_items(&tx.as_read().kv(QUEUES_NAMESPACE), &repair.queue)?;
    let Some(subject) = requeue_subject(repair, items.iter_mut(), rule) else {
        return Ok(None);
    };
    put_item(tx, &subject)?;
    log::info!(
        "queues: repair {} of {} is done; its subject {} is requeued",
        repair.seq,
        repair.queue,
        subject.seq
    );
    Ok(Some(subject))
}

/// Counts a failed attempt at `item`, as of run `run` failing with `reason`: the attempt and the
/// failure are recorded (the oldest dropped past `failures_kept`), the claim cleared, and the
/// item reopened, or exhausted once `max_attempts` attempts failed.
pub(crate) fn count_failure(
    item: &mut Item,
    run: &str,
    reason: String,
    limits: QueueLimits,
    max_attempts: u32,
    by: String,
    now: String,
) {
    item.attempts += 1;
    item.failures.push(Failure {
        attempt: item.attempts,
        run: run.to_string(),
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
            by,
            at: now,
            why: format!("attempt {} of {max_attempts} failed", item.attempts),
        });
    } else {
        item.state = ItemState::Open;
    }
}

/// [`RepairRule::attempt_kind`] under `rule`, a verdict with no rule.
pub(crate) fn attempt_kind_of(
    rule: Option<&RepairRule>,
    item: &Item,
    remote: bool,
    facts: Option<&AttemptFacts>,
    lost: Option<LostClass>,
) -> (AttemptKind, Option<u32>) {
    rule.map_or((AttemptKind::Verdict, None), |rule| {
        rule.attempt_kind(item, remote, facts, lost)
    })
}

/// Settles an ended attempt at `item` (run `run` failing with `reason`) as `kind` says
/// ([`RepairRule::attempt_kind`]), the claim cleared in every case:
///
/// - A verdict is [`count_failure`]; an item it exhausts that already has a retry record gets
///   reason fix.
/// - An end its environment caused counts no attempt: it is recorded as an [`EnvironmentEnd`]
///   (the attempt it would have been, the run, why, when; the oldest dropped past
///   `failures_kept`), the item's environment count goes up, and the item reopens, or is
///   exhausted with reason environment once that count reaches `environment_bound`.
/// - A diagnosis counts no attempt either: the run's failure is recorded and the item is exhausted
///   at once with reason diagnosis, naming what it blamed.
///
/// An item with no self-healing record gets one for an environment end or a diagnosis.
#[allow(clippy::too_many_arguments)]
pub(crate) fn count_end(
    item: &mut Item,
    run: &str,
    reason: String,
    kind: AttemptKind,
    limits: QueueLimits,
    max_attempts: u32,
    environment_bound: Option<u32>,
    by: String,
    now: String,
) {
    let why = match kind {
        AttemptKind::Verdict => {
            count_failure(item, run, reason, limits, max_attempts, by, now);
            // A retry record from an earlier exhaustion now says the fix exhausted it.
            if item.state == ItemState::Exhausted
                && item
                    .healing
                    .as_ref()
                    .is_some_and(|healing| healing.retry.is_some())
            {
                set_exhaust_reason(item, ExhaustReason::Fix);
            }
            return;
        }
        AttemptKind::Environment(why) => why,
        AttemptKind::Diagnosis(target) => {
            item.failures.push(Failure {
                attempt: item.attempts + 1,
                run: run.to_string(),
                reason,
                at: now.clone(),
            });
            trim_to(&mut item.failures, limits.failures_kept);
            item.claim = None;
            item.state = ItemState::Exhausted;
            let blamed = match target {
                bongos_pools_model::Target::Engine => "the engine",
                bongos_pools_model::Target::Definitions => "the definitions",
            };
            item.ended = Some(Ended {
                by,
                at: now,
                why: format!("diagnosis: attempt {} blamed {blamed}", item.attempts + 1),
            });
            set_exhaust_reason(
                item,
                ExhaustReason::Diagnosis {
                    target,
                    filed: None,
                },
            );
            return;
        }
    };
    let healing = item.healing.get_or_insert_with(Default::default);
    healing.environment.push(EnvironmentEnd {
        attempt: item.attempts + 1,
        run: run.to_string(),
        why: if reason.is_empty() {
            why
        } else {
            format!("{why} ({reason})")
        },
        at: now.clone(),
    });
    trim_to(&mut healing.environment, limits.failures_kept);
    healing.environment_count = healing.environment_count.saturating_add(1);
    let count = healing.environment_count;
    item.claim = None;
    match environment_bound {
        Some(bound) if count >= bound => {
            item.state = ItemState::Exhausted;
            item.ended = Some(Ended {
                by,
                at: now,
                why: format!("environment: {count} environment failures"),
            });
            set_exhaust_reason(item, ExhaustReason::Environment);
        }
        _ => item.state = ItemState::Open,
    }
}

/// Drops the oldest of `kept` past `limit`.
fn trim_to<T>(kept: &mut Vec<T>, limit: u32) {
    let limit = limit as usize;
    if kept.len() > limit {
        let excess = kept.len() - limit;
        kept.drain(..excess);
    }
}

/// Records on `item`'s retry state why it exhausted, keeping the rest of the state.
fn set_exhaust_reason(item: &mut Item, reason: ExhaustReason) {
    let healing = item.healing.get_or_insert_with(Default::default);
    healing.retry.get_or_insert_with(Default::default).reason = reason;
}

/// Why [`Queues::reopen_counted`] refused an item: it is not done. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotDone {
    pub queue: String,
    pub seq: u64,
    pub state: ItemState,
}

impl fmt::Display for NotDone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "item {} of {} is {}; only a done item is reopened with an attempt counted",
            self.seq,
            self.queue,
            state_name(self.state)
        )
    }
}

impl std::error::Error for NotDone {}

/// Opens `item`, which must be done, again with one more attempt and a failure recorded (`why`,
/// by `by`, at `now`), as a failed run's settle counts one ([`count_failure`]); exhausted instead
/// once its attempts reach `max_attempts`. An item that is not done is refused with [`NotDone`]
/// and left as it is.
pub(crate) fn reopen_counted_in(
    item: &mut Item,
    why: &str,
    by: &str,
    limits: QueueLimits,
    max_attempts: u32,
    now: String,
) -> Result<()> {
    if item.state != ItemState::Done {
        return Err(anyhow::Error::new(NotDone {
            queue: item.queue.clone(),
            seq: item.seq,
            state: item.state,
        }));
    }
    count_failure(
        item,
        by,
        why.to_string(),
        limits,
        max_attempts,
        by.to_string(),
        now,
    );
    if item.state == ItemState::Open {
        item.ended = None;
    }
    item.refused = None;
    Ok(())
}

/// What a push came to: the item written, and whether the push was folded into a live item of a
/// queue that declares `dedupe` (then `item` is that item, with the push's stop added) instead of
/// adding a new one.
#[derive(Clone, Debug, PartialEq)]
pub struct Pushed {
    pub item: Item,
    pub folded: bool,
}

/// How a push onto a queue that declares `dedupe` folds: the queue's declaration, and how many
/// stops a folded item keeps.
#[derive(Clone, Copy)]
pub(crate) struct Dedupe<'a> {
    pub decl: &'a QueueDecl,
    pub kept: usize,
    /// What a new item's healing record starts with besides its first stop.
    pub seed: Option<HealSeed<'a>>,
    /// The heal a push begins, judged on the item in the write that files the push.
    pub heal: Option<HealBid<'a>>,
}

/// What the fix-queue sink gives a new item's healing record: how deep a repair it is and, for a
/// stop only a person can answer, why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealSeed<'a> {
    pub depth: u32,
    pub person: Option<&'a str>,
    /// The task branch the stop's run left behind, when the fix continues on it: a new item
    /// starts with it, and an item the stop folds into has its branch record replaced by it, in
    /// the same write that files the stop. `None` leaves an item's branch record as it is.
    pub branch: Option<&'a TaskBranch>,
}

/// A heal that begins with the push filing its stop: in the same write the item's `heals` count
/// is bumped and the item is claimed for `engine` with the reserved `run`, while fewer than
/// `max_heals` heals were counted and nobody holds the item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealBid<'a> {
    pub engine: &'a str,
    pub run: &'a str,
    pub max_heals: u32,
}

/// What a [`HealBid`] got on the item it was judged on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealVerdict {
    /// The heal was counted and the item is claimed for it.
    Allowed,
    /// `max_heals` heals were counted already: nothing was counted or claimed.
    Spent,
    /// The item is claimed, ended, exhausted or waits on a person: nothing was counted or claimed.
    Held,
}

impl HealBid<'_> {
    /// Judges the bid on `item` (with its stop already added), `held` when another engine holds
    /// it (a remote item's holder): bumps `heals` and claims it, since `since`, when allowed.
    pub(crate) fn judge(&self, item: &mut Item, held: bool, since: &str) -> HealVerdict {
        let healing = item.healing.get_or_insert_with(Default::default);
        if healing.heals >= self.max_heals {
            return HealVerdict::Spent;
        }
        let free = item.state == ItemState::Open
            && item.claim.is_none()
            && healing.person.is_none()
            && !held;
        if !free {
            return HealVerdict::Held;
        }
        healing.heals += 1;
        item.state = ItemState::Claimed;
        item.claim = Some(Claim {
            by: ClaimBy::Heal(self.engine.to_string()),
            run: self.run.to_string(),
            since: since.to_string(),
        });
        HealVerdict::Allowed
    }

    /// The verdict `item`, as the push wrote it, holds for this bid.
    pub fn verdict_of(&self, item: &Item) -> HealVerdict {
        let ours = item.claim.as_ref().is_some_and(|claim| {
            claim.run == self.run && claim.by == ClaimBy::Heal(self.engine.to_string())
        });
        let heals = item.healing.as_ref().map_or(0, |healing| healing.heals);
        if ours {
            HealVerdict::Allowed
        } else if heals >= self.max_heals {
            HealVerdict::Spent
        } else {
            HealVerdict::Held
        }
    }
}

/// Whether `item` is claimed by a heal.
pub(crate) fn is_heal_claim(item: &Item) -> bool {
    item.claim
        .as_ref()
        .is_some_and(|claim| matches!(claim.by, ClaimBy::Heal(_)))
}

/// Whether `item` is claimed by a heal on `engine`.
pub(crate) fn heal_claimed_by(item: &Item, engine: &str) -> bool {
    item.is_claimed()
        && item
            .claim
            .as_ref()
            .is_some_and(|claim| matches!(&claim.by, ClaimBy::Heal(by) if by == engine))
}

/// Whether `item` holds the heal claim a heal on `engine` made under run id `run`: not a later
/// claim of the same engine on the same item.
pub(crate) fn holds_heal_claim(item: &Item, engine: &str, run: &str) -> bool {
    heal_claimed_by(item, engine) && item.claim.as_ref().is_some_and(|claim| claim.run == run)
}

/// Ends the heal claim on `item`: done with `done` (the end), or open again with no attempt.
pub(crate) fn end_heal_claim(item: &mut Item, done: Option<Ended>) {
    item.claim = None;
    match done {
        Some(ended) => {
            item.state = ItemState::Done;
            item.ended = Some(ended);
        }
        None => item.state = ItemState::Open,
    }
}

impl Dedupe<'_> {
    /// The live item of the queue's `items` that a push with `fields` folds into, as a copy to
    /// change, or `None` when the push is a new item.
    pub(crate) fn target(&self, items: &[Item], fields: &BTreeMap<String, String>) -> Option<Item> {
        bongos_pools_model::target(items, self.decl, fields).cloned()
    }

    /// Adds the stop of a push with `fields`, pushed at `at`, to `into`, the item it folds into.
    /// The push's links are not merged here: they are resolved and checked against `into` itself
    /// first ([`add_links`]), so a self-link, a cycle or a state that takes no links is judged on
    /// the item folded into. A stop only a person can answer marks the item it folds into as
    /// the person's, so no pull or heal takes it any more; a plain stop never clears that mark.
    /// A stop that carries a task branch replaces the item's branch record (the newest stop's
    /// snapshot wins); one that carries none leaves it.
    pub(crate) fn add_stop(&self, into: &mut Item, fields: &BTreeMap<String, String>, at: &str) {
        bongos_pools_model::fold(into, fields, (&[], &[]), at, self.kept);
        if let Some(why) = self.seed.and_then(|seed| seed.person) {
            let healing = into.healing.get_or_insert_with(Default::default);
            if healing.person.is_none() {
                healing.person = Some(why.to_string());
            }
        }
        self.add_branch(into, Some(fields));
    }

    /// Puts the seed's task branch, when it has one, on `into`'s healing record and, when the
    /// push's `fields` are given, makes `into`'s [`BRANCH_FIELDS`] those of the push, so the
    /// listed fields show the branch record the item holds.
    fn add_branch(&self, into: &mut Item, fields: Option<&BTreeMap<String, String>>) {
        let Some(branch) = self.seed.and_then(|seed| seed.branch) else {
            return;
        };
        into.healing.get_or_insert_with(Default::default).branch = Some(branch.clone());
        if let Some(fields) = fields {
            for name in BRANCH_FIELDS {
                match fields.get(name) {
                    Some(value) => into.fields.insert(name.to_string(), value.clone()),
                    None => into.fields.remove(name),
                };
            }
        }
    }

    /// Makes `pushed`, a new item, hold its push as its first stop when the push carries the
    /// dedupe field, so the count is every push of its signature.
    pub(crate) fn first_stop(&self, pushed: &mut Item) {
        let carries = self
            .decl
            .dedupe
            .as_ref()
            .is_some_and(|name| pushed.fields.contains_key(name));
        if carries {
            let fields = pushed.fields.clone();
            let at = pushed.pushed.at.clone();
            self.add_stop(pushed, &fields, &at);
        }
        if let Some(seed) = self.seed {
            let healing = pushed.healing.get_or_insert_with(Default::default);
            healing.depth = seed.depth;
            healing.person = seed.person.map(str::to_string);
        }
        self.add_branch(pushed, None);
    }
}

/// The item fields that come with a stop's task branch: replaced together with the item's branch
/// record when a stop carrying a branch folds into it.
pub const BRANCH_FIELDS: [&str; 4] = ["branch", "snapshot", "node", "failing_output"];

/// `fields` with every value scrubbed; the names stay.
pub(crate) fn scrub_fields(
    scrub: &dyn ItemScrub,
    fields: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    scrub_item_parts(
        scrub,
        ItemParts {
            fields,
            ..ItemParts::default()
        },
    )
    .fields
}

/// Writes, in `tx`, an open item with `fields` and `links` at the end of `queue`, pushed by `by`
/// at `at`, and the queue's sequence number; the fields are not checked here
/// ([`Queues::check_push`] does). The links are resolved and checked against the queue's items as
/// this transaction reads them ([`add_links`]); a refusal is a [`LinkRefusal`] error, and the
/// transaction then writes nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_in(
    tx: &mut StateTx,
    queue: &str,
    fields: BTreeMap<String, String>,
    unattended: Option<bool>,
    links: &Links,
    tasks: &LinkTasks,
    by: &str,
    at: String,
    scrub: Option<&dyn ItemScrub>,
) -> Result<Item> {
    push_folding_in(
        tx, queue, fields, unattended, links, tasks, by, at, None, scrub,
    )
    .map(|pushed| pushed.item)
}

/// [`push_in`], except that with `dedupe` a push whose dedupe field matches a live item of the
/// queue folds into that item (its one write, in `tx`) and the queue's sequence number stays as
/// it is. The links are resolved and checked against the item folded into ([`add_links`]), so a
/// link to that item itself, a cycle through it, or links onto an item that is neither open nor
/// claimed refuse and nothing is written. A fold onto an exhausted item leaves it exhausted (a
/// push with links onto one is refused, except a stop's own links, which are then not added). A new item whose push carries the dedupe field holds the
/// push as its first stop ([`Dedupe::first_stop`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_folding_in(
    tx: &mut StateTx,
    queue: &str,
    fields: BTreeMap<String, String>,
    unattended: Option<bool>,
    links: &Links,
    tasks: &LinkTasks,
    by: &str,
    at: String,
    dedupe: Option<Dedupe<'_>>,
    scrub: Option<&dyn ItemScrub>,
) -> Result<Pushed> {
    // The scrub runs before anything is compared or written, so no unscrubbed copy is stored and
    // two pushes of one input fold alike.
    let scrubbed_links;
    let (fields, links) = match scrub {
        Some(scrub) => {
            scrubbed_links = links.scrubbed(scrub);
            (scrub_fields(scrub, fields), &scrubbed_links)
        }
        None => (fields, links),
    };
    let last = match tx.kv(QUEUES_NAMESPACE).get(&seq_key(queue))? {
        Some(toml::Value::Integer(last)) => u64::try_from(last).unwrap_or(0),
        _ => 0,
    };
    let seq = last + 1;
    let mut item = Item {
        scope: None,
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
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    };
    let folds = dedupe.filter(|dedupe| dedupe.decl.dedupe.is_some());
    let items = if links.is_empty() && folds.is_none() {
        Vec::new()
    } else {
        read_items(&tx.as_read().kv(QUEUES_NAMESPACE), queue)?
    };
    if let Some(dedupe) = folds
        && let Some(mut folded) = dedupe.target(&items, &item.fields)
    {
        if !links.is_empty() && !(links.stopped && folded.state == ItemState::Exhausted) {
            add_links(&mut folded, links, &items, tasks, &item.pushed).map_err(LinkRefusal)?;
        }
        links.scope_onto(&mut folded);
        dedupe.add_stop(&mut folded, &item.fields, &item.pushed.at);
        if let Some(bid) = dedupe.heal {
            bid.judge(&mut folded, false, &item.pushed.at);
        }
        put_item(tx, &folded)?;
        return Ok(Pushed {
            item: folded,
            folded: true,
        });
    }
    links.scope_onto(&mut item);
    if !links.is_empty() {
        let added = item.pushed.clone();
        add_links(&mut item, links, &items, tasks, &added).map_err(LinkRefusal)?;
    }
    if let Some(dedupe) = folds {
        dedupe.first_stop(&mut item);
        if let Some(bid) = dedupe.heal {
            let since = item.pushed.at.clone();
            bid.judge(&mut item, false, &since);
        }
    }
    let seq_value = i64::try_from(seq).context("the sequence of the queue ran out")?;
    tx.kv(QUEUES_NAMESPACE)
        .put(&seq_key(queue), toml::Value::Integer(seq_value))?;
    put_item(tx, &item)?;
    Ok(Pushed {
        item,
        folded: false,
    })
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
    /// The links are off, name nothing, or contradict each other or what they link; the reason.
    Links(String),
}

impl PushRefused {
    /// The refusal of a write that failed with `error`: its links' refusal when they refused it,
    /// the store's error otherwise.
    fn of_write(error: anyhow::Error) -> PushRefused {
        match link_refusal(&error) {
            Some(reason) => PushRefused::Links(reason),
            None => PushRefused::Store(format!("{error:#}")),
        }
    }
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
            PushRefused::Links(reason) => f.write_str(reason),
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
    /// The scrub of an item's text on a hosted job; `None` on the desktop, which scrubs nothing.
    pub item_scrub: Option<Arc<dyn ItemScrub>>,
    pub now: Clock,
}

/// The remote queue stores of the projects whose authority is remote, by project. A project
/// with no entry keeps its queues in its own store. Clones share the entries.
#[derive(Clone, Default)]
pub struct RemoteQueues(Arc<Mutex<BTreeMap<String, Arc<RemoteQueueStore>>>>);

impl Global for RemoteQueues {}

impl RemoteQueues {
    /// From now on `project`'s queues are `store`'s, or its own store's again with `None`.
    pub fn set(&self, project: &str, store: Option<Arc<RemoteQueueStore>>) {
        let mut stores = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match store {
            Some(store) => {
                stores.insert(project.to_string(), store);
            }
            None => {
                stores.remove(project);
            }
        }
    }

    pub fn get(&self, project: &str) -> Option<Arc<RemoteQueueStore>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(project)
            .cloned()
    }
}

/// The queues of one project this process is the writer of.
pub struct Queues {
    parts: QueuesParts,
    pub(crate) remote: Option<Arc<RemoteQueueStore>>,
    /// The setting `queues.links`: while off, a push or link with links is refused.
    links_on: bool,
    /// The setting `queues.fix_scope`: whether a fix carries a scope note.
    fix_scope_on: bool,
    /// The pick graph task links resolve against; with none only items can be linked.
    tasks: Option<TasksSource>,
    /// The project's check declarations the default facts read; with none no check is known.
    checks: Option<ChecksSource>,
    /// The facts system filers place a fix by; `None` is the graph of `tasks`.
    scope_facts: Option<Arc<dyn ScopeFacts>>,
    /// The stops an item folded into by a dedupe push keeps.
    stops_kept: usize,
    /// The attempts at an item of a queue that sets no `max_attempts`, and the failures kept.
    limits: QueueLimits,
}

impl Queues {
    pub fn new(parts: QueuesParts) -> Queues {
        Queues {
            parts,
            remote: None,
            links_on: false,
            fix_scope_on: false,
            tasks: None,
            checks: None,
            scope_facts: None,
            stops_kept: bongos_pools_model::STOPS_KEPT,
            limits: QueueLimits::default(),
        }
    }

    /// Queues whose attempts and failures kept follow `limits` ([`QueueLimits::default`] by
    /// default) where a queue sets no `max_attempts`.
    pub fn with_limits(mut self, limits: QueueLimits) -> Queues {
        self.limits = limits;
        self
    }

    /// The attempts at an item of `queue`: its `max_attempts`, else the limits'.
    fn max_attempts_of(&self, queue: &str) -> u32 {
        self.parts
            .book
            .queue(&self.parts.project, queue)
            .and_then(|decl| decl.max_attempts)
            .unwrap_or(self.limits.max_attempts)
    }

    /// Queues whose dedupe pushes keep the newest `kept` stops on the item folded into
    /// ([`bongos_pools_model::STOPS_KEPT`] by default).
    pub fn with_stops_kept(mut self, kept: usize) -> Queues {
        self.stops_kept = kept;
        self
    }

    /// Queues whose pushes go to `remote` (see [`Queues::push_shared`]) when it is given.
    pub fn with_remote(mut self, remote: Option<Arc<RemoteQueueStore>>) -> Queues {
        self.remote = remote;
        self
    }

    /// The id of this engine on the remote authority the pushes go to, when there is one.
    pub fn remote_engine(&self) -> Option<String> {
        self.remote
            .as_ref()
            .map(|remote| remote.engine().as_str().to_string())
    }

    /// Queues that take links (the setting `queues.links`) when `on`; off by default.
    pub fn with_links(mut self, on: bool) -> Queues {
        self.links_on = on;
        self
    }

    /// Queues that carry a scope note on fixes (the setting `queues.fix_scope`) when `on`; off by
    /// default.
    pub fn with_fix_scope(mut self, on: bool) -> Queues {
        self.fix_scope_on = on;
        self
    }

    /// Queues whose task links resolve against the graph `tasks` gives; with none (the default)
    /// only items can be linked.
    pub fn with_tasks(mut self, tasks: Option<TasksSource>) -> Queues {
        self.tasks = tasks;
        self
    }

    /// Queues whose default scope facts read check declarations from the project text `checks`
    /// gives; with none (the default) no check is known.
    pub fn with_checks(mut self, checks: Option<ChecksSource>) -> Queues {
        self.checks = checks;
        self
    }

    /// The tasks links resolve against now: the source's graph, with the slugs of the master
    /// definitions.
    fn link_tasks(&self) -> LinkTasks {
        let graph = self.tasks.as_ref().and_then(|source| source());
        LinkTasks::new(graph, &self.parts.writer.definitions())
    }

    fn check_links_on(&self, links: &Links) -> Result<(), PushRefused> {
        // The links of a stop's fix are the engine's own and are not a person's setting.
        if !links.is_empty() && !self.links_on && !links.stopped {
            return Err(PushRefused::Links(LINKS_OFF.to_string()));
        }
        Ok(())
    }

    /// [`Queues::push`] on a project whose queues are on the remote authority: the checks are the
    /// same, and the item lands in the remote queue, never in this process's store. The links are
    /// checked against the remote queue as read for the swap that writes the item and its links;
    /// a swap that fails queues nothing and says why.
    pub async fn push_shared(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        self.push_shared_folding(queue, fields, unattended, links, by)
            .await
            .map(|pushed| pushed.item)
    }

    /// [`Queues::push_shared`], answering whether the push folded into a live item (a queue that
    /// declares `dedupe`): the fold is decided in the swap that writes it, so after a lost swap it
    /// is decided again on the new read.
    pub async fn push_shared_folding(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
    ) -> Result<Pushed, PushRefused> {
        self.push_shared_seeded(queue, fields, unattended, links, by, None)
            .await
    }

    /// [`Queues::push_shared_folding`] where a new item's healing record also starts with `seed`
    /// (the fix-queue sink's push).
    pub async fn push_shared_seeded(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
        seed: Option<HealSeed<'_>>,
    ) -> Result<Pushed, PushRefused> {
        self.push_shared_bidding(queue, fields, unattended, links, by, seed, None)
            .await
    }

    /// [`Queues::push_shared_seeded`] that also begins the heal `heal` on the item the push files
    /// into, in the one write (a local transaction, or a remote swap decided again after a lost
    /// swap) that adds the stop: [`HealBid::verdict_of`] the item answers what the heal got.
    #[allow(clippy::too_many_arguments)]
    pub async fn push_shared_bidding(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
        seed: Option<HealSeed<'_>>,
        heal: Option<HealBid<'_>>,
    ) -> Result<Pushed, PushRefused> {
        let Some(remote) = &self.remote else {
            return self.push_bidding(queue, fields, unattended, links, by, seed, heal);
        };
        let decl = self.checked_decl(queue, &fields, &links)?;
        // Scrubbed before the dedupe compares and before `scope_onto`, as a local push is.
        let (fields, links) = match self.parts.item_scrub.as_deref() {
            Some(scrub) => (scrub_fields(scrub, fields), links.scrubbed(scrub)),
            None => (fields, links),
        };
        let tasks = self.link_tasks();
        let dedupe = Dedupe {
            decl: &decl,
            kept: self.stops_kept,
            seed,
            heal,
        };
        let pushed = remote
            .enqueue_folding(
                queue,
                &bongos_work_model::new_id(),
                fields,
                unattended,
                by,
                Some(dedupe),
                |item, items, added| {
                    links.scope_onto(item);
                    if links.is_empty() || (links.stopped && item.state == ItemState::Exhausted) {
                        return Ok(());
                    }
                    add_links(item, &links, items, &tasks, added)
                        .map_err(|reason| anyhow::Error::new(LinkRefusal(reason)))
                },
            )
            .await
            .map_err(PushRefused::of_write)?;
        log::info!(
            "queues: {by} {} item {} {} {queue} of {} on the remote",
            if pushed.folded {
                "folded a stop into"
            } else {
                "pushed"
            },
            pushed.item.seq,
            if pushed.folded { "of" } else { "onto" },
            self.parts.project
        );
        Ok(pushed)
    }

    /// Pushes an item with `fields` (by name, as text) onto `queue`, by `by`; see the module
    /// documentation. `unattended` is the item's own unattended choice, when given. `links` are
    /// resolved and checked in the transaction that writes the item with them, so the check sees
    /// the queue it writes over; a refusal writes nothing.
    pub fn push(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        self.push_folding(queue, fields, unattended, links, by)
            .map(|pushed| pushed.item)
    }

    /// [`Queues::push`], answering whether the push folded into a live item of a queue that
    /// declares `dedupe`, in the one transaction that would have written a new item.
    pub fn push_folding(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
    ) -> Result<Pushed, PushRefused> {
        self.push_seeded(queue, fields, unattended, links, by, None)
    }

    /// [`Queues::push_folding`] where a new item's healing record also starts with `seed`.
    pub fn push_seeded(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
        seed: Option<HealSeed<'_>>,
    ) -> Result<Pushed, PushRefused> {
        self.push_bidding(queue, fields, unattended, links, by, seed, None)
    }

    /// [`Queues::push_seeded`] that also begins the heal `heal` in the push's transaction.
    #[allow(clippy::too_many_arguments)]
    fn push_bidding(
        &self,
        queue: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        links: Links,
        by: &str,
        seed: Option<HealSeed<'_>>,
        heal: Option<HealBid<'_>>,
    ) -> Result<Pushed, PushRefused> {
        let parts = &self.parts;
        // Read once: the push scrubs with the scrub it started with.
        let scrub = parts.item_scrub.clone();
        let decl = self.checked_decl(queue, &fields, &links)?;
        let tasks = if links.is_empty() {
            LinkTasks::default()
        } else {
            self.link_tasks()
        };
        let at = (parts.now)();
        let dedupe = Dedupe {
            decl: &decl,
            kept: self.stops_kept,
            seed,
            heal,
        };
        let pushed = parts
            .writer
            .transact(|tx| {
                push_folding_in(
                    tx,
                    queue,
                    fields,
                    unattended,
                    &links,
                    &tasks,
                    by,
                    at,
                    Some(dedupe),
                    scrub.as_deref(),
                )
            })
            .map_err(PushRefused::of_write)?;
        log::info!(
            "queues: {by} {} item {} {} {queue} of {}",
            if pushed.folded {
                "folded a stop into"
            } else {
                "pushed"
            },
            pushed.item.seq,
            if pushed.folded { "of" } else { "onto" },
            parts.project
        );
        Ok(pushed)
    }

    /// Whether `fields` may be pushed onto `queue`: the queue is declared, the fields follow its
    /// declaration and none holds a secret, and `links` are given only while links are on (the
    /// links themselves are checked in the write). Writes nothing.
    pub fn check_push(
        &self,
        queue: &str,
        fields: &BTreeMap<String, String>,
        links: &Links,
    ) -> Result<(), PushRefused> {
        self.checked_decl(queue, fields, links).map(|_| ())
    }

    /// Whether `queue` is declared with an item field named `field`.
    pub fn declares_field(&self, queue: &str, field: &str) -> bool {
        self.parts
            .book
            .queue(&self.parts.project, queue)
            .is_some_and(|decl| decl.item.iter().any(|declared| declared.name == field))
    }

    /// The field `queue` de-duplicates on: `Err` when the queue is not declared, `Ok(None)` when it
    /// declares no `dedupe`.
    pub fn dedupe_field(&self, queue: &str) -> Result<Option<String>, PushRefused> {
        self.parts
            .book
            .queue(&self.parts.project, queue)
            .map(|decl| decl.dedupe)
            .ok_or_else(|| PushRefused::NoQueue(queue.to_string()))
    }

    /// [`Queues::check_push`], answering the queue's declaration.
    fn checked_decl(
        &self,
        queue: &str,
        fields: &BTreeMap<String, String>,
        links: &Links,
    ) -> Result<QueueDecl, PushRefused> {
        let parts = &self.parts;
        self.check_links_on(links)?;
        let decl = parts
            .book
            .queue(&parts.project, queue)
            .ok_or_else(|| PushRefused::NoQueue(queue.to_string()))?;
        let master = parts.writer.definitions();
        check_fields(&decl, fields, |task| master.task(task).is_some())
            .map_err(PushRefused::Fields)?;
        let patterns =
            compile_secret_patterns(&parts.secret_patterns).map_err(PushRefused::Patterns)?;
        if let Some(field) = secret_field(fields, |text| {
            patterns.iter().any(|pattern| pattern.is_match(text))
        }) {
            return Err(PushRefused::Secret {
                field: field.to_string(),
            });
        }
        Ok(decl)
    }

    /// `queue: requeue`: item `seq` of `queue`, exhausted or closed, is open again with no
    /// attempt. It keeps its failures and its place in push order, so the next pulling lane takes
    /// it first, and a refused start it had is cleared. An open item whose start was refused is
    /// requeued by clearing its refusal (and its attempts), so pulls and consumers take it again.
    /// Under a remote authority this is [`Queues::requeue_shared`], awaited here.
    pub fn requeue(&self, queue: &str, seq: u64, by: &str) -> Result<Item> {
        if self.remote.is_some() {
            return futures::executor::block_on(self.requeue_shared(queue, seq, by));
        }
        let item = self.change_item(queue, seq, |item| requeue_in(item, queue, seq))?;
        log::info!("queues: {by} requeued item {seq} of {queue}");
        Ok(item)
    }

    /// [`Queues::requeue`] on a project whose queues are on the remote authority: the item is
    /// reopened on its queue's record in one swap, checked against that record as read, then on
    /// this store's copy when it has one. A swap that fails reopens nothing, and says why.
    pub async fn requeue_shared(&self, queue: &str, seq: u64, by: &str) -> Result<Item> {
        let Some(remote) = &self.remote else {
            return self.requeue(queue, seq, by);
        };
        let requeued = remote
            .change_items(queue, "requeueing an item of", |items| {
                let item = items
                    .iter_mut()
                    .find(|item| item.seq == seq)
                    .with_context(|| format!("queue {queue} has no item {seq}"))?;
                requeue_in(item, queue, seq)?;
                Ok(Some(item.clone()))
            })
            .await
            .inspect_err(|error| {
                log::warn!("queues: requeueing item {seq} of {queue} on the remote: {error:#}");
            })?
            .context("a requeue always writes")?;
        // This store's copy, when this engine settled one, agrees with the record.
        let has_copy = self
            .items(queue)
            .is_ok_and(|items| items.iter().any(|item| item.seq == seq));
        if has_copy
            && let Err(error) = self.change_item(queue, seq, |item| requeue_in(item, queue, seq))
        {
            log::warn!("queues: requeueing this store's copy of item {seq} of {queue}: {error:#}");
        }
        log::info!(
            "queues: {by} requeued item {seq} of {queue} of {} on the remote",
            self.parts.project
        );
        Ok(requeued)
    }

    /// `queue: close`: item `seq` of `queue`, open or exhausted, is closed by `by` with
    /// `reason`. A claimed item is refused: its run is cancelled first. Under a remote authority
    /// this is [`Queues::close_shared`], awaited here.
    pub fn close(&self, queue: &str, seq: u64, by: &str, reason: &str) -> Result<Item> {
        if self.remote.is_some() {
            return futures::executor::block_on(self.close_shared(queue, seq, by, reason));
        }
        let at = (self.parts.now)();
        let item = self.change_item(queue, seq, |item| close_in(item, by, &at, reason))?;
        log::info!("queues: {by} closed item {seq} of {queue}: {reason}");
        Ok(item)
    }

    /// [`Queues::close`] on a project whose queues are on the remote authority: the item is
    /// closed on its queue's record in one swap, checked against that record as read, then on
    /// this store's copy when it has one. Only once the swap has landed is each task the fix held
    /// released ([`RemoteQueueStore::release_held_tasks`]); a swap that fails closes and releases
    /// nothing, and says why.
    pub async fn close_shared(
        &self,
        queue: &str,
        seq: u64,
        by: &str,
        reason: &str,
    ) -> Result<Item> {
        let Some(remote) = &self.remote else {
            return self.close(queue, seq, by, reason);
        };
        let at = (self.parts.now)();
        let closed = remote
            .change_items(queue, "closing an item of", |items| {
                let item = items
                    .iter_mut()
                    .find(|item| item.seq == seq)
                    .with_context(|| format!("queue {queue} has no item {seq}"))?;
                close_in(item, by, &at, reason)?;
                Ok(Some(item.clone()))
            })
            .await
            .inspect_err(|error| {
                log::warn!(
                    "queues: closing item {seq} of {queue} on the remote, nothing released: {error:#}"
                );
            })?
            .context("a close always writes")?;
        // This store's copy, when this engine settled one, agrees with the record.
        let has_copy = self.items(queue).is_ok_and(|items| {
            items.iter().any(|item| {
                item.seq == seq && matches!(item.state, ItemState::Open | ItemState::Exhausted)
            })
        });
        if has_copy
            && let Err(error) = self.change_item(queue, seq, |item| close_in(item, by, &at, reason))
        {
            log::warn!("queues: closing this store's copy of item {seq} of {queue}: {error:#}");
        }
        log::info!(
            "queues: {by} closed item {seq} of {queue} of {} on the remote: {reason}",
            self.parts.project
        );
        // A closed fix no longer holds the tasks it stopped.
        remote.release_held_tasks(&closed).await;
        Ok(closed)
    }

    /// Closes item `seq` of `queue` when it is `Done` (its fix job succeeded), by `by` with
    /// `reason`: the flaky test registry's closer, once the test passed its repeat runs. Any other
    /// state is refused and nothing is written. Locally one transaction; under a remote authority
    /// one swap of the queue's record, checked against that record as read, then this store's
    /// copy when it has one.
    pub async fn close_done_shared(
        &self,
        queue: &str,
        seq: u64,
        by: &str,
        reason: &str,
    ) -> Result<Item> {
        let at = (self.parts.now)();
        let Some(remote) = &self.remote else {
            let item = self.change_item(queue, seq, |item| close_done_in(item, by, &at, reason))?;
            log::info!("queues: {by} closed done item {seq} of {queue}: {reason}");
            return Ok(item);
        };
        let closed = remote
            .change_items(queue, "closing a done item of", |items| {
                let item = items
                    .iter_mut()
                    .find(|item| item.seq == seq)
                    .with_context(|| format!("queue {queue} has no item {seq}"))?;
                close_done_in(item, by, &at, reason)?;
                Ok(Some(item.clone()))
            })
            .await?
            .context("a close always writes")?;
        let has_copy = self.items(queue).is_ok_and(|items| {
            items
                .iter()
                .any(|item| item.seq == seq && item.state == ItemState::Done)
        });
        if has_copy
            && let Err(error) =
                self.change_item(queue, seq, |item| close_done_in(item, by, &at, reason))
        {
            log::warn!("queues: closing this store's copy of item {seq} of {queue}: {error:#}");
        }
        log::info!(
            "queues: {by} closed done item {seq} of {queue} of {} on the remote: {reason}",
            self.parts.project
        );
        Ok(closed)
    }

    /// Puts `text` in the `note` field of item `seq` of `queue`, whatever its state, replacing an
    /// earlier note. Locally one transaction; under a remote authority one swap of the queue's
    /// record, checked against that record as read, then this store's copy when it has one. A
    /// missing item is refused and nothing is written.
    pub async fn note_shared(&self, queue: &str, seq: u64, text: &str) -> Result<Item> {
        let write = |item: &mut Item| {
            item.fields.insert(NOTE_FIELD.to_string(), text.to_string());
            Ok(())
        };
        let Some(remote) = &self.remote else {
            return self.change_item(queue, seq, write);
        };
        let noted = remote
            .change_items(queue, "noting an item of", |items| {
                let item = items
                    .iter_mut()
                    .find(|item| item.seq == seq)
                    .with_context(|| format!("queue {queue} has no item {seq}"))?;
                write(item)?;
                Ok(Some(item.clone()))
            })
            .await?
            .context("a note always writes")?;
        if self
            .items(queue)
            .is_ok_and(|items| items.iter().any(|item| item.seq == seq))
            && let Err(error) = self.change_item(queue, seq, write)
        {
            log::warn!("queues: noting this store's copy of item {seq} of {queue}: {error:#}");
        }
        Ok(noted)
    }

    /// Ends the heal claim a heal on `engine` made under run id `run` on item `seq` of `queue`,
    /// in one write: with `healed` the item is done, otherwise it is open again (no attempt
    /// counted) so the fix workflow takes it. The item as written; `None` when the item no longer
    /// holds that claim (ended already, or claimed again by a later heal), with nothing written.
    /// Under a remote authority this is one swap of the queue's record
    /// ([`RemoteQueueStore::end_heal`]).
    pub async fn end_heal(
        &self,
        queue: &str,
        seq: u64,
        engine: &str,
        run: &str,
        healed: bool,
    ) -> Result<Option<Item>> {
        let done = healed.then(|| Ended {
            by: format!("a heal on {engine}"),
            at: (self.parts.now)(),
            why: "healed".to_string(),
        });
        if let Some(remote) = &self.remote {
            return remote.end_heal(queue, seq, engine, run, done).await;
        }
        self.parts.writer.transact(|tx| {
            let key = bongos_pools_model::item_key(queue, seq);
            let Some(value) = tx.kv(QUEUES_NAMESPACE).get(&key)? else {
                return Ok(None);
            };
            let mut item = parse_item(&key, value)
                .with_context(|| format!("item {seq} of {queue} cannot be read"))?;
            if !holds_heal_claim(&item, engine, run) {
                return Ok(None);
            }
            end_heal_claim(&mut item, done);
            put_item(tx, &item)?;
            Ok(Some(item))
        })
    }

    /// Opens item `seq` of `queue`, which is done, again with one more attempt and a failure
    /// recorded (`why`, by `by`), or exhausts it once its attempts reach the queue's
    /// `max_attempts`, the exhaustion notice then owed. Locally this is one transaction; under a
    /// remote authority one swap of the queue's record ([`RemoteQueueStore::reopen_counted`]),
    /// decided again on a new read after a lost swap, after which this store owes the notice of
    /// an exhausted item and keeps a copy of it, so the notice can be delivered. An item that is not done is
    /// refused with [`NotDone`], a missing one with its number, and nothing is written.
    pub async fn reopen_counted(&self, queue: &str, seq: u64, why: &str, by: &str) -> Result<Item> {
        let now = (self.parts.now)();
        let max_attempts = self.max_attempts_of(queue);
        let limits = self.limits;
        if let Some(remote) = &self.remote {
            let item = remote
                .reopen_counted(queue, seq, why, by, limits, max_attempts, &now)
                .await?;
            if item.state == ItemState::Exhausted
                && let Err(error) = self.parts.writer.transact(|tx| {
                    put_item(tx, &item)?;
                    let holds = held_task_names(&item, self.task_graph().as_deref());
                    exhaust_in(tx, &item, &holds, None, true, &now)?;
                    Ok(())
                })
            {
                log::warn!(
                    "queues: the exhaustion notice of item {seq} of {queue} was not written: {error:#}"
                );
            }
            log::info!(
                "queues: {by} reopened item {seq} of {queue} of {} on the remote with attempt {}: {why}",
                self.parts.project,
                item.attempts
            );
            return Ok(item);
        }
        let graph = self.task_graph();
        let item = self.parts.writer.transact(|tx| {
            let key = bongos_pools_model::item_key(queue, seq);
            let value = tx
                .kv(QUEUES_NAMESPACE)
                .get(&key)?
                .with_context(|| format!("queue {queue} has no item {seq}"))?;
            let mut item = parse_item(&key, value)
                .with_context(|| format!("item {seq} of {queue} cannot be read"))?;
            reopen_counted_in(&mut item, why, by, limits, max_attempts, now.clone())?;
            if item.state == ItemState::Exhausted {
                let holds = held_task_names(&item, graph.as_deref());
                exhaust_in(tx, &item, &holds, None, false, &now)?;
            }
            put_item(tx, &item)?;
            Ok(item)
        })?;
        log::info!(
            "queues: {by} reopened item {seq} of {queue} with attempt {}: {why}",
            item.attempts
        );
        Ok(item)
    }

    /// The items of `queue` a heal on `engine` claims now, oldest first (under a remote
    /// authority, those this engine holds there).
    pub async fn heal_claims(&self, queue: &str, engine: &str) -> Result<Vec<Item>> {
        if let Some(remote) = &self.remote {
            return remote.heal_claims(queue, engine).await;
        }
        Ok(self
            .items(queue)?
            .into_iter()
            .filter(|item| heal_claimed_by(item, engine))
            .collect())
    }

    /// `queue: link`: adds `links` to the item `reference` names (see [`Queues::find_item`]), by
    /// `by`. The item must be open or claimed; links are only added, each checked with the item's
    /// others against its queue in the one transaction that writes them. A refusal (links off,
    /// an unknown reference, a closed item, a contradiction) is [`PushRefused::Links`] and
    /// writes nothing.
    pub fn link(&self, reference: &str, links: Links, by: &str) -> Result<Item, PushRefused> {
        self.check_link(&links)?;
        let (queue, seq) = self
            .find_item(reference)
            .map_err(|error| PushRefused::Links(format!("{error:#}")))?;
        self.link_local(
            &queue,
            |item| item.seq == seq,
            format!("queue {queue} has no item {seq}"),
            links,
            by,
        )
    }

    /// `queue: link --own`: [`Queues::link`] on the item claimed by run `run` (the caller's
    /// `BONGOS_RUN_ID`), in whichever queue it is.
    pub fn link_own(&self, run: &str, links: Links, by: &str) -> Result<Item, PushRefused> {
        self.check_link(&links)?;
        let item = self
            .all_items()
            .map_err(|error| PushRefused::Store(format!("{error:#}")))?
            .into_iter()
            .find(|item| claimed_by_run(item, run))
            .ok_or_else(|| PushRefused::Links(no_claim_of(run)))?;
        self.link_local(
            &item.queue,
            |item| claimed_by_run(item, run),
            no_claim_of(run),
            links,
            by,
        )
    }

    /// [`Queues::link`] on a project whose queues are on the remote authority: the item is
    /// changed in one swap of its queue's record, checked against that record as read. An item
    /// is named `<queue>#<seq>` there.
    pub async fn link_shared(
        &self,
        reference: &str,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        let Some(remote) = &self.remote else {
            return self.link(reference, links, by);
        };
        self.check_link(&links)?;
        let (queue, seq) = self
            .find_item(reference)
            .map_err(|error| PushRefused::Links(format!("{error:#}")))?;
        self.link_remote(
            remote,
            &queue,
            |item| item.seq == seq,
            format!("queue {queue} has no item {seq}"),
            links,
            by,
        )
        .await
    }

    /// [`Queues::link_own`] on a project whose queues are on the remote authority: the declared
    /// queues are read for the item claimed by run `run`, which is then changed in one swap.
    pub async fn link_own_shared(
        &self,
        run: &str,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        let Some(remote) = &self.remote else {
            return self.link_own(run, links, by);
        };
        self.check_link(&links)?;
        let mut found = None;
        for decl in self.parts.book.queues(&self.parts.project).iter() {
            let view = remote
                .view(&decl.name)
                .await
                .map_err(|error| PushRefused::Store(format!("{error:#}")))?;
            if view
                .items
                .iter()
                .any(|shown| claimed_by_run(&shown.item, run))
            {
                found = Some(decl.name.clone());
                break;
            }
        }
        let queue = found.ok_or_else(|| PushRefused::Links(no_claim_of(run)))?;
        self.link_remote(
            remote,
            &queue,
            |item| claimed_by_run(item, run),
            no_claim_of(run),
            links,
            by,
        )
        .await
    }

    fn check_link(&self, links: &Links) -> Result<(), PushRefused> {
        self.check_links_on(links)?;
        if links.is_empty() {
            return Err(PushRefused::Links(
                "name a link to add (before or after)".to_string(),
            ));
        }
        Ok(())
    }

    fn link_stamp(&self, by: &str) -> Stamp {
        Stamp {
            by: by.to_string(),
            at: (self.parts.now)(),
        }
    }

    /// Adds `links` to the item of `queue` that `select` picks, in one transaction; `missing` is
    /// the refusal when none is picked.
    fn link_local(
        &self,
        queue: &str,
        select: impl Fn(&Item) -> bool,
        missing: String,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        let tasks = self.link_tasks();
        let added = self.link_stamp(by);
        let item = self
            .parts
            .writer
            .transact(|tx| {
                let items = read_items(&tx.as_read().kv(QUEUES_NAMESPACE), queue)?;
                let mut item = items
                    .iter()
                    .find(|item| select(item))
                    .cloned()
                    .ok_or(LinkRefusal(missing))?;
                add_links(&mut item, &links, &items, &tasks, &added).map_err(LinkRefusal)?;
                put_item(tx, &item)?;
                Ok(item)
            })
            .map_err(PushRefused::of_write)?;
        log::info!(
            "queues: {by} linked item {} of {queue} of {}",
            item.seq,
            self.parts.project
        );
        Ok(item)
    }

    /// [`Queues::link_local`] on the remote queue `queue`, as one swap.
    async fn link_remote(
        &self,
        remote: &RemoteQueueStore,
        queue: &str,
        select: impl Fn(&Item) -> bool,
        missing: String,
        links: Links,
        by: &str,
    ) -> Result<Item, PushRefused> {
        let tasks = self.link_tasks();
        let added = self.link_stamp(by);
        let item = remote
            .relink(queue, select, |item, items| {
                add_links(item, &links, items, &tasks, &added)
                    .map_err(|reason| anyhow::Error::new(LinkRefusal(reason)))
            })
            .await
            .map_err(PushRefused::of_write)?
            .ok_or(PushRefused::Links(missing))?;
        log::info!(
            "queues: {by} linked item {} of {queue} of {} on the remote",
            item.seq,
            self.parts.project
        );
        Ok(item)
    }

    /// Changes item `seq` of `queue` with `change` in one transaction; nothing is written when
    /// `change` refuses.
    fn change_item(
        &self,
        queue: &str,
        seq: u64,
        change: impl FnOnce(&mut Item) -> Result<()>,
    ) -> Result<Item> {
        self.parts.writer.transact(|tx| {
            let key = bongos_pools_model::item_key(queue, seq);
            let value = tx
                .kv(QUEUES_NAMESPACE)
                .get(&key)?
                .with_context(|| format!("queue {queue} has no item {seq}"))?;
            let mut item = parse_item(&key, value)
                .with_context(|| format!("item {seq} of {queue} cannot be read"))?;
            change(&mut item)?;
            put_item(tx, &item)?;
            Ok(item)
        })
    }

    /// Whether `queues.links` is on for these queues.
    pub fn links_on(&self) -> bool {
        self.links_on
    }

    /// The scheduled retry rounds the settings allow, while retries are on and these queues live on
    /// a remote authority that follows self-healing; else `None`.
    pub fn retry_rounds(&self) -> Option<u32> {
        self.remote
            .as_ref()
            .and_then(|remote| remote.retry_rounds())
    }

    /// Whether the setting `queues.fix_scope` was on when these queues were made.
    pub fn fix_scope_on(&self) -> bool {
        self.fix_scope_on
    }

    /// The facts system filers place a fix by: those set with [`Queues::set_scope_facts`], else
    /// the pick graph of these queues' task source.
    pub fn scope_facts(&self) -> Arc<dyn ScopeFacts> {
        match &self.scope_facts {
            Some(facts) => facts.clone(),
            None => {
                Arc::new(GraphScopeFacts::new(self.tasks.clone()).with_checks(self.checks.clone()))
            }
        }
    }

    /// Replaces the scope facts of these queues with `facts`; `None` restores the default.
    pub fn set_scope_facts(&mut self, facts: Option<Arc<dyn ScopeFacts>>) {
        self.scope_facts = facts;
    }

    /// The pick graph the task source gives now, if there is a source and it has a graph.
    pub fn task_graph(&self) -> Option<Arc<PickGraph>> {
        self.tasks.as_ref().and_then(|source| source())
    }

    /// The project these queues belong to.
    pub fn project(&self) -> &str {
        &self.parts.project
    }

    /// Every item of every queue, by queue and then push order.
    pub fn all_items(&self) -> Result<Vec<Item>> {
        self.parts
            .writer
            .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
    }

    /// The queue and sequence number a person's reference names: `<queue>#<seq>` (as the lists
    /// show it), `<queue>/<seq>`, or the item's id.
    pub fn find_item(&self, reference: &str) -> Result<(String, u64)> {
        for separator in ['#', '/'] {
            if let Some((queue, seq)) = reference.rsplit_once(separator)
                && let Ok(seq) = seq.parse::<u64>()
                && !queue.is_empty()
            {
                return Ok((queue.to_string(), seq));
            }
        }
        self.all_items()?
            .into_iter()
            .find(|item| item.id == reference)
            .map(|item| (item.queue, item.seq))
            .with_context(|| {
                format!("{reference} names no queue item (like fixes#3, or an item id)")
            })
    }

    /// The items of `queue`, in push order.
    pub fn items(&self, queue: &str) -> Result<Vec<Item>> {
        self.parts
            .writer
            .read(|read| read_items(&read.kv(QUEUES_NAMESPACE), queue))
    }
}

/// Closes `item`, open or exhausted, by `by` at `at` with `reason`; a claimed or ended item is
/// refused.
/// The transition of `queue: requeue` on `item` (item `seq` of `queue`): an exhausted or closed
/// item is open again with no attempt, and an open one whose start was refused loses its
/// refusal. Any other item is refused.
fn requeue_in(item: &mut Item, queue: &str, seq: u64) -> Result<()> {
    match item.state {
        // An open item whose start was refused is requeued too: its refusal clears.
        ItemState::Open if item.refused.is_some() => {
            item.attempts = 0;
            item.refused = None;
            Ok(())
        }
        ItemState::Exhausted | ItemState::Closed => {
            reopen(item);
            Ok(())
        }
        state => anyhow::bail!(
            "item {seq} of {queue} is {}; only an exhausted or closed item, or an open one whose start was refused, is requeued",
            state_name(state)
        ),
    }
}

fn close_in(item: &mut Item, by: &str, at: &str, reason: &str) -> Result<()> {
    let (queue, seq) = (item.queue.clone(), item.seq);
    match item.state {
        ItemState::Open | ItemState::Exhausted => {
            item.state = ItemState::Closed;
            item.claim = None;
            item.ended = Some(Ended {
                by: by.to_string(),
                at: at.to_string(),
                why: reason.to_string(),
            });
            Ok(())
        }
        ItemState::Claimed => anyhow::bail!(
            "item {seq} of {queue} is {}; cancel its run first",
            claim_text(item)
        ),
        state => anyhow::bail!(
            "item {seq} of {queue} is {}; only an open or exhausted item is closed",
            state_name(state)
        ),
    }
}

/// Closes `item` when it is `Done`, by `by` at `at` with `reason`; any other state is refused.
fn close_done_in(item: &mut Item, by: &str, at: &str, reason: &str) -> Result<()> {
    if item.state != ItemState::Done {
        anyhow::bail!(
            "item {} of {} is {}; only a done item is closed after its repeat runs",
            item.seq,
            item.queue,
            state_name(item.state)
        );
    }
    item.state = ItemState::Closed;
    item.claim = None;
    item.ended = Some(Ended {
        by: by.to_string(),
        at: at.to_string(),
        why: reason.to_string(),
    });
    Ok(())
}

/// Whether `item` is claimed by run `run`.
fn claimed_by_run(item: &Item, run: &str) -> bool {
    item.state == ItemState::Claimed && item.claim.as_ref().is_some_and(|claim| claim.run == run)
}

fn no_claim_of(run: &str) -> String {
    format!("no queue item is claimed by run {run}")
}

pub fn state_name(state: ItemState) -> &'static str {
    match state {
        ItemState::Open => "open",
        ItemState::Claimed => "claimed",
        ItemState::Done => "done",
        ItemState::Exhausted => "exhausted",
        ItemState::Closed => "closed",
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
    /// Each project's lane table, as its last pick gave it: the lanes an exhausted item of a
    /// `stop` queue stops are those whose kind pulls from it.
    tables: Mutex<BTreeMap<String, Arc<LaneTable>>>,
    /// Each project's pick graph, as its last pick gave it: the tasks an item exhausted outside
    /// a pick holds are read over it.
    graphs: Mutex<BTreeMap<String, Arc<PickGraph>>>,
    /// The projects whose items are taken from the remote authority's queues.
    remotes: RemoteQueues,
    /// `queues.links`: pulls follow the items' links (see [`QueuePulls::set_links`]).
    links: Arc<AtomicBool>,
    /// `queues.fix_scope`: pulls rank placed items first ([`QueuePulls::set_fix_scope`]).
    fix_scope: AtomicBool,
    /// The remote queues as the last refresh or take read them, which the holds of a remote
    /// project plan over ([`QueuePulls::refresh`]).
    views: RemoteViews,
    /// What each waiting fix of a project waits for, as its last pick planned it (a line each).
    waits: Mutex<BTreeMap<String, Vec<String>>>,
    /// Self-healing's repair rule while it is on ([`QueuePulls::set_repair`]); none by default.
    repair: Mutex<Option<RepairRule>>,
    /// The exhausted items whose swap on the remote failed after the local write, by project and
    /// item id: the next pass settles them on the remote again, so the repair decision is made
    /// there ([`QueuePulls::resettle_unsettled`]).
    unsettled: Unsettled,
    /// Each lane's take from its project's remote queues, from its pull to the pass after it
    /// landed ([`QueuePulls::remote_steps`]).
    takes: RemoteTakes,
    /// The copies a job's change settled in the lanes' transaction whose settle on the remote is
    /// owed, by project: the pass's remote steps settle them.
    owed: Mutex<Vec<(String, Item)>>,
    /// The fix a hosted job was planned for ([`QueuePulls::set_pick`]), by item id or name.
    pick: Mutex<Option<String>>,
    /// While set, every read of the items for the links fails (a test's broken store).
    #[cfg(test)]
    pub(crate) fail_link_reads: AtomicBool,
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
            tables: Mutex::new(BTreeMap::new()),
            graphs: Mutex::new(BTreeMap::new()),
            remotes: RemoteQueues::default(),
            links: Arc::new(AtomicBool::new(false)),
            fix_scope: AtomicBool::new(false),
            views: RemoteViews::default(),
            waits: Mutex::new(BTreeMap::new()),
            repair: Mutex::new(None),
            unsettled: Unsettled::default(),
            takes: RemoteTakes::default(),
            owed: Mutex::new(Vec::new()),
            pick: Mutex::new(None),
            #[cfg(test)]
            fail_link_reads: AtomicBool::new(false),
        }
    }

    /// Follows self-healing: with a rule (`[self_healing] enabled`, [`RepairRule::from_settings`])
    /// an exhausted self-healing item of the fix queue files its repair or tells a person, and a
    /// repair done requeues its subject; with none every queue settles as before.
    pub fn set_repair(&self, rule: Option<RepairRule>) {
        *self
            .repair
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = rule;
    }

    pub(crate) fn repair_rule(&self) -> Option<RepairRule> {
        self.repair
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// [`QueuePulls::repair_rule`] de-duplicating on the field the fix queue of `project` declares.
    fn repair_rule_of(&self, project: Option<&str>) -> Option<RepairRule> {
        let rule = self.repair_rule()?;
        let decl = project.and_then(|project| self.book.queue(project, &rule.queue));
        Some(rule.declared_by(decl.as_ref()))
    }

    /// Whether the queues of `project` live on the remote authority.
    fn is_remote(&self, project: Option<&str>) -> bool {
        project.is_some_and(|project| self.remotes.get(project).is_some())
    }

    /// Follows `queues.fix_scope`: with it on, a pull takes a placed item (or an unplaced one
    /// pushed [`UNPLACED_GRACE_MINUTES`] ago) before a younger unplaced one. Off by default.
    pub fn set_fix_scope(&self, on: bool) {
        self.fix_scope.store(on, Ordering::SeqCst);
    }

    /// Follows `queues.links`: with it on, a free lane pulls every `pulls` entry before the
    /// picker, takes the oldest item the links let go across the pulled queues, and the live
    /// fixes hold the tasks they come before. With it off the pulls are as they were.
    /// Answers whether the setting changed.
    /// Turning it off forgets the cached remote views, so turning it on again starts over.
    pub fn set_links(&self, links: bool) -> bool {
        let changed = self.links.swap(links, Ordering::SeqCst) != links;
        if changed && !links {
            self.views
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
        changed
    }

    /// The fix a hosted job was planned for, by item id (or `queue#number`); `None` clears it.
    /// With `queues.links` on, a free lane takes that item first while it is open in a queue the
    /// lane pulls and the links let it go; one that is gone (another lane took it), held or not
    /// readable leaves the pulls as they are.
    pub fn set_pick(&self, pick: Option<&str>) {
        *self
            .pick
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = pick.map(str::to_string);
    }

    fn pick_of_job(&self) -> Option<String> {
        self.pick
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The flag `queues.links` sets, for what reads the pulls without a [`QueuePulls`].
    pub fn links_flag(&self) -> Arc<AtomicBool> {
        self.links.clone()
    }

    fn links(&self) -> bool {
        self.links.load(Ordering::SeqCst)
    }

    /// The items of every queue in `queues`, which the links of a project are read over.
    fn linked_items(&self, kv: &KvRead, queues: &[QueueDecl]) -> Result<Vec<Item>> {
        #[cfg(test)]
        if self.fail_link_reads.load(Ordering::SeqCst) {
            anyhow::bail!("the queue items cannot be read");
        }
        let declared: BTreeSet<&str> = queues.iter().map(|queue| queue.name.as_str()).collect();
        Ok(read_all_items(kv)?
            .into_iter()
            .filter(|item| declared.contains(item.queue.as_str()))
            .collect())
    }

    /// Takes the items of the projects in `remotes` from their remote queues.
    pub fn with_remotes(mut self, remotes: RemoteQueues) -> QueuePulls {
        self.remotes = remotes;
        self
    }

    pub fn limits(&self) -> QueueLimits {
        *self.limits.lock().unwrap()
    }

    /// The attempts at an item of `queue` in `project`: the queue's `max_attempts`, else the
    /// setting.
    fn max_attempts(&self, project: Option<&str>, queue: &str) -> u32 {
        project
            .and_then(|project| self.book.queue(project, queue))
            .and_then(|queue| queue.max_attempts)
            .unwrap_or(self.limits().max_attempts)
    }

    /// Notes each claim in `claims` as it is written, so a claimed item's task is started for the
    /// landings from the claim's own transaction on.
    pub fn with_claims(mut self, claims: QueueClaims) -> QueuePulls {
        let mut claims = claims;
        claims.1 = self.links.clone();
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
        self.tables
            .lock()
            .unwrap()
            .insert(context.project.clone(), context.table.clone());
        self.graphs
            .lock()
            .unwrap()
            .insert(context.project.clone(), context.graph.clone());
        if priority == Priority::BeforePicker {
            match self.stopping_queue(tx, lane, &context) {
                Ok(Some(queue)) => return ExtensionPick::StopLane(exhausted_text(&queue)),
                Ok(None) => {}
                Err(error) => log::error!(
                    "queues: reading the exhausted items for {lane} of {}: {error:#}",
                    context.project
                ),
            }
        }
        match self.try_pull(tx, lane, priority, &context) {
            Ok(pick) => pick,
            Err(error) => {
                log::error!(
                    "queues: {lane} of {} takes no item: {error:#}",
                    context.project
                );
                ExtensionPick::Pass
            }
        }
    }

    /// The first queue `lane`'s kind pulls from whose `on_exhausted` is `stop` and that holds an
    /// exhausted item: while it does, a pulling lane stops at its pick.
    fn stopping_queue(
        &self,
        tx: &StateTx,
        lane: &LaneId,
        context: &PickContext,
    ) -> Result<Option<String>> {
        let queues = self.book.queues(&context.project);
        let pulled = pulled_queues(&context.table, &lane.kind);
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        let rule = self.repair_rule();
        for queue in queues.iter().filter(|queue| {
            queue.on_exhausted == ExhaustedAction::Stop && pulled.contains(&queue.name)
        }) {
            // A self-healing item the repair rule decided stops no lane.
            if read_items(&kv, &queue.name)?.iter().any(|item| {
                item.state == ItemState::Exhausted
                    && rule.as_ref().is_none_or(|rule| !rule.repairs(item))
            }) {
                return Ok(Some(queue.name.clone()));
            }
        }
        Ok(None)
    }

    /// The names of the tasks exhausted `item` of `project` holds, for its notice: none while
    /// `queues.links` is off (no fix holds a task then); else read over the graph of the pick
    /// being made, or of the project's last pick ([`held_task_names`]).
    fn held_task_names(&self, project: Option<&str>, item: &Item) -> Vec<String> {
        if !self.links() {
            return Vec::new();
        }
        let graph = project.and_then(|project| {
            pick_context()
                .filter(|context| context.project == project)
                .map(|context| context.graph)
                .or_else(|| self.graphs.lock().unwrap().get(project).cloned())
        });
        held_task_names(item, graph.as_deref())
    }

    /// What follows from `item` being exhausted in `tx` of `project`: the notice is owed, naming
    /// the tasks it holds, and for
    /// a `stop` queue every lane whose kind pulls from it is asked to stop (a running one at its
    /// job boundary) with [`StopCause::Extension`]. A self-healing item of the fix queue follows
    /// the repair rule instead ([`exhaust_in`]).
    fn exhausted(
        &self,
        tx: &mut StateTx,
        project: Option<&str>,
        item: &Item,
        now: &str,
    ) -> Result<()> {
        let rule = self.repair_rule_of(project);
        let decided = exhaust_in(
            tx,
            item,
            &self.held_task_names(project, item),
            rule.as_ref(),
            self.is_remote(project),
            now,
        )?;
        if decided {
            return Ok(());
        }
        let Some(project) = project else {
            return Ok(());
        };
        let stops = self
            .book
            .queue(project, &item.queue)
            .is_some_and(|queue| queue.on_exhausted == ExhaustedAction::Stop);
        if !stops {
            return Ok(());
        }
        let Some(table) = self.tables.lock().unwrap().get(project).cloned() else {
            // No pick ran yet, so no lane runs; each stops at its first pick instead.
            return Ok(());
        };
        let stopped = stop_lanes_in(
            tx,
            |lane| pulled_queues(&table, &lane.kind).contains(&item.queue),
            StopCause::Extension {
                text: exhausted_text(&item.queue),
            },
            now,
        )?;
        log::info!(
            "queues: item {} of {} is exhausted; {} pulling lanes of {project} stop",
            item.seq,
            item.queue,
            stopped.len()
        );
        Ok(())
    }

    fn try_pull(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        priority: Priority,
        context: &PickContext,
    ) -> Result<ExtensionPick> {
        let Some(kind) = context
            .table
            .kinds
            .iter()
            .find(|kind| kind.name == lane.kind)
        else {
            return Ok(ExtensionPick::Pass);
        };
        if kind.raw.get("pulls").is_none() {
            return Ok(ExtensionPick::Pass);
        }
        let queues = self.book.queues(&context.project);
        // With links on, a lane pulls every entry before the picker, whatever its priority.
        let linked = self.links();
        if linked && priority != Priority::BeforePicker {
            return Ok(ExtensionPick::Pass);
        }
        // Under a remote authority the take is a remote step, never awaited here.
        let remote = self.remotes.get(&context.project);
        let mut pulled = Vec::new();
        for error in &kind.pulls.errors {
            log::warn!(
                "queues: lanes/lanes.toml line {}: {}; the entry is skipped",
                error.line,
                error.value
            );
        }
        for entry in kind.pulls.values.iter().map(|entry| entry.value.clone()) {
            if !linked && entry.priority != priority {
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
            if linked || remote.is_some() {
                pulled.push((entry, queue.clone()));
                continue;
            }
            if let Some(assignment) = self.take(tx, lane, context, &entry, queue, &queues)? {
                return Ok(ExtensionPick::Assign(assignment));
            }
        }
        if let Some(store) = remote {
            return self.remote_pull(tx, lane, priority, context, &pulled, &queues, store, linked);
        }
        if linked && !pulled.is_empty() {
            return Ok(self
                .take_linked(tx, lane, context, &pulled, &queues)?
                .map_or(ExtensionPick::Pass, ExtensionPick::Assign));
        }
        Ok(ExtensionPick::Pass)
    }

    /// The time a pull ranks items at, when `queues.fix_scope` is on and the clock reads as a
    /// date; `None` ranks every item the same.
    fn rank_now(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        if !self.fix_scope.load(Ordering::SeqCst) {
            return None;
        }
        chrono::DateTime::parse_from_rfc3339(&(self.now)())
            .ok()
            .map(|at| at.with_timezone(&chrono::Utc))
    }

    /// With links on: claims for `lane` the oldest item by its push stamp across every queue of
    /// `pulled` (ties by `pulls` order, then push order) that is takeable, that the links of the
    /// project's items let go (`Pickable` in the plan over the pick's graph, built here in the
    /// lane's transaction) and that the lane may take, if there is one.
    fn take_linked(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        context: &PickContext,
        pulled: &[(PullsEntry, QueueDecl)],
        queues: &[QueueDecl],
    ) -> Result<Option<Assignment>> {
        let items = self.linked_items(&tx.as_read().kv(QUEUES_NAMESPACE), queues)?;
        let mut room = BTreeMap::new();
        let chosen = self.choose_linked(
            tx,
            lane,
            context,
            pulled,
            queues,
            &items,
            None,
            &mut room,
            &BTreeSet::new(),
        )?;
        let Some((index, item)) = chosen else {
            return Ok(None);
        };
        let (entry, queue) = &pulled[index];
        let run = bongos_work_model::new_id();
        let mut claimed_item = item;
        claimed_item.state = ItemState::Claimed;
        claimed_item.claim = Some(Claim {
            by: ClaimBy::Lane(lane.to_string()),
            run: run.clone(),
            since: (self.now)(),
        });
        self.assign(tx, lane, context, entry, queue, claimed_item, run)
            .map(Some)
    }

    /// The item [`QueuePulls::take_linked`] takes for `lane` out of `items` (the items of every
    /// declared queue, which the plan is built over), with the index of its `pulled` entry: of
    /// that entry alone with `only`. An item in `skip` is never taken. A candidate whose task a
    /// lane job, a move, an active run or a claim is on, or that another live fix comes before,
    /// is not free. `room` keeps each entry's instance room, asked once per entry.
    #[allow(clippy::too_many_arguments)]
    fn choose_linked(
        &self,
        tx: &StateTx,
        lane: &LaneId,
        context: &PickContext,
        pulled: &[(PullsEntry, QueueDecl)],
        queues: &[QueueDecl],
        items: &[Item],
        only: Option<usize>,
        room: &mut BTreeMap<usize, bool>,
        skip: &BTreeSet<String>,
    ) -> Result<Option<(usize, Item)>> {
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        // This store's claims (the claims of `items` are added by [`choose_among`]).
        let claimed = claimed_tasks(&read_all_items(&kv)?, queues);
        let lanes = read_state(&read)?;
        let lane_tasks: BTreeSet<&TaskId> = lane_tasks(&lanes);
        let move_claims = read.kv(MOVE_CLAIMS_NAMESPACE);
        let free = |task: &str| {
            let id = TaskId::new(task);
            context.graph.task(&id).is_some()
                && !matches!(move_claims.get(task), Ok(Some(_)))
                && !lane_tasks.contains(&id)
                && !claimed.contains_key(task)
                && task_active_run(task).is_none()
        };
        let has_room = |index: usize| {
            *room
                .entry(index)
                .or_insert_with(|| entry_room(tx, lane, &pulled[index]))
        };
        Ok(choose_among(
            &context.graph,
            pulled,
            queues,
            items,
            only,
            skip,
            self.rank_now(),
            self.pick_of_job().as_deref(),
            has_room,
            free,
        ))
    }

    /// A pull of `lane` under a remote authority (`store`), of the entries `pulled` (every entry
    /// with links on, else those of `priority`): the lane's take is a remote step
    /// ([`QueuePulls::remote_steps`]), never awaited in its transaction. With no take of the lane
    /// this asks for one, read from the transaction, and the lane waits on it before the picker
    /// (goes on after it); once it landed, the lane's next pull assigns the item taken while the
    /// lane may still take it, in its own transaction, or goes on when nothing was taken. One
    /// take at a time per lane; an item taken is the lane's alone (the remote's holder).
    #[allow(clippy::too_many_arguments)]
    fn remote_pull(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        priority: Priority,
        context: &PickContext,
        pulled: &[(PullsEntry, QueueDecl)],
        queues: &[QueueDecl],
        store: Arc<RemoteQueueStore>,
        linked: bool,
    ) -> Result<ExtensionPick> {
        let key = (context.project.clone(), lane.clone());
        let landed = {
            let mut takes = locked(&self.takes);
            match takes.get(&key) {
                None => None,
                Some(take) => match &take.step {
                    TakeStep::Asked(_) | TakeStep::Pending => return Ok(waiting(take.priority)),
                    TakeStep::Landed(Some(taken)) => Some(taken.clone()),
                    // A take of the other priority found nothing: this one may still take.
                    TakeStep::Landed(None) if take.priority != priority => {
                        takes.remove(&key);
                        None
                    }
                    TakeStep::Landed(None) => return Ok(ExtensionPick::Pass),
                },
            }
        };
        if let Some(taken) = landed {
            if !self.still_free(tx, lane, context, queues, &taken)? {
                log::info!(
                    "queues: {lane} of {} may no longer take item {} of {}; it goes back",
                    context.project,
                    taken.item.seq,
                    taken.queue.name
                );
                return Ok(ExtensionPick::Pass);
            }
            return self
                .assign(
                    tx,
                    lane,
                    context,
                    &taken.entry,
                    &taken.queue,
                    taken.item.clone(),
                    taken.run.clone(),
                )
                .map(ExtensionPick::Assign);
        }
        if pulled.is_empty() {
            return Ok(ExtensionPick::Pass);
        }
        let Some(ask) = self.take_ask(tx, lane, context, pulled, queues, store, linked)? else {
            return Ok(ExtensionPick::Pass);
        };
        locked(&self.takes).insert(
            key,
            LaneTake {
                priority,
                step: TakeStep::Asked(Box::new(ask)),
            },
        );
        Ok(waiting(priority))
    }

    /// Whether `lane` may still take `taken` in `tx`, as a pull would have let it: no refused
    /// start on its copy, room for its workflow, and its task (if any) free of lane jobs, moves,
    /// claims, active runs and, with links on, of the holds of another fix in the cache.
    fn still_free(
        &self,
        tx: &StateTx,
        lane: &LaneId,
        context: &PickContext,
        queues: &[QueueDecl],
        taken: &Taken,
    ) -> Result<bool> {
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        let all = read_all_items(&kv)?;
        if all
            .iter()
            .any(|item| item.id == taken.item.id && item.refused.is_some())
        {
            return Ok(false);
        }
        if !entry_room(tx, lane, &(taken.entry.clone(), taken.queue.clone())) {
            return Ok(false);
        }
        let Some(task) = taken.item.task(&taken.queue) else {
            return Ok(true);
        };
        let id = TaskId::new(task);
        let lanes = read_state(&read)?;
        let held_by_another = self.links() && {
            let cached: Vec<Item> = self
                .cached_items(&context.project)
                .into_values()
                .flatten()
                .collect();
            queue_plan(&context.graph, &cached)
                .holds
                .get(task)
                .is_some_and(|holds| holds.iter().any(|hold| hold.item != taken.item.id))
        };
        Ok(context.graph.task(&id).is_some()
            && !held_by_another
            && !matches!(read.kv(MOVE_CLAIMS_NAMESPACE).get(task), Ok(Some(_)))
            && !lane_tasks(&lanes).contains(&id)
            && !claimed_tasks(&all, queues).contains_key(task)
            && task_active_run(task).is_none())
    }

    /// What the remote take of `lane` needs from its transaction `tx`: the entries of `pulled`
    /// in the order they are tried, what the lane may take, and with links on the cache to plan
    /// over. `None` when nothing can be taken now: no entry has room, or with links on a queue's
    /// first refresh has not landed.
    #[allow(clippy::too_many_arguments)]
    fn take_ask(
        &self,
        tx: &StateTx,
        lane: &LaneId,
        context: &PickContext,
        pulled: &[(PullsEntry, QueueDecl)],
        queues: &[QueueDecl],
        store: Arc<RemoteQueueStore>,
        linked: bool,
    ) -> Result<Option<TakeAsk>> {
        let project = &context.project;
        // Until each queue's first refresh landed the cache may lack a live fix whose `before`
        // link holds an item of a pulled queue, so nothing is taken ([`QueuePulls::remote_holds`]).
        if linked && !self.all_refreshed(project, queues) {
            return Ok(None);
        }
        let read = tx.as_read();
        let kv = read.kv(QUEUES_NAMESPACE);
        // A refused start stays on this engine's copy of the item ([`RemoteQueueStore::settle`]).
        let refused: BTreeSet<String> = if linked {
            self.linked_items(&kv, queues)?
        } else {
            read_all_items(&kv)?
        }
        .into_iter()
        .filter(|item| item.refused.is_some())
        .map(|item| item.id)
        .collect();
        let room: BTreeMap<usize, bool> = (0..pulled.len())
            .map(|index| (index, entry_room(tx, lane, &pulled[index])))
            .collect();
        let lanes = read_state(&read)?;
        let move_claims = read.kv(MOVE_CLAIMS_NAMESPACE);
        let mut blocked: BTreeSet<String> = claimed_tasks(&read_all_items(&kv)?, queues)
            .into_keys()
            .collect();
        blocked.extend(lane_tasks(&lanes).into_iter().map(|task| task.0.clone()));
        // The moves and active runs of the tasks outside the walk are checked when the item lands.
        blocked.extend(
            context
                .graph
                .walk()
                .map(|task| task.id.0.as_str())
                .filter(|task| {
                    matches!(move_claims.get(task), Ok(Some(_))) || task_active_run(task).is_some()
                })
                .map(str::to_string),
        );
        let free = TakeFree {
            graph: context.graph.clone(),
            blocked,
            room,
        };
        if !linked {
            let order: Vec<usize> = (0..pulled.len())
                .filter(|index| free.room.get(index) == Some(&true))
                .collect();
            if order.is_empty() {
                return Ok(None);
            }
            return Ok(Some(TakeAsk {
                lane: lane.clone(),
                store,
                pulled: pulled.to_vec(),
                order,
                free,
                refused,
                linked: None,
            }));
        }
        let cached = self.cached_items(project);
        let order = self.linked_order(context, pulled, &cached, &refused);
        Ok(Some(TakeAsk {
            lane: lane.clone(),
            store,
            pulled: pulled.to_vec(),
            order,
            free,
            refused,
            linked: Some(LinkedAsk {
                queues: queues.to_vec(),
                rank_at: self.rank_now(),
                pick: self.pick_of_job(),
            }),
        }))
    }

    /// The order the pulled queues of a linked remote take are tried in: the queue holding the
    /// fix a hosted job was planned for first, then the one whose oldest pickable item in the
    /// cache is oldest, then `pulls` order.
    fn linked_order(
        &self,
        context: &PickContext,
        pulled: &[(PullsEntry, QueueDecl)],
        cached: &BTreeMap<String, Vec<Item>>,
        refused: &BTreeSet<String>,
    ) -> Vec<usize> {
        let all_cached: Vec<Item> = cached.values().flatten().cloned().collect();
        let cached_plan = queue_plan(&context.graph, &all_cached);
        let rank_at = self.rank_now();
        let oldest = |index: usize| {
            cached
                .get(&pulled[index].1.name)
                .and_then(|items| {
                    items
                        .iter()
                        .filter(|item| {
                            item.is_takeable()
                                && !refused.contains(&item.id)
                                && cached_plan.items.get(&item.id) == Some(&ItemStanding::Pickable)
                        })
                        .map(|item| (rank_tier(item, rank_at), item.pushed.at.clone()))
                        .min()
                })
                .map_or((true, 0, String::new()), |(tier, at)| (false, tier, at))
        };
        // The queue holding the fix a hosted job was planned for goes first.
        let pick = self.pick_of_job();
        let holds_pick = |index: usize| {
            pick.as_deref().is_some_and(|pick| {
                cached.get(&pulled[index].1.name).is_some_and(|items| {
                    items.iter().any(|item| {
                        is_planned_fix(item, pick)
                            && item.is_takeable()
                            && !refused.contains(&item.id)
                            && cached_plan.items.get(&item.id) == Some(&ItemStanding::Pickable)
                    })
                })
            })
        };
        let mut order: Vec<usize> = (0..pulled.len()).collect();
        order.sort_by_cached_key(|&index| (!holds_pick(index), oldest(index), index));
        order
    }

    /// Whether each queue of `queues` of `project` had its first refresh land.
    fn all_refreshed(&self, project: &str, queues: &[QueueDecl]) -> bool {
        let views = self
            .views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cached = views.get(project);
        queues.iter().all(|queue| {
            cached
                .and_then(|cached| cached.get(&queue.name))
                .is_some_and(|cached| cached.refreshed)
        })
    }

    /// The items of each remote queue of `project` as the cache has them, by queue.
    fn cached_items(&self, project: &str) -> BTreeMap<String, Vec<Item>> {
        cached_in(&self.views, project)
    }

    /// The holds of the links of `project`'s remote queues `queues`, planned over the cache:
    /// [`Holds::NotReady`] until each queue's first refresh landed.
    fn remote_holds(&self, project: &str, queues: &[QueueDecl], graph: &PickGraph) -> Holds {
        let mut items = Vec::new();
        {
            let views = self
                .views
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let cached = views.get(project);
            for queue in queues {
                match cached.and_then(|cached| cached.get(&queue.name)) {
                    Some(cached) if cached.refreshed => {
                        if let Some(view) = &cached.view {
                            items.extend(view.items.iter().cloned());
                        }
                    }
                    _ => return Holds::NotReady(NOT_READ_YET.to_string()),
                }
            }
        }
        self.plan_holds(project, graph, &items)
    }

    /// Plans the links of `items` over `graph`, keeps what each waiting fix waits for for the dry
    /// run, and gives the holds.
    pub(crate) fn plan_holds(&self, project: &str, graph: &PickGraph, items: &[Item]) -> Holds {
        let plan = queue_plan(graph, items);
        let waits = items
            .iter()
            .filter_map(|item| match plan.items.get(&item.id) {
                Some(ItemStanding::Waits(waits)) => Some(waiting_text(item, waits)),
                _ => None,
            })
            .collect();
        self.waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(project.to_string(), waits);
        Holds::Ready(fix_holds(&plan))
    }

    /// The dry run's line for each open fix of `project` that its links keep waiting, as the last
    /// pick planned them; none while the links are off.
    fn waiting_lines(&self, project: &str) -> Vec<String> {
        if !self.links() {
            return Vec::new();
        }
        self.waits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    /// The dry run's lines for each remote queue of `project` whose last refresh failed.
    fn refresh_lines(&self, project: &str) -> Vec<String> {
        if !self.links() {
            return Vec::new();
        }
        let Some(store) = self.remotes.get(project) else {
            return Vec::new();
        };
        let now = store.now_seconds();
        let views = self
            .views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(queues) = views.get(project) else {
            return Vec::new();
        };
        queues
            .iter()
            .filter_map(|(queue, cached)| {
                let error = cached.failed.as_ref()?;
                Some(match &cached.view {
                    Some(view) => format!(
                        "queue {queue}: queue fixes could not be read: {error} (the view read {}s ago still applies)",
                        now.saturating_sub(view.at)
                    ),
                    None => format!("queue {queue}: queue fixes could not be read: {error}"),
                })
            })
            .collect()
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
        // Under a remote authority the take is a remote step ([`QueuePulls::remote_pull`]).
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
        let lane_tasks: BTreeSet<&TaskId> = lane_tasks(&lanes);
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
        let run = bongos_work_model::new_id();
        let Some(item) = oldest_takeable(&items, &mut eligible) else {
            return Ok(None);
        };
        let mut claimed_item = item.clone();
        claimed_item.state = ItemState::Claimed;
        claimed_item.claim = Some(Claim {
            by: ClaimBy::Lane(lane.to_string()),
            run: run.clone(),
            since: (self.now)(),
        });
        self.assign(tx, lane, context, entry, queue, claimed_item, run)
            .map(Some)
    }

    /// The assignment of `claimed_item` (claimed for `lane` with run `run`) by `entry`, with the
    /// claim written in `tx` and noted.
    fn assign(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        context: &PickContext,
        entry: &PullsEntry,
        queue: &QueueDecl,
        claimed_item: Item,
        run: String,
    ) -> Result<Assignment> {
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
            exemptions: Vec::new(),
            work_ahead: None,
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
        Ok(assignment)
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
                JobChange::Lifecycle(Lifecycle::Ended(EndState::Failed)) => Some(
                    LaneAfterJob::CloseRun("closed by its queue: an attempt failed".to_string()),
                ),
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
                let project = transaction_project();
                if !self.is_remote(project.as_deref()) {
                    requeue_subject_in(tx, &item, self.repair_rule().as_ref())?;
                }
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
                        let project = transaction_project();
                        let max_attempts = self.max_attempts(project.as_deref(), &item.queue);
                        let facts = run_attempt_facts(&job.run_id);
                        let (kind, bound) = attempt_kind_of(
                            self.repair_rule().as_ref(),
                            &item,
                            self.is_remote(project.as_deref()),
                            facts.as_ref(),
                            None,
                        );
                        count_end(
                            &mut item,
                            &job.run_id,
                            reason,
                            kind,
                            self.limits(),
                            max_attempts,
                            bound,
                            ended_by,
                            now.clone(),
                        );
                        if item.state == ItemState::Exhausted {
                            self.exhausted(tx, project.as_deref(), &item, &now)?;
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
        self.owe_settle(transaction_project().as_deref(), &item);
        log::info!(
            "queues: item {} of {} is {:?} after run {short} ({change:?})",
            item.seq,
            item.queue,
            item.state
        );
        Ok(after)
    }

    /// Under a remote authority, settles on the remote the item whose copy `item` this engine has
    /// just settled ([`RemoteQueueStore::settle`]), awaited on the calling thread. A remote that
    /// cannot be written is logged: the copy is settled all the same. Called after the
    /// transaction by a reconcile and a cancel; a job's change owes its settle to the pass's
    /// remote steps instead ([`QueuePulls::owe_settle`]).
    fn settle_remote(&self, project: Option<&str>, item: &Item) {
        let Some(store) = project.and_then(|project| self.remotes.get(project)) else {
            return;
        };
        let project = project.unwrap_or_default();
        let settled = futures::executor::block_on(store.settle(item));
        settled_on_remote(&self.unsettled, project, item, settled);
    }

    /// Under a remote authority, owes the settle on the remote of the item whose copy `item` a
    /// job's change just settled in the lanes' transaction: the pass's remote steps settle it
    /// ([`QueuePulls::remote_steps`]), so the transaction never waits on the remote.
    fn owe_settle(&self, project: Option<&str>, item: &Item) {
        let Some(project) = project.filter(|project| self.remotes.get(project).is_some()) else {
            return;
        };
        locked(&self.owed).push((project.to_string(), item.clone()));
    }

    /// Settles again on the remote each exhausted item of `project` whose swap failed after the
    /// local write and that is still exhausted in the store `writer` writes, so the remote
    /// decides its repair (or its needs-you item) as the first swap would have. An item that
    /// changed meanwhile is forgotten. Each settle runs on `cx`'s foreground executor, not
    /// awaited here.
    pub fn resettle_unsettled(&self, project: &str, writer: &StateWriter, cx: &App) {
        let owed: Vec<Item> = locked(&self.unsettled)
            .get(project)
            .map(|items| items.values().cloned().collect())
            .unwrap_or_default();
        if owed.is_empty() {
            return;
        }
        let Some(store) = self.remotes.get(project) else {
            return;
        };
        let current = match writer.read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE))) {
            Ok(items) => items,
            Err(error) => {
                log::error!("queues: reading the items of {project} to settle again: {error:#}");
                return;
            }
        };
        for item in owed {
            match current
                .iter()
                .find(|now| now.id == item.id && now.state == ItemState::Exhausted)
            {
                Some(now) => {
                    settle_later(&store, &self.unsettled, project, now.clone(), cx).detach()
                }
                None => forget_unsettled(&self.unsettled, project, &item.id),
            }
        }
    }
}

/// What [`QueuePulls::reconcile_claims`] did, by item sequence number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Reopened with no attempt: the run never started, a person cancelled it, or (under retries)
    /// its environment ended it.
    pub reopened: Vec<u64>,
    /// The run failed: its attempt was counted (and the run closed first when it was not), or the
    /// end exhausted the item without one (an environment bound or a diagnosis, under retries).
    pub counted: Vec<u64>,
    /// The run succeeded.
    pub done: Vec<u64>,
    /// The run is live, halted or waits on a person, or could not be closed: the claim stays.
    pub kept: Vec<u64>,
}

/// How a claim is settled at a reconcile.
enum ClaimEnd {
    Reopen,
    Done,
    /// The run's failure, and what the engine tells of the attempt.
    Failed(String, Option<AttemptFacts>),
    Keep,
}

impl QueuePulls {
    /// Settles, before the first pick of a writer, every claimed item of `project` (the store
    /// `writer` writes) whose run ended while nothing watched it, reading the run records of
    /// `engine` only: a run with no record never started (the crash fell between the pick and the
    /// start), so the item reopens with no attempt; a run that succeeded makes it done; a failed
    /// run is closed first with the engine's cancel, and then, as a cancelled run that had failed,
    /// counts one attempt with its failure, reopening or exhausting the item; a cancelled run that
    /// had not failed reopens it with no attempt; a live, halted or waiting run (an interrupted
    /// one too) keeps its claim. The item changes are one transaction, and an item settled
    /// meanwhile (the cancel's own change reached a lane) is left as it is, so an attempt counts
    /// once. With nothing to settle it writes nothing.
    pub fn reconcile_claims(
        &self,
        project: &str,
        writer: &StateWriter,
        engine: &dyn JobEngine,
        cx: &mut App,
    ) -> Result<Reconciled> {
        let (claimed, marked) = writer.read(|read| {
            let kv = read.kv(QUEUES_NAMESPACE);
            // A heal's claim has no run record: the heal's own end settles it.
            let claimed: Vec<Item> = read_all_items(&kv)?
                .into_iter()
                .filter(Item::is_claimed)
                .filter(|item| !is_heal_claim(item))
                .collect();
            Ok((claimed, kv.get(RECONCILE_KEY)?.is_some()))
        })?;
        let mut ends = Vec::new();
        for item in &claimed {
            let Some(claim) = &item.claim else {
                continue;
            };
            let run = claim.run.clone();
            let end = self.claim_end(item, &run, engine, cx);
            ends.push((item.id.clone(), run, end));
        }
        let mut reconciled = Reconciled::default();
        let writes = marked
            || ends
                .iter()
                .any(|(_, _, end)| !matches!(end, ClaimEnd::Keep));
        if !writes {
            reconciled.kept = claimed.iter().map(|item| item.seq).collect();
            return Ok(reconciled);
        }
        let now = (self.now)();
        let mut settled = Vec::new();
        writer.transact(|tx| {
            settled.clear();
            let items = read_all_items(&tx.as_read().kv(QUEUES_NAMESPACE))?;
            for (id, run, end) in &ends {
                let Some(mut item) = items
                    .iter()
                    .find(|item| {
                        &item.id == id
                            && item.is_claimed()
                            && item.claim.as_ref().is_some_and(|claim| &claim.run == run)
                    })
                    .cloned()
                else {
                    continue;
                };
                let short = short_run(run);
                match end {
                    ClaimEnd::Keep => {
                        reconciled.kept.push(item.seq);
                        continue;
                    }
                    ClaimEnd::Reopen => {
                        item.state = ItemState::Open;
                        item.claim = None;
                        reconciled.reopened.push(item.seq);
                    }
                    ClaimEnd::Done => {
                        item.state = ItemState::Done;
                        item.claim = None;
                        item.ended = Some(Ended {
                            by: "queues".to_string(),
                            at: now.clone(),
                            why: format!("run {short} succeeded"),
                        });
                        if !self.is_remote(Some(project)) {
                            requeue_subject_in(tx, &item, self.repair_rule().as_ref())?;
                        }
                        reconciled.done.push(item.seq);
                    }
                    ClaimEnd::Failed(reason, facts) => {
                        let max_attempts = self.max_attempts(Some(project), &item.queue);
                        let (kind, bound) = attempt_kind_of(
                            self.repair_rule().as_ref(),
                            &item,
                            self.is_remote(Some(project)),
                            facts.as_ref(),
                            None,
                        );
                        let counts = kind == AttemptKind::Verdict;
                        count_end(
                            &mut item,
                            run,
                            reason.clone(),
                            kind,
                            self.limits(),
                            max_attempts,
                            bound,
                            "queues".to_string(),
                            now.clone(),
                        );
                        if item.state == ItemState::Exhausted {
                            self.exhausted(tx, Some(project), &item, &now)?;
                        }
                        if counts || item.state == ItemState::Exhausted {
                            reconciled.counted.push(item.seq);
                        } else {
                            reconciled.reopened.push(item.seq);
                        }
                    }
                }
                put_item(tx, &item)?;
                log::info!(
                    "queues: reconciled item {} of {} of {project} after run {short}: {:?}",
                    item.seq,
                    item.queue,
                    item.state
                );
                settled.push(item);
            }
            if marked {
                tx.kv(QUEUES_NAMESPACE).delete(RECONCILE_KEY)?;
            }
            Ok(())
        })?;
        // Under a remote authority each item settled here is settled on the remote too, so an
        // item whose run ended while nothing watched it is not held there for good.
        for item in &settled {
            self.settle_remote(Some(project), item);
        }
        Ok(reconciled)
    }

    /// Settles the item a lane claimed for run `run` that a person cancelled while no lane held
    /// the run (so no job end settles it, and only the next writer start's reconcile would):
    /// `failure` is the failure the run's last end recorded, which counts an attempt and reopens
    /// or exhausts the item; with none the item reopens with no attempt. The engine's cancel
    /// takes no note, so none is attached to the person's cancel. The item settled, `None` when
    /// no item is claimed by a lane for that run (settled already).
    pub fn settle_cancelled_unheld(
        &self,
        project: &str,
        writer: &StateWriter,
        run: &str,
        failure: Option<String>,
    ) -> Result<Option<Item>> {
        let now = (self.now)();
        let end = TriggerRunEnd::Cancelled {
            failure,
            facts: None,
        };
        let rule = self.repair_rule_of(Some(project));
        let repair = Repair {
            rule: rule.as_ref(),
            remote: self.is_remote(Some(project)),
        };
        let settled = writer.transact(|tx| {
            settle_unheld_lane_claim(
                tx,
                run,
                &end,
                self.limits(),
                |queue| self.max_attempts(Some(project), queue),
                &now,
                |item| self.held_task_names(Some(project), item),
                repair,
            )
        })?;
        if let Some(item) = &settled {
            self.settle_remote(Some(project), item);
        }
        Ok(settled)
    }

    /// How the claim of `item` on `run` settles, from the run's record; a failed run is closed
    /// here first.
    fn claim_end(&self, item: &Item, run: &str, engine: &dyn JobEngine, cx: &mut App) -> ClaimEnd {
        if !engine.has_record(run, cx) {
            return ClaimEnd::Reopen;
        }
        match engine.run_status(run) {
            Some(RunStatus::Succeeded) => ClaimEnd::Done,
            Some(RunStatus::Cancelled) => match engine.run_failure(run) {
                Some(reason) => ClaimEnd::Failed(reason, engine.run_attempt_facts(run)),
                None => ClaimEnd::Reopen,
            },
            Some(RunStatus::Failed) => {
                // The engine's cancel takes no note, so the note is only logged.
                let note = format!(
                    "closed by queue {}: attempt {} failed",
                    item.queue,
                    item.attempts + 1
                );
                log::info!("queues: cancelling run {run}: {note}");
                match engine.cancel_run(run, cx) {
                    Ok(()) => ClaimEnd::Failed(
                        engine
                            .run_failure(run)
                            .unwrap_or_else(|| "failed".to_string()),
                        engine.run_attempt_facts(run),
                    ),
                    Err(error) => {
                        log::error!(
                            "queues: cancelling run {run} ({note}): {error}; the claim stays until a later reconcile"
                        );
                        ClaimEnd::Keep
                    }
                }
            }
            // A record the engine did not load is never taken for ended on doubt.
            Some(_) | None => ClaimEnd::Keep,
        }
    }
}

/// Whether `item` is the fix a hosted job was planned for: `pick` is its id, or its name
/// (`queue#number`).
fn is_planned_fix(item: &Item, pick: &str) -> bool {
    item.id == pick || bongos_pools_model::links::item_name(item) == pick
}

impl PickExtension for QueuePulls {
    fn set_planned_pick(&self, pick: Option<&str>) {
        self.set_pick(pick);
    }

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

    fn fix_waits(&self, project: &str) -> Vec<String> {
        self.waiting_lines(project)
    }

    /// The queue jobs the lanes run, the items free lanes would pull, and each queue's open,
    /// refused and exhausted items, as the claims mirror last read them, of `project` only.
    fn explain(&self, project: &str, state: &LanesState, table: &LaneTable) -> Vec<String> {
        let mut lines = match &self.claims {
            Some(claims) => claims.lines(project, state, table),
            None => Vec::new(),
        };
        lines.extend(self.waiting_lines(project));
        lines.extend(self.refresh_lines(project));
        lines
    }

    /// With links on, every task a live fix of `project`'s declared queues comes before (open,
    /// claimed or exhausted, until it is done or closed). A local queue's items are read from the
    /// store in `read`: it is always ready, and a read that fails holds nothing and is logged.
    /// Under a remote authority the items are the cache's ([`QueuePulls::refresh`]): not ready
    /// until each queue's first refresh landed. With links off nothing is held.
    fn holds(&self, read: &StateRead, project: &str, graph: &PickGraph) -> Holds {
        if !self.links() {
            return Holds::default();
        }
        // Until the verified commit's queues are in the book, a pick could run the picker past a
        // fix pushed before the lanes started, or start a task a fix holds.
        if !self.book.is_set(project) {
            return Holds::NotReady(QUEUES_NOT_BOOKED.to_string());
        }
        let queues = self.book.queues(project);
        if queues.is_empty() {
            return Holds::default();
        }
        if self.remotes.get(project).is_some() {
            return self.remote_holds(project, &queues, graph);
        }
        match self.linked_items(&read.kv(QUEUES_NAMESPACE), &queues) {
            Ok(items) => self.plan_holds(project, graph, &items),
            Err(error) => {
                log::error!("queues: reading the items of {project} for their links: {error:#}");
                Holds::default()
            }
        }
    }

    /// With links on and `project` under a remote authority, reads each declared queue of it
    /// fresh ([`RemoteQueueStore::view`]) into the cache [`QueuePulls::holds`] plans over: a read
    /// replaces the cached view when its record is newer. A read that fails keeps the cached view
    /// (holds continue), is logged and shown by the dry run. Resolves `true` when the cache
    /// changed: a queue's first refresh landed (a success or a failure) or a newer record was
    /// kept. The cache is never locked across a read, so refreshes may run side by side.
    fn refresh(&self, project: &str, cx: &App) -> Task<bool> {
        if !self.links() {
            return Task::ready(false);
        }
        let Some(store) = self.remotes.get(project) else {
            return Task::ready(false);
        };
        let queues: Vec<String> = self
            .book
            .queues(project)
            .iter()
            .map(|queue| queue.name.clone())
            .collect();
        if queues.is_empty() {
            return Task::ready(false);
        }
        let views = self.views.clone();
        let links = self.links.clone();
        let project = project.to_string();
        cx.foreground_executor().spawn(async move {
            let reads =
                futures::future::join_all(queues.iter().map(|queue| store.view(queue))).await;
            let mut views = views
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Links turned off while the reads ran: the cache was forgotten, keep it so.
            if !links.load(Ordering::SeqCst) {
                return false;
            }
            let cached = views.entry(project.clone()).or_default();
            let mut changed = false;
            for (queue, read) in queues.iter().zip(reads) {
                let cached = cached.entry(queue.clone()).or_default();
                changed |= !cached.refreshed;
                cached.refreshed = true;
                match read {
                    Ok(view) => {
                        cached.failed = None;
                        let at = match view.provenance {
                            Provenance::Remote { at } => at,
                            _ => store.now_seconds(),
                        };
                        let items = view.items.into_iter().map(|item| item.item).collect();
                        changed |= cached.offer(view.sequence, items, at);
                    }
                    Err(error) => {
                        log::error!(
                            "queues: reading queue {queue} of {project} for its links: {error:#}"
                        );
                        cached.failed = Some(format!("{error:#}"));
                    }
                }
            }
            changed
        })
    }

    /// A pass that does not follow up a landed take forgets the takes that found nothing, so
    /// each free lane takes again; a follow-up keeps them, so a lane whose take found nothing
    /// goes on to the picker instead of asking the remote again.
    fn pass_starts(&self, project: &str, follow_up: bool) {
        if !follow_up {
            forget_empty_takes(&self.takes, project);
        }
    }

    /// Under a remote authority, the remote steps the pass's lanes and job changes of `project`
    /// asked for: each take asked for starts ([`run_take`]), and lands for its lane's next pull;
    /// each landed item a lane did not assign in the pass (`read` has no claimed copy of it) is
    /// given back, open with no holder; each settle a job's change owes is done. A take resolves
    /// `true` when its lane waits on it or it took an item, a settle or a give-back when it wrote
    /// the remote (an item may be takeable again).
    fn remote_steps(&self, read: &StateRead, project: &str, cx: &App) -> Vec<Task<bool>> {
        let Some(store) = self.remotes.get(project) else {
            return Vec::new();
        };
        let mut asks = Vec::new();
        let mut give_back = Vec::new();
        {
            let mut takes = locked(&self.takes);
            let keys: Vec<(String, LaneId)> = takes
                .keys()
                .filter(|(of, _)| of == project)
                .cloned()
                .collect();
            for key in keys {
                let Some(take) = takes.get_mut(&key) else {
                    continue;
                };
                match &mut take.step {
                    TakeStep::Pending | TakeStep::Landed(None) => {}
                    TakeStep::Asked(_) => {
                        let TakeStep::Asked(ask) =
                            std::mem::replace(&mut take.step, TakeStep::Pending)
                        else {
                            continue;
                        };
                        asks.push((key, take.priority, ask));
                    }
                    TakeStep::Landed(Some(taken)) => {
                        if !assigned_in(read, taken) {
                            give_back.push(taken.item.clone());
                        }
                        takes.remove(&key);
                    }
                }
            }
        }
        let mut steps = Vec::new();
        let mut settles = Vec::new();
        for (key, priority, ask) in asks {
            let takes = self.takes.clone();
            let views = self.views.clone();
            steps.push(cx.foreground_executor().spawn(async move {
                let taken = run_take(*ask, &views, &key.0).await;
                let wake = taken.is_some() || priority == Priority::BeforePicker;
                locked(&takes).insert(
                    key,
                    LaneTake {
                        priority,
                        step: TakeStep::Landed(taken),
                    },
                );
                wake
            }));
        }
        for item in give_back {
            let open = Item {
                state: ItemState::Open,
                claim: None,
                ..item
            };
            log::info!(
                "queues: item {} of {} of {project} goes back on the remote",
                open.seq,
                open.queue
            );
            settles.push(settle_later(&store, &self.unsettled, project, open, cx));
        }
        let owed: Vec<Item> = {
            let mut owed = locked(&self.owed);
            let (mine, others) = std::mem::take(&mut *owed)
                .into_iter()
                .partition(|(of, _)| of == project);
            *owed = others;
            mine.into_iter().map(|(_, item)| item).collect()
        };
        for item in owed {
            settles.push(settle_later(&store, &self.unsettled, project, item, cx));
        }
        // A settle that wrote the remote may have made an item takeable again, so a lane whose
        // take found nothing takes again.
        for settle in settles {
            let takes = self.takes.clone();
            let project = project.to_string();
            steps.push(cx.foreground_executor().spawn(async move {
                let wrote = settle.await;
                if wrote {
                    forget_empty_takes(&takes, &project);
                }
                wrote
            }));
        }
        steps
    }
}

/// What a lane waits on while its take from a remote queue is in flight.
const TAKING_TEXT: &str = "taking a queue item";

/// What a pull answers while its lane's take of `priority` is in flight: a lane waits on a take
/// before the picker and goes on to the picker after it.
fn waiting(priority: Priority) -> ExtensionPick {
    match priority {
        Priority::BeforePicker => ExtensionPick::Wait(TAKING_TEXT.to_string()),
        _ => ExtensionPick::Pass,
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The tasks the lanes of `lanes` have jobs on.
fn lane_tasks(lanes: &LanesState) -> BTreeSet<&TaskId> {
    lanes
        .lanes
        .values()
        .filter_map(|lane| match &lane.job.as_ref()?.subject {
            RunSubject::Task(task) => Some(task),
            RunSubject::Other(_) => None,
        })
        .collect()
}

/// Whether `entry`'s workflow has room for one more instance in `tx`.
fn entry_room(tx: &StateTx, lane: &LaneId, (entry, queue): &(PullsEntry, QueueDecl)) -> bool {
    match instance_room(tx, &entry.workflow) {
        Ok(()) => true,
        Err(reason) => {
            log::debug!(
                "queues: {lane} takes nothing from {}: {reason:?}",
                queue.name
            );
            false
        }
    }
}

/// The item a linked pull takes out of `items` (the items of every declared queue, which the
/// plan over `graph` is built over), with the index of its `pulled` entry: of that entry alone
/// with `only`. The oldest takeable item the links let go (`Pickable`) by its push stamp across
/// the entries (ties by `pulls` order, then push order; with `rank_at`, placed items first; the
/// planned fix `pick` first of all) whose entry `has_room` and that is free: no task, or a task
/// `free` lets go that no other live fix holds and no item of `items` claims. An item in `skip`
/// is never taken.
#[allow(clippy::too_many_arguments)]
fn choose_among(
    graph: &PickGraph,
    pulled: &[(PullsEntry, QueueDecl)],
    queues: &[QueueDecl],
    items: &[Item],
    only: Option<usize>,
    skip: &BTreeSet<String>,
    rank_at: Option<chrono::DateTime<chrono::Utc>>,
    pick: Option<&str>,
    mut has_room: impl FnMut(usize) -> bool,
    free: impl Fn(&str) -> bool,
) -> Option<(usize, Item)> {
    let plan = queue_plan(graph, items);
    let mut candidates: Vec<(u8, &str, usize, u64, &Item)> = Vec::new();
    for (index, (_, queue)) in pulled.iter().enumerate() {
        if only.is_some_and(|only| only != index) {
            continue;
        }
        for item in items.iter().filter(|item| item.queue == queue.name) {
            if item.is_takeable()
                && !skip.contains(&item.id)
                && plan.items.get(&item.id) == Some(&ItemStanding::Pickable)
            {
                candidates.push((
                    rank_tier(item, rank_at),
                    item.pushed.at.as_str(),
                    index,
                    item.seq,
                    item,
                ));
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    // RFC 3339 stamps of one clock order as text.
    // With `queues.fix_scope` on, a placed item (or an unplaced one past the grace) comes
    // before a younger unplaced one; the tier is 0 for every item otherwise.
    candidates.sort_by(|a, b| (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3)));
    // The fix a hosted job was planned for is tried first, still subject to every check below.
    if let Some(pick) = pick
        && let Some(at) = candidates
            .iter()
            .position(|candidate| is_planned_fix(candidate.4, pick))
    {
        let planned = candidates.remove(at);
        candidates.insert(0, planned);
    }
    // Under a remote authority the claims of the record read.
    let claimed = claimed_tasks(items, queues);
    for (_, _, index, _, item) in candidates {
        if !has_room(index) {
            continue;
        }
        let (_, queue) = &pulled[index];
        let free = match item.task(queue) {
            None => true,
            Some(task) => {
                let held_by_another = plan
                    .holds
                    .get(task)
                    .is_some_and(|holds| holds.iter().any(|hold| hold.item != item.id));
                !held_by_another && !claimed.contains_key(task) && free(task)
            }
        };
        if free {
            return Some((index, item.clone()));
        }
    }
    None
}

/// The exhausted items whose swap on the remote failed after the local write, by project and
/// item id ([`QueuePulls::resettle_unsettled`]).
type Unsettled = Arc<Mutex<BTreeMap<String, BTreeMap<String, Item>>>>;

/// The remote takes of the lanes, by project and lane.
type RemoteTakes = Arc<Mutex<BTreeMap<(String, LaneId), LaneTake>>>;

/// One lane's take from its project's remote queues, from the pull that asked for it to the pass
/// after it landed.
struct LaneTake {
    /// The priority of the pull that asked for it.
    priority: Priority,
    step: TakeStep,
}

enum TakeStep {
    /// Asked for by a pull; the pass's remote steps start it.
    Asked(Box<TakeAsk>),
    /// In flight.
    Pending,
    /// Landed with the item taken for the lane, which its next pull assigns; `None` when
    /// nothing was taken, kept until a pass that is no follow-up of a take.
    Landed(Option<Taken>),
}

/// An item a remote take took for a lane.
#[derive(Clone)]
struct Taken {
    entry: PullsEntry,
    queue: QueueDecl,
    item: Item,
    run: String,
}

/// What a lane's remote take needs, read from the lane's transaction when its pull asked for it.
struct TakeAsk {
    lane: LaneId,
    store: Arc<RemoteQueueStore>,
    pulled: Vec<(PullsEntry, QueueDecl)>,
    /// The indexes of `pulled` in the order they are tried.
    order: Vec<usize>,
    free: TakeFree,
    /// The items whose copy here has a refused start.
    refused: BTreeSet<String>,
    /// With links on, what the plan is made over.
    linked: Option<LinkedAsk>,
}

struct LinkedAsk {
    queues: Vec<QueueDecl>,
    rank_at: Option<chrono::DateTime<chrono::Utc>>,
    pick: Option<String>,
}

/// What a lane may take, as its transaction had it.
struct TakeFree {
    graph: Arc<PickGraph>,
    /// The tasks a claim of this store, a lane job, a move or an active run is on.
    blocked: BTreeSet<String>,
    /// Whether each entry's workflow had room, by `pulled` index.
    room: BTreeMap<usize, bool>,
}

impl TakeFree {
    fn task(&self, task: &str) -> bool {
        self.graph.task(&TaskId::new(task)).is_some() && !self.blocked.contains(task)
    }

    fn room(&self, index: usize) -> bool {
        self.room.get(&index) == Some(&true)
    }
}

/// Forgets the takes of `project` that landed with nothing.
fn forget_empty_takes(takes: &RemoteTakes, project: &str) {
    locked(takes)
        .retain(|(of, _), take| of != project || !matches!(take.step, TakeStep::Landed(None)));
}

/// Whether `read` holds the claimed copy of `taken`: its lane's transaction assigned it.
/// A store that cannot be read counts as assigned, so a claim that may be a job's is never
/// given back.
fn assigned_in(read: &StateRead, taken: &Taken) -> bool {
    match read_items(&read.kv(QUEUES_NAMESPACE), &taken.queue.name) {
        Ok(items) => items.iter().any(|item| {
            item.id == taken.item.id
                && item
                    .claim
                    .as_ref()
                    .is_some_and(|claim| claim.run == taken.run)
        }),
        Err(error) => {
            log::error!(
                "queues: reading whether item {} of {} was assigned: {error:#}",
                taken.item.seq,
                taken.queue.name
            );
            true
        }
    }
}

/// Takes on the remote what `ask` asks for: each entry in its order until one takes. Without
/// links the oldest takeable item the lane may take ([`RemoteQueueStore::take_where`]); with
/// links the item [`choose_among`] chooses from the record read and the other queues as the
/// cache has them ([`RemoteQueueStore::take_planned`]), each record read updating the cache in
/// `views`. A remote that cannot be read or written takes nothing and is logged.
async fn run_take(ask: TakeAsk, views: &RemoteViews, project: &str) -> Option<Taken> {
    let by = ClaimBy::Lane(ask.lane.to_string());
    for &index in &ask.order {
        let (entry, queue) = &ask.pulled[index];
        let run = bongos_work_model::new_id();
        let taken = match &ask.linked {
            None => {
                let eligible = |item: &Item| {
                    !ask.refused.contains(&item.id)
                        && item.task(queue).is_none_or(|task| ask.free.task(task))
                };
                ask.store
                    .take_where(&queue.name, by.clone(), &run, eligible)
                    .await
            }
            Some(linked) => {
                // The cache as it is now: a refresh may have landed since the pull.
                let cached = cached_in(views, project);
                let others: Vec<Item> = linked
                    .queues
                    .iter()
                    .filter(|other| other.name != queue.name)
                    .filter_map(|other| cached.get(&other.name))
                    .flatten()
                    .cloned()
                    .collect();
                let planned = ask
                    .store
                    .take_planned(&queue.name, by.clone(), &run, |read| {
                        let mut items = others.clone();
                        items.extend(read.iter().cloned());
                        // The other queues are as the cache has them, which may not hold an item
                        // pushed since (or anything before the first refresh): an `after` item
                        // in neither the record read nor the cache is not known to be done, so
                        // the item linked after it is not taken. Under a remote authority such an
                        // `after` item counts as open.
                        let known: BTreeSet<&str> =
                            items.iter().map(|item| item.id.as_str()).collect();
                        let mut skip = ask.refused.clone();
                        skip.extend(
                            read.iter()
                                .filter(|item| {
                                    item.after.iter().any(|link| {
                                        link.kind == LinkKind::Item
                                            && !known.contains(link.id.as_str())
                                    })
                                })
                                .map(|item| item.id.clone()),
                        );
                        choose_among(
                            &ask.free.graph,
                            &ask.pulled,
                            &linked.queues,
                            &items,
                            Some(index),
                            &skip,
                            linked.rank_at,
                            linked.pick.as_deref(),
                            |index| ask.free.room(index),
                            |task| ask.free.task(task),
                        )
                        .map(|(_, item)| item.id)
                    })
                    .await;
                let taken = planned.taken.as_ref().ok().and_then(Option::as_ref);
                if let Some(record) = &planned.record {
                    note_seen_in(
                        views,
                        project,
                        &queue.name,
                        record,
                        ask.store.now_seconds(),
                        taken,
                    );
                }
                planned.taken
            }
        };
        match taken {
            Ok(Some(item)) => {
                return Some(Taken {
                    entry: entry.clone(),
                    queue: queue.clone(),
                    item,
                    run,
                });
            }
            Ok(None) => {}
            Err(error) => {
                log::error!("queues: {} of {project} takes no item: {error:#}", ask.lane);
                return None;
            }
        }
    }
    None
}

/// Settles `item` of `project` on the remote (`store`) on `cx`'s foreground executor, as
/// [`QueuePulls::settle_remote`] does; resolves whether the remote was written.
fn settle_later(
    store: &Arc<RemoteQueueStore>,
    unsettled: &Unsettled,
    project: &str,
    item: Item,
    cx: &App,
) -> Task<bool> {
    let store = store.clone();
    let unsettled = unsettled.clone();
    let project = project.to_string();
    cx.foreground_executor().spawn(async move {
        let settled = store.settle(&item).await;
        let wrote = matches!(settled, Ok(true));
        settled_on_remote(&unsettled, &project, &item, settled);
        wrote
    })
}

/// Follows the settle on the remote of `item` of `project`: a success forgets it from
/// `unsettled`; a failure is logged, and an exhausted item is kept there to be settled again.
fn settled_on_remote(unsettled: &Unsettled, project: &str, item: &Item, settled: Result<bool>) {
    match settled {
        Ok(_) => forget_unsettled(unsettled, project, &item.id),
        Err(error) => {
            log::error!(
                "queues: settling item {} of {} on the remote: {error:#}",
                item.seq,
                item.queue
            );
            if item.state == ItemState::Exhausted {
                locked(unsettled)
                    .entry(project.to_string())
                    .or_default()
                    .insert(item.id.clone(), item.clone());
            }
        }
    }
}

fn forget_unsettled(unsettled: &Unsettled, project: &str, id: &str) {
    let mut unsettled = locked(unsettled);
    if let Some(items) = unsettled.get_mut(project) {
        items.remove(id);
        if items.is_empty() {
            unsettled.remove(project);
        }
    }
}

/// The items of each remote queue of `project` as `views` has them, by queue.
fn cached_in(views: &RemoteViews, project: &str) -> BTreeMap<String, Vec<Item>> {
    locked(views)
        .get(project)
        .map(|queues| {
            queues
                .iter()
                .filter_map(|(queue, cached)| {
                    Some((queue.clone(), cached.view.as_ref()?.items.clone()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Keeps `record` of `queue` of `project` (read at `at`) as the cached view in `views` when it is
/// newer than the cache's, with this engine's copy `copy` of an item it just took applied.
fn note_seen_in(
    views: &RemoteViews,
    project: &str,
    queue: &str,
    record: &QueueRecord,
    at: UnixSeconds,
    copy: Option<&Item>,
) {
    let mut items: Vec<Item> = record
        .items
        .iter()
        .map(|remote| remote.item.clone())
        .collect();
    if let Some(copy) = copy
        && let Some(item) = items
            .iter_mut()
            .find(|item| item.id == copy.id && item.seq == copy.seq)
    {
        *item = copy.clone();
    }
    locked(views)
        .entry(project.to_string())
        .or_default()
        .entry(queue.to_string())
        .or_default()
        .offer(record.sequence, items, at);
}

/// What a lane waits on while a remote queue's first refresh has not landed.
const NOT_READ_YET: &str = "queue fixes not read yet";

/// What a lane waits on while the project's verified commit's queues are not in the book yet.
const QUEUES_NOT_BOOKED: &str = "the queues of the verified commit not read yet";

/// The remote queues of each project as [`QueuePulls`] last saw them, by project and queue.
type RemoteViews = Arc<Mutex<BTreeMap<String, BTreeMap<String, CachedQueue>>>>;

/// A remote queue as [`QueuePulls`] last saw it, for the holds of the links.
#[derive(Debug, Default)]
struct CachedQueue {
    /// The newest record seen, by a refresh or a take.
    view: Option<CachedView>,
    /// A refresh landed (a success or a failure): the holds are ready.
    refreshed: bool,
    /// Why the last refresh failed, while the next has not succeeded.
    failed: Option<String>,
}

#[derive(Debug)]
struct CachedView {
    /// The record's commit position; 0 when the queue has no record.
    sequence: u64,
    items: Vec<Item>,
    /// When it was read, by the store's clock.
    at: UnixSeconds,
}

impl CachedQueue {
    /// Keeps the record at `sequence` with `items` when it is newer than the view kept (or none
    /// is kept). Answers whether it was kept.
    fn offer(&mut self, sequence: u64, items: Vec<Item>, at: UnixSeconds) -> bool {
        if self
            .view
            .as_ref()
            .is_some_and(|view| view.sequence >= sequence)
        {
            return false;
        }
        self.view = Some(CachedView {
            sequence,
            items,
            at,
        });
        true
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
pub(crate) fn clear_refused_of_queues(
    writer: &StateWriter,
    queues: &BTreeSet<String>,
) -> Result<usize> {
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

/// The queues lane kind `kind` of lane table text `lanes_toml` pulls before the picker.
pub(crate) fn before_picker_queues(lanes_toml: &str, kind: &str, links: bool) -> Vec<String> {
    let Ok(kinds) = lane_fields(lanes_toml) else {
        return Vec::new();
    };
    let Some(fields) = kinds.get(kind) else {
        return Vec::new();
    };
    fields
        .pulls
        .iter()
        .filter_map(|entry| parse_pulls_entry(&entry.value, entry.line).ok())
        .filter(|entry| links || entry.priority == Priority::BeforePicker)
        .map(|entry| entry.queue)
        .collect()
}

/// The lane job pools' [`ArrivedFirst`] over `book`: as a picker job asks for its pools it marks
/// the last item of each declared queue the lane's kind pulls before the picker; once they are
/// granted it names the first of those queues holding a takeable item numbered past its mark.
pub fn arrivals(book: QueueBook) -> ArrivedFirst {
    arrivals_following(book, Arc::default())
}

/// [`arrivals`] that, while `links` (the setting `queues.links`) is on, treats every pulled queue
/// as pulled before the picker, whatever its entry's priority.
pub fn arrivals_following(book: QueueBook, links: Arc<AtomicBool>) -> ArrivedFirst {
    Rc::new(move |lane, hcx, lanes_toml| {
        let lane = lane.clone();
        let project = hcx.project().to_string();
        let queues: Vec<String> =
            before_picker_queues(lanes_toml, &lane.kind, links.load(Ordering::SeqCst))
                .into_iter()
                .filter(|queue| book.queue(&project, queue).is_some())
                .collect();
        if queues.is_empty() {
            return None;
        }
        let writer = hcx.writer().clone();
        let marks = writer.read(|read| {
            queues
                .iter()
                .map(|queue| Ok((queue.clone(), last_seq(read, queue)?)))
                .collect::<Result<Vec<_>>>()
        });
        let marks = match marks {
            Ok(marks) => marks,
            Err(error) => {
                log::warn!("queues: marking the queues {lane} of {project} pulls: {error:#}");
                return None;
            }
        };
        Some(Box::new(move || {
            let arrived = writer.read(|read| {
                let kv = read.kv(QUEUES_NAMESPACE);
                for (queue, mark) in &marks {
                    if read_items(&kv, queue)?
                        .iter()
                        .any(|item| item.seq > *mark && item.is_takeable())
                    {
                        return Ok(Some(queue.clone()));
                    }
                }
                Ok(None)
            });
            arrived.unwrap_or_else(|error| {
                log::warn!("queues: reading the queues {lane} of {project} pulls: {error:#}");
                None
            })
        }) as ArrivedCheck)
    })
}

/// What the mirror keeps of one project's items.
#[derive(Clone, Default)]
struct ProjectClaims {
    /// The claimed items' tasks, with the claim's text.
    tasks: BTreeMap<String, String>,
    /// The claimed items by their reserved run, as text.
    runs: BTreeMap<String, String>,
    /// The claimed items by their reserved run: the queue and the item's id.
    claimed: BTreeMap<String, (String, String)>,
    /// Each queue's open (takeable), refused and exhausted items.
    counts: BTreeMap<String, (usize, usize, usize)>,
    /// Each queue's takeable items in push order, by sequence number, with their fields as text.
    takeable: BTreeMap<String, Vec<(u64, String)>>,
    /// The `stop` queues holding an exhausted item.
    stopping: BTreeSet<String>,
    /// The reserved runs of the claimed items that carry a self-healing record.
    healing: BTreeSet<String>,
    /// The last read of the project's items failed: what it holds is not known.
    unreadable: bool,
}

/// What a run's claimed queue item says about the run, for the repair rules of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunItemClaim {
    /// The run claims no item (or the project does not follow self-healing).
    None,
    /// The run claims an item with no self-healing record.
    Plain,
    /// The run claims an item with a self-healing record: a heal's or a repair's fix.
    Healing,
    /// The items could not be read, so a claim of the run is not known.
    Unreadable,
}

/// The dry run's line for `item`, which its links keep waiting: `fixes#5 waits: after Parser
/// rework`, each reason as [`FixWait`] writes it.
fn waiting_text(item: &Item, waits: &[FixWait]) -> String {
    let reasons: Vec<String> = waits.iter().map(ToString::to_string).collect();
    format!(
        "{} waits: {}",
        bongos_pools_model::links::item_name(item),
        reasons.join(", ")
    )
}

/// With links on, the note for each entry of `pulls` (written at `line`) that names
/// `after_picker`: the setting takes every pulled queue before the picker, so the priority no
/// longer applies. Never an error; an entry that does not parse is left to its own diagnostic.
pub(crate) fn legacy_priority_notes(pulls: &toml::Value, line: usize) -> Vec<String> {
    let entries: Vec<&toml::Value> = match pulls {
        toml::Value::Array(entries) => entries.iter().collect(),
        entry => vec![entry],
    };
    entries
        .into_iter()
        .filter(|entry| parse_pulls_entry(entry, line).is_ok())
        .filter_map(|entry| entry.get("priority")?.as_str())
        .filter(|word| *word == "after_picker")
        .map(|word| {
            format!(
                "lanes.toml line {line}: priority {word} no longer applies; fixes are taken before the picker"
            )
        })
        .collect()
}

/// The fields of `item` as the dry run shows them: `name text`, by name.
fn fields_text(item: &Item) -> String {
    item.fields
        .iter()
        .map(|(name, text)| format!("{name} {text}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One claimed queue item, as [`QueueClaims::claimed_items`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedItem {
    pub queue: String,
    pub item: String,
    pub run: String,
    pub text: String,
}

/// The tasks of each project's claimed items, as last read from its store.
#[derive(Clone, Default)]
pub struct QueueClaims(
    Arc<Mutex<BTreeMap<String, ProjectClaims>>>,
    /// `queues.links`, as [`QueuePulls::with_claims`] shares it: while on, the dry run treats
    /// every pulled queue as pulled before the picker.
    Arc<AtomicBool>,
    /// The projects that follow self-healing ([`QueueClaims::set_following_repair`]).
    Arc<Mutex<BTreeSet<String>>>,
);

impl QueueClaims {
    /// Reads the claimed items' tasks of `project` from `read`, with the queues of `book`.
    pub fn refresh(&self, project: &str, read: &StateRead, book: &QueueBook) -> Result<()> {
        let items = read_all_items(&read.kv(QUEUES_NAMESPACE))?;
        let queues = book.queues(project);
        let mut claims = ProjectClaims {
            tasks: claimed_tasks(&items, &queues),
            ..ProjectClaims::default()
        };
        for item in &items {
            if item.is_takeable() {
                claims
                    .takeable
                    .entry(item.queue.clone())
                    .or_default()
                    .push((item.seq, fields_text(item)));
            }
            if item.state == ItemState::Exhausted
                && queues.iter().any(|queue| {
                    queue.name == item.queue && queue.on_exhausted == ExhaustedAction::Stop
                })
            {
                claims.stopping.insert(item.queue.clone());
            }
            if let (true, Some(claim)) = (item.is_claimed(), &item.claim) {
                if item.healing.is_some() {
                    claims.healing.insert(claim.run.clone());
                }
                claims.runs.insert(claim.run.clone(), claim_text(item));
                claims
                    .claimed
                    .insert(claim.run.clone(), (item.queue.clone(), item.id.clone()));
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
            claims
                .claimed
                .insert(claim.run.clone(), (item.queue.clone(), item.id.clone()));
        }
    }

    /// The claimed items of `project`: each one's queue, id, reserved run and claim text.
    pub fn claimed_items(&self, project: &str) -> Vec<ClaimedItem> {
        let projects = self.0.lock().unwrap();
        let Some(claims) = projects.get(project) else {
            return Vec::new();
        };
        claims
            .claimed
            .iter()
            .map(|(run, (queue, item))| ClaimedItem {
                queue: queue.clone(),
                item: item.clone(),
                run: run.clone(),
                text: claims.runs.get(run).cloned().unwrap_or_default(),
            })
            .collect()
    }

    /// The dry run's lines of `project`, whose lanes `state` holds and run with `table`: each
    /// lane's queue job; the item each free lane would pull before the picker (the oldest open
    /// one not shown for a lane before it), or its stop while a `stop` queue it pulls holds an
    /// exhausted item; the open items of each queue pulled after the picker; then each queue's
    /// items that wait.
    fn lines(&self, project: &str, state: &LanesState, table: &LaneTable) -> Vec<String> {
        let linked = self.1.load(Ordering::SeqCst);
        let projects = self.0.lock().unwrap();
        let none = ProjectClaims::default();
        let claims = projects.get(project).unwrap_or(&none);
        let mut lines = Vec::new();
        let mut shown: BTreeMap<String, usize> = BTreeMap::new();
        let mut after_picker: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for kind in &table.kinds {
            let entries: Vec<PullsEntry> = kind
                .pulls
                .values
                .iter()
                .map(|entry| entry.value.clone())
                .collect();
            if linked && let Some(pulls) = kind.raw.get("pulls") {
                notes.extend(legacy_priority_notes(&pulls.value, pulls.line));
            }
            for entry in &entries {
                if !linked
                    && entry.priority == Priority::AfterPicker
                    && !after_picker.contains(&entry.queue)
                {
                    after_picker.push(entry.queue.clone());
                }
            }
            for index in 1..=kind.count {
                let lane = LaneId::new(kind.name.clone(), index);
                let record = state.lanes.get(&lane);
                if let Some(job) = record.and_then(|record| record.job.as_ref()) {
                    if job.extension.as_deref() == Some(QUEUE_WORK) {
                        let text = claims.runs.get(&job.run_id).cloned().unwrap_or_else(|| {
                            format!("a queue item (run {})", short_run(&job.run_id))
                        });
                        lines.push(format!("{lane} runs {text}"));
                    }
                    continue;
                }
                if record.is_some_and(|record| record.state != LaneState::Idle) {
                    continue;
                }
                if let Some(queue) = entries
                    .iter()
                    .find(|entry| claims.stopping.contains(&entry.queue))
                {
                    lines.push(format!(
                        "{lane} would stop: {}",
                        exhausted_text(&queue.queue)
                    ));
                    continue;
                }
                for entry in entries
                    .iter()
                    .filter(|entry| linked || entry.priority == Priority::BeforePicker)
                {
                    let next = shown.entry(entry.queue.clone()).or_default();
                    let Some((seq, fields)) = claims
                        .takeable
                        .get(&entry.queue)
                        .and_then(|items| items.get(*next))
                    else {
                        continue;
                    };
                    *next += 1;
                    let fields = if fields.is_empty() {
                        String::new()
                    } else {
                        format!(" ({fields})")
                    };
                    lines.push(format!(
                        "{lane} would pull {} item {seq}{fields} before the picker",
                        entry.queue
                    ));
                    break;
                }
            }
        }
        for queue in &after_picker {
            let open = claims.takeable.get(queue).map_or(0, Vec::len);
            let left = open.saturating_sub(shown.get(queue).copied().unwrap_or(0));
            lines.push(format!("{queue}: {left} open, after the picker"));
        }
        for (queue, (open, refused, exhausted)) in &claims.counts {
            if open + refused + exhausted == 0 {
                continue;
            }
            lines.push(format!(
                "queue {queue}: {open} open, {refused} refused until a change, {exhausted} exhausted"
            ));
        }
        lines.extend(notes);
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

    /// Notes that the last read of `project`'s items failed, so [`QueueClaims::run_claim`] cannot
    /// say what its runs claim until a read succeeds.
    pub fn mark_unreadable(&self, project: &str) {
        self.0
            .lock()
            .unwrap()
            .entry(project.to_string())
            .or_default()
            .unreadable = true;
    }

    /// Whether `project` follows self-healing (`[self_healing] enabled`), which makes its claims
    /// count for [`QueueClaims::run_claim`].
    pub fn set_following_repair(&self, project: &str, following: bool) {
        let mut projects = self.2.lock().unwrap();
        if following {
            projects.insert(project.to_string());
        } else {
            projects.remove(project);
        }
    }

    /// What run `run`'s claimed item says, over the projects that follow self-healing: an item with
    /// a self-healing record is [`RunItemClaim::Healing`], any other [`RunItemClaim::Plain`]; a
    /// run no item is claimed by is [`RunItemClaim::Unreadable`] while one of those projects
    /// could not be read, else [`RunItemClaim::None`].
    pub fn run_claim(&self, run: &str) -> RunItemClaim {
        let following = self.2.lock().unwrap().clone();
        let projects = self.0.lock().unwrap();
        let mut unreadable = false;
        for (project, claims) in projects.iter() {
            if !following.contains(project) {
                continue;
            }
            if claims.healing.contains(run) {
                return RunItemClaim::Healing;
            }
            if claims.claimed.contains_key(run) {
                return RunItemClaim::Plain;
            }
            unreadable |= claims.unreadable;
        }
        if unreadable {
            RunItemClaim::Unreadable
        } else {
            RunItemClaim::None
        }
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

/// The tier of `item` in a pull at `now`: [`pull_rank`]'s first part, or 0 when no rank is kept.
fn rank_tier(item: &Item, now: Option<chrono::DateTime<chrono::Utc>>) -> u8 {
    now.map_or(0, |now| pull_rank(item, now, UNPLACED_GRACE_MINUTES).0)
}
