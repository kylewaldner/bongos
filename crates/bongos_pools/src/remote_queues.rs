//! The queues of a project on a remote authority.
//!
//! When the project's authority writes shared state with compare-and-swap, a queue's items live on
//! the remote, one record per queue (`queue/<name>`, [`RecordKey::Queue`]), so every engine of the
//! project pushes onto and takes from the same queue. Every change of a queue is one swap of its
//! record at the version read; a swap lost to another engine reads again and decides again from
//! that read ([`swap_with_retry`]).
//!
//! - A queue without a record has no items. The first change creates the record at sequence 1.
//! - The record's `sequence` is its commit position: each swap that changes the record carries
//!   one more than the record it replaced. An item pushed takes the sequence of the swap that
//!   added it as its `seq`, so the items' order is the order the authority committed them, never
//!   the order the engines' clocks say.
//! - When the remote cannot be reached nothing changes and the error says why (a
//!   [`StateError`](bongos_project_repo::StateError) inside the error).
//! - An item taken by an engine keeps that engine as its holder. Its engine's ledger ref
//!   (`ledger/<engine id>`) tells whether that engine still writes: an item whose holder's ledger
//!   ref has not changed for `lock_expiry_seconds`, counting from when this reader first saw its
//!   current version by this reader's clock, is shown as stale with its holder. It stays taken;
//!   only a person releases it ([`RemoteQueueStore::release_by_person`]) or the engine that took
//!   it settles it ([`RemoteQueueStore::settle`]).
//! - An item a hosted engine takes also records the hosted run that took it. Once the
//!   dispatcher's health pass finds that run completed while the item is still claimed under it,
//!   it gives the item back, one try used unless self-healing's retries spare it
//!   ([`RemoteQueueStore::give_back_lost`]). An item
//!   with no run (a person's machine took it) is never given back that way.
//!
//! The items are the local queues' [`Item`]s, kept whole.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use bongos_hosted_model::DefinitionsAt;
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_lanes::remote_claims::release_held;
use bongos_lanes_model::TaskId;
use bongos_pools_model::retry::delay;
use bongos_pools_model::{
    Claim, ClaimBy, Ended, ExhaustReason, Item, ItemScrub, ItemState, LinkKind, LostClass, Stamp,
    Under,
};
use bongos_project_repo::{
    Decision, Fresh, RecordWrite, RetryWaiter, SharedState, StateError, SwapOutcome,
    swap_with_retry,
};
use bongos_project_repo_model::authority::{
    EngineId, Provenance, RecordKey, RetryPolicy, UnixSeconds,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::queues::{
    Dedupe, HealVerdict, Pushed, QueueLimits, RepairRule, attempt_kind_of, count_end,
    end_heal_claim, heal_claimed_by, holds_heal_claim, mark_repair, needs_you_text,
    reopen_counted_in, repair_fields, requeue_subject,
};
use crate::remote_ledgers::{LedgerWatch, ledger_key};
use crate::triggers::stamp;

/// The time now in Unix seconds, by the clock of the engine that reads.
pub type SecondsClock = Arc<dyn Fn() -> UnixSeconds + Send + Sync>;

/// The body of a queue's record: its commit position and its items, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QueueRecord {
    /// The commit position of the record: 1 for the swap that created it, one more for every
    /// swap since.
    pub sequence: u64,
    #[serde(default)]
    pub items: Vec<RemoteItem>,
    /// The ids of the self-healing items exhausted at the repair depth whose needs-you inbox
    /// item (`inbox/self-healing-<item id>`) is owed: marked in the swap that exhausts the item,
    /// cleared once the inbox item is known written ([`RemoteQueueStore::deliver_needs_you`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs_you: Vec<String>,
}

/// The inbox record of the needs-you item of item `id`: one per item, so writing it again is a
/// no-op.
pub fn needs_you_key(id: &str) -> Result<RecordKey> {
    RecordKey::Inbox(format!("self-healing-{id}"))
        .validated()
        .map_err(|error| anyhow!("the needs-you item of {id} cannot be a record: {error}"))
}

/// Who the needs-you items come from.
const NEEDS_YOU_SOURCE: &str = "self-healing";

/// The body of the needs-you inbox item of `item`, exhausted at the repair depth in `project`,
/// told with `text` ([`needs_you_text`]), written at `now`.
///
/// With `retry_rounds` (retries are on) and a retry record on `root` (the root of the repair
/// chain `item` is in, which holds the record), the body also gives the
/// retry words as of `now` and the routes that free the held tasks. The record is written once, so
/// a later next retry time is not reflected; the alert shows the current one.
fn needs_you_body(
    project: &str,
    item: &Item,
    text: &str,
    root: &Item,
    now: UnixSeconds,
    retry_rounds: Option<u32>,
) -> String {
    let name = bongos_pools_model::links::item_name(item);
    let mut body = format!(
        "Self-healing filed repairs of {name} as deep as it may go, and the last one also \
         exhausted its attempts. Requeue or close {name} by hand.\n"
    );
    if let Some(retry) = retry_rounds.and_then(|rounds| root.retry_text(&Utc, rounds)) {
        body.push_str(&format!(
            "Retry schedule, as of when it was exhausted: {retry}.\n\
             Free its held tasks now: {} or `bongos github release <task>`.\n",
            bongos_hosted::alert_needs::release_route(true).unwrap_or("`github: release task`")
        ));
    }
    let inbox = bongos_inbox_model::format::Item {
        version: bongos_inbox_model::format::SUPPORTED_VERSION,
        kind: bongos_hosted::health::NEEDS_YOU_KIND.to_string(),
        created: DateTime::<Utc>::from_timestamp(i64::try_from(now).unwrap_or(0), 0)
            .unwrap_or_default(),
        source: NEEDS_YOU_SOURCE.to_string(),
        group: Some(format!("queue:{}", item.queue)),
        target: Some(format!("item:{name}")),
        summary: text.to_string(),
        actions: Vec::new(),
        extra: vec![(
            bongos_inbox_model::remote::PROJECT.to_string(),
            project.to_string(),
        )],
        body,
        body_loaded: true,
    };
    bongos_inbox_model::remote::RemoteItem::new(
        NEEDS_YOU_SOURCE,
        &bongos_inbox_model::format::render(&inbox),
    )
    .render()
}

/// One item of a queue, with the engine that took it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteItem {
    /// The engine whose claim the item is under, while it is taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<EngineId>,
    /// The hosted run that took the item, recorded when a hosted engine takes it and cleared with
    /// the holder; none for an item a person's machine took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<HostedRun>,
    pub item: Item,
}

/// An item as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemView {
    pub item: Item,
    pub holder: Option<EngineId>,
    /// The holder's ledger ref has not changed for `lock_expiry_seconds`: the item is shown as
    /// stale and stays taken; a person decides whether to release it.
    pub stale: bool,
}

/// A queue as shown, and where its items were read.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteQueueView {
    pub name: String,
    /// The commit position of the record read; 0 when the queue has no record.
    pub sequence: u64,
    pub items: Vec<ItemView>,
    pub provenance: Provenance,
}

/// What [`RemoteQueueStore::take_planned`] came to.
#[derive(Debug)]
pub struct PlannedTake {
    /// The item taken, none when the decision named none; an error when the remote could not be
    /// read or written (nothing was taken then).
    pub taken: Result<Option<Item>>,
    /// The record as this engine last saw it: the one it swapped in with the take applied (its
    /// `sequence` one more than the record read), else the last one it read; none when nothing
    /// was read.
    pub record: Option<QueueRecord>,
}

/// How an attempt classification reads the end class of a lost hosted job: a lost runner, a
/// cancelled job and a job time limit by their names, any other class as `Other`.
pub fn lost_class(class: EndClass) -> LostClass {
    match class {
        EndClass::RunnerLost => LostClass::RunnerLost,
        EndClass::Cancelled => LostClass::Cancelled,
        EndClass::JobTimeLimit => LostClass::JobTimeLimit,
        EndClass::UsageLimit | EndClass::FanWaited | EndClass::GivenBack => LostClass::Other,
    }
}

/// The lost class the leading word of a give-back's `why` names (the class word before the first
/// `:`), `Other` when it names none.
fn lost_class_of(why: &str) -> LostClass {
    let word = why.split(':').next().unwrap_or_default().trim();
    bongos_hosted::finish::parse_class(word).map_or(LostClass::Other, lost_class)
}

/// The record of queue `name`, or why the name cannot be one.
pub fn queue_key(name: &str) -> Result<RecordKey> {
    RecordKey::Queue(name.to_string())
        .validated()
        .map_err(|error| anyhow!("queue {name} cannot be shared: {error}"))
}

/// The queue in `fresh` at `key`; a queue without a record has none.
fn record_in(fresh: &Fresh, key: &RecordKey) -> Result<QueueRecord> {
    match fresh.get(key) {
        None => Ok(QueueRecord::default()),
        Some(record) => toml::from_str(&record.body)
            .with_context(|| format!("reading the record {}", key.ref_name())),
    }
}

/// The release an engine of `build` at `version` runs: the version on a release build, none on a
/// dev build (its version names no release a retry could wait for).
pub fn hosted_release(build: bongos_version::Build, version: &str) -> Option<String> {
    (build == bongos_version::Build::Release).then(|| version.to_string())
}

/// The environment variable a debug build reads, in place of the release it lacks, as the release
/// its hosted retries run under (`X.Y.Z`); a release build never reads it.
pub const DEV_RELEASE_ENV: &str = "BONGOS_DEV_RELEASE";

/// The release this binary's hosted retries run under: [`hosted_release`] of this binary, and on a
/// debug build with none the value of [`DEV_RELEASE_ENV`] when it is a release version.
pub fn own_release() -> Option<String> {
    let release = hosted_release(bongos_version::build(), bongos_version::version());
    if release.is_some() || !cfg!(debug_assertions) {
        return release;
    }
    std::env::var(DEV_RELEASE_ENV)
        .ok()
        .filter(|value| bongos_pools_model::ReleaseVersion::parse(value).is_some())
}

/// What an exhaustion is followed under while self-healing's retries are on: what the engine
/// runs (`under`) and the time now by its clock, in Unix seconds.
struct RetryContext {
    under: Under,
    now: UnixSeconds,
}

/// The index in `record` of the root of the repair chain `item` is in: the item its subjects
/// lead back to, the one with no subject; `item` itself when it has none. `None` when `item`
/// or a subject on the way is not in the record.
pub(crate) fn root_index(record: &QueueRecord, item: &Item) -> Option<usize> {
    let mut index = record
        .items
        .iter()
        .position(|remote| remote.item.id == item.id && remote.item.seq == item.seq)?;
    // A chain never holds more links than the record holds items; the bound stops a cycle.
    for _ in 0..record.items.len() {
        let current = &record.items[index].item;
        let Some(subject) = current
            .healing
            .as_ref()
            .and_then(|healing| healing.subject.as_ref())
        else {
            return Some(index);
        };
        index = record
            .items
            .iter()
            .position(|remote| &remote.item.id == subject && remote.item.queue == current.queue)?;
    }
    None
}

/// How long a settled item of the self-healing fix queue is kept: 7 days.
pub const SETTLED_KEEP_SECONDS: u64 = 7 * 24 * 3600;

/// For each item of `record`, in order, whether it is due for removal at `now`: done or closed,
/// not held, ended (a stamp that parses) more than `keep_seconds` ago, and not owed a needs-you
/// item. Only whole settled repair chains go: an item that is the subject of a kept item, or whose
/// chain root is kept, stays.
fn prunable(record: &QueueRecord, now: UnixSeconds, keep_seconds: u64) -> Vec<bool> {
    let cutoff = i64::try_from(now.saturating_sub(keep_seconds)).unwrap_or(i64::MAX);
    let mut due: Vec<bool> = record
        .items
        .iter()
        .map(|remote| {
            let item = &remote.item;
            matches!(item.state, ItemState::Done | ItemState::Closed)
                && remote.holder.is_none()
                && item
                    .ended
                    .as_ref()
                    .and_then(|ended| crate::triggers::parse_stamp(&ended.at))
                    .is_some_and(|at| at.timestamp() < cutoff)
                && !record.needs_you.contains(&item.id)
        })
        .collect();
    loop {
        let mut changed = false;
        for index in 0..due.len() {
            if !due[index] {
                continue;
            }
            let item = &record.items[index].item;
            let subject_of_kept = record.items.iter().enumerate().any(|(other, remote)| {
                !due[other]
                    && remote.item.queue == item.queue
                    && remote
                        .item
                        .healing
                        .as_ref()
                        .and_then(|healing| healing.subject.as_ref())
                        == Some(&item.id)
            });
            let root_kept = root_index(record, item).is_some_and(|root| !due[root]);
            let linked_by_kept = record.items.iter().enumerate().any(|(other, remote)| {
                !due[other]
                    && remote
                        .item
                        .after
                        .iter()
                        .chain(&remote.item.before)
                        .any(|link| link.kind == LinkKind::Item && link.id == item.id)
            });
            if subject_of_kept || root_kept || linked_by_kept {
                due[index] = false;
                changed = true;
            }
        }
        if !changed {
            return due;
        }
    }
}

/// The diagnosis reason `item` exhausted with when a diagnosis blamed something (a park): it
/// waits for a person or a retry round, and files no repair. `None` for any other exhaustion.
fn parked(item: &Item) -> Option<&ExhaustReason> {
    item.healing
        .as_ref()
        .and_then(|healing| healing.retry.as_ref())
        .map(|retry| &retry.reason)
        .filter(|reason| matches!(reason, ExhaustReason::Diagnosis { .. }))
}

/// What follows in `record` for `item`, a self-healing item of the fix queue that became
/// exhausted under `rule` in the swap at commit position `sequence` (stamped `at`): below the
/// repair depth its repair (one deeper, linked before it) is pushed into the record; at the depth
/// the record is marked as owing its needs-you item ([`RemoteQueueStore::deliver_needs_you`]).
///
/// While the rule's retries are on (`context` says what this engine runs under and when), the root of `item`'s repair
/// chain also records, in the same swap, what it exhausted under (a root with no retry record
/// gets one). A park ([`parked`]) at any depth files no repair, owes its needs-you item and
/// writes its diagnosis reason on the root as well. At
/// the chain's end (at the depth, or a park) the root's next scheduled round is set `now` plus
/// [`delay`] of the rounds run so far, unless every round has run; a park gets one only while
/// neither a new release nor changed definitions start rounds (they then wake it instead). With
/// no next round and no change round left the root's retries are spent.
fn exhausted_under(
    record: &mut QueueRecord,
    item: &Item,
    rule: &RepairRule,
    sequence: u64,
    at: &str,
    context: &RetryContext,
) {
    let park_reason = rule.retries.as_ref().and(parked(item)).cloned();
    let park = park_reason.is_some();
    let ends = park || !rule.files_repair(item);
    if let Some(retries) = &rule.retries
        && let Some(root) = root_index(record, item)
    {
        let healing = record.items[root]
            .item
            .healing
            .get_or_insert_with(Default::default);
        let state = healing.retry.get_or_insert_with(Default::default);
        state.under = Some(context.under.clone());
        // A park is the chain's park: the root records the diagnosis too, whichever link parked.
        if let Some(reason) = park_reason {
            state.reason = reason;
        }
        if ends {
            let changes = retries.on_release || retries.on_definitions;
            let scheduled = (!park || !changes) && state.rounds < retries.rounds;
            state.next_at = scheduled.then(|| {
                let minutes = delay(
                    u64::from(retries.first_delay_minutes),
                    u64::from(retries.factor),
                    state.rounds,
                );
                context.now.saturating_add(minutes.saturating_mul(60))
            });
            let change_left = changes && state.change_rounds < retries.change_rounds;
            state.spent = state.next_at.is_none() && !change_left;
        }
    }
    if ends {
        if !record.needs_you.contains(&item.id) {
            record.needs_you.push(item.id.clone());
        }
        return;
    }
    let mut repair = Item {
        scope: None,
        id: bongos_work_model::new_id(),
        queue: item.queue.clone(),
        seq: sequence,
        fields: repair_fields(item, rule.dedupe.as_deref()),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: crate::queues::REPAIR_BY.to_string(),
            at: at.to_string(),
        },
        ended: None,
        unattended: item.unattended,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    };
    mark_repair(&mut repair, item);
    record.items.push(RemoteItem {
        holder: None,
        run: None,
        item: repair,
    });
}

/// The queues of one engine on a remote authority.
pub struct RemoteQueueStore {
    engine: EngineId,
    state: Arc<dyn SharedState>,
    clock: SecondsClock,
    retry: RetryPolicy,
    waiter: Arc<dyn RetryWaiter>,
    lock_expiry_seconds: u64,
    /// The holders' ledger refs as this reader saw them, by queue.
    ledgers: Mutex<BTreeMap<String, Arc<LedgerWatch>>>,
    /// Self-healing's repair rule while it is on, with the project its needs-you items name
    /// ([`RemoteQueueStore::set_repair`]); none by default.
    repair: Mutex<Option<(RepairRule, String)>>,
    /// The scrub of an item's text on a hosted job ([`RemoteQueueStore::set_item_scrub`]); none
    /// by default, and on the desktop.
    item_scrub: Mutex<Option<Arc<dyn ItemScrub>>>,
    /// The hosted run this engine works in ([`RemoteQueueStore::set_hosted_run`]), recorded on
    /// each item it takes; none by default, and on the desktop.
    hosted_run: Mutex<Option<HostedRun>>,
    /// The release this engine runs, recorded as what an item exhausted under
    /// ([`RemoteQueueStore::with_release`]); by default [`hosted_release`] of this binary.
    release: Option<String>,
    /// The commit and definitions tree this engine runs under
    /// ([`RemoteQueueStore::set_definitions`]); none while unknown.
    definitions: Mutex<Option<DefinitionsAt>>,
}

impl RemoteQueueStore {
    /// A store for `engine` over `state`. `clock` is this engine's clock: it stamps the items and
    /// judges whether another engine's items are stale. `waiter` waits between lost swaps.
    pub fn new(
        engine: EngineId,
        state: Arc<dyn SharedState>,
        clock: SecondsClock,
        retry: RetryPolicy,
        waiter: Arc<dyn RetryWaiter>,
        lock_expiry_seconds: u64,
    ) -> RemoteQueueStore {
        RemoteQueueStore {
            engine,
            state,
            clock,
            retry,
            waiter,
            lock_expiry_seconds,
            ledgers: Mutex::new(BTreeMap::new()),
            repair: Mutex::new(None),
            item_scrub: Mutex::new(None),
            hosted_run: Mutex::new(None),
            release: own_release(),
            definitions: Mutex::new(None),
        }
    }

    /// The release this engine runs (none on a dev build).
    pub fn release(&self) -> Option<&str> {
        self.release.as_deref()
    }

    /// This store recording `release` as the release an item exhausted under (none: no release,
    /// as on a dev build).
    pub fn with_release(mut self, release: Option<String>) -> RemoteQueueStore {
        self.release = release;
        self
    }

    /// From now on an item exhausted while retries are on records `definitions` (the commit and
    /// the tree of its definitions directory) as what it exhausted under; none while unknown.
    pub fn set_definitions(&self, definitions: Option<DefinitionsAt>) {
        *self
            .definitions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = definitions;
    }

    /// What an exhaustion is followed under right now, by this engine's clock.
    fn retry_context(&self) -> RetryContext {
        let definitions = self
            .definitions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        RetryContext {
            under: Under {
                release: self.release.clone(),
                commit: definitions.as_ref().map(|at| at.commit.clone()),
                tree: definitions.map(|at| at.tree),
            },
            now: self.now_seconds(),
        }
    }

    /// From now on each item this engine takes records `run` as the hosted run that took it, so
    /// a pass that finds the run gone can give the item back
    /// ([`RemoteQueueStore::give_back_lost`]). Only a hosted engine records a run: on any other
    /// engine `run` is ignored.
    pub fn set_hosted_run(&self, run: Option<HostedRun>) {
        *self
            .hosted_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            run.filter(|_| self.engine.is_hosted());
    }

    /// The hosted run recorded on an item this engine takes.
    fn taking_run(&self) -> Option<HostedRun> {
        self.hosted_run
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// From now on an item's fields are scrubbed with `scrub` before they are written (none: as
    /// they are).
    pub fn set_item_scrub(&self, scrub: Option<Arc<dyn ItemScrub>>) {
        *self
            .item_scrub
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = scrub;
    }

    fn item_scrub(&self) -> Option<Arc<dyn ItemScrub>> {
        self.item_scrub
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Follows self-healing in project `project`: with a rule, the settle swap that exhausts a
    /// self-healing item of the fix queue files its repair (below the repair depth) or owes its
    /// needs-you item (at it), and the swap that makes a repair done requeues its subject; with
    /// none every item settles as before.
    pub fn set_repair(&self, rule: Option<RepairRule>, project: &str) {
        *self
            .repair
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            rule.map(|rule| (rule, project.to_string()));
    }

    /// The scheduled retry rounds of the repair rule while retries are on, else `None`.
    pub(crate) fn retry_rounds(&self) -> Option<u32> {
        self.repair_rule().and_then(|(rule, _)| rule.retry_rounds)
    }

    fn repair_rule(&self) -> Option<(RepairRule, String)> {
        self.repair
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn ledgers_of(&self, queue: &str) -> Arc<LedgerWatch> {
        self.ledgers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(queue.to_string())
            .or_insert_with(|| {
                Arc::new(LedgerWatch::new(
                    self.engine.clone(),
                    self.lock_expiry_seconds,
                ))
            })
            .clone()
    }

    pub fn engine(&self) -> &EngineId {
        &self.engine
    }

    fn now_stamp(&self) -> String {
        let seconds = i64::try_from((self.clock)()).unwrap_or(i64::MAX);
        stamp(&DateTime::<Utc>::from_timestamp(seconds, 0).unwrap_or_default())
    }

    /// The time now in Unix seconds, by this engine's clock.
    pub fn now_seconds(&self) -> UnixSeconds {
        (self.clock)()
    }

    /// One change of queue `queue`: `f` gets the record read fresh with its `sequence` already
    /// moved to this swap's commit position, and answers what the change came to, or `None` to
    /// write nothing. `f` runs again on a new read after a lost swap.
    pub(crate) async fn change<T>(
        &self,
        queue: &str,
        what: &str,
        f: impl FnMut(&mut QueueRecord) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.change_seen(queue, what, f).await.0
    }

    /// [`RemoteQueueStore::change`], and the record as this engine last saw it: the one written
    /// when the swap landed, else the last one read (none when nothing was read).
    async fn change_seen<T>(
        &self,
        queue: &str,
        what: &str,
        mut f: impl FnMut(&mut QueueRecord) -> Result<Option<T>>,
    ) -> (Result<Option<T>>, Option<QueueRecord>) {
        let key = match queue_key(queue) {
            Ok(key) => key,
            Err(error) => return (Err(error), None),
        };
        let keys = [key.clone()];
        let mut last: Option<Result<Option<T>>> = None;
        let mut read: Option<QueueRecord> = None;
        let mut written: Option<QueueRecord> = None;
        let outcome = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| {
                written = None;
                let decided = record_in(fresh, &key).and_then(|mut record| {
                    read = Some(record.clone());
                    record.sequence += 1;
                    let value = f(&mut record)?;
                    if value.is_some() {
                        written = Some(record.clone());
                    }
                    let write = match value {
                        None => None,
                        Some(_) => Some(RecordWrite {
                            key: key.clone(),
                            expected: fresh.version(&key),
                            body: Some(toml::to_string(&record).with_context(|| {
                                format!("writing the record {}", key.ref_name())
                            })?),
                        }),
                    };
                    Ok((value, write))
                });
                match decided {
                    Ok((value, write)) => {
                        last = Some(Ok(value));
                        match write {
                            Some(write) => Decision::Writes(vec![write]),
                            None => Decision::GiveUp,
                        }
                    }
                    Err(error) => {
                        last = Some(Err(error));
                        Decision::GiveUp
                    }
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                let error = anyhow::Error::new(error).context(format!("{what} queue {queue}"));
                return (Err(error), read);
            }
        };
        let value = match last.context("the queue was never read") {
            Ok(Ok(value)) => value,
            Ok(Err(error)) | Err(error) => return (Err(error), read),
        };
        debug_assert_eq!(matches!(outcome, SwapOutcome::Written(_)), value.is_some());
        let seen = match outcome {
            SwapOutcome::Written(_) => written,
            SwapOutcome::GaveUp => read,
        };
        (Ok(value), seen)
    }

    /// Pushes an item with `id` and `fields` onto `queue`, pushed by `by`, as one swap. The item's
    /// `seq` is the commit position of that swap. When the remote cannot be reached nothing is
    /// pushed and the error carries why.
    pub async fn enqueue(
        &self,
        queue: &str,
        id: &str,
        fields: BTreeMap<String, String>,
        by: &str,
    ) -> Result<Item> {
        self.enqueue_with(queue, id, fields, None, by).await
    }

    /// [`RemoteQueueStore::enqueue`] with the item's own `unattended` choice, when given.
    pub async fn enqueue_with(
        &self,
        queue: &str,
        id: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        by: &str,
    ) -> Result<Item> {
        self.enqueue_linked(queue, id, fields, unattended, by, |_, _| Ok(()))
            .await
    }

    /// [`RemoteQueueStore::enqueue_with`] whose item `link` may change (give its links) before it
    /// is written, from the record read for the swap: `link` gets the new item and the queue's
    /// items as read. The item and its links are one swap. An error from `link` (such as a
    /// [`LinkRefusal`](crate::queue_links::LinkRefusal)) writes nothing and is returned as it is;
    /// after a lost swap `link` decides again on the new read.
    pub async fn enqueue_linked(
        &self,
        queue: &str,
        id: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        by: &str,
        mut link: impl FnMut(&mut Item, &[Item]) -> Result<()>,
    ) -> Result<Item> {
        // Read once, before the swap: a lost swap decides again with the same scrub.
        let fields = match self.item_scrub() {
            Some(scrub) => crate::queues::scrub_fields(scrub.as_ref(), fields),
            None => fields,
        };
        self.enqueue_folding(queue, id, fields, unattended, by, None, |item, items, _| {
            link(item, items)
        })
        .await
        .map(|pushed| pushed.item)
    }

    /// [`RemoteQueueStore::enqueue_linked`], except that with `dedupe` a push whose dedupe field
    /// matches a live item of the queue as read folds into that item, in the same swap, instead of
    /// adding one (the item keeps its `seq` and state; an exhausted item stays exhausted). `link`
    /// gets the item to write (the new item, or a copy of the item folded into, so its links are
    /// judged on that item), the queue's items and the push's stamp; an error from it writes
    /// nothing. After a lost swap the
    /// fold is decided again on the new read; a swap that fails folds nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn enqueue_folding(
        &self,
        queue: &str,
        id: &str,
        fields: BTreeMap<String, String>,
        unattended: Option<bool>,
        by: &str,
        dedupe: Option<Dedupe<'_>>,
        mut link: impl FnMut(&mut Item, &[Item], &Stamp) -> Result<()>,
    ) -> Result<Pushed> {
        let folds = dedupe.filter(|dedupe| dedupe.decl.dedupe.is_some());
        let at = self.now_stamp();
        let taking_run = self.taking_run();
        self.change(queue, "pushing onto", |record| {
            let mut item = Item {
                scope: None,
                id: id.to_string(),
                queue: queue.to_string(),
                seq: record.sequence,
                fields: fields.clone(),
                state: ItemState::Open,
                attempts: 0,
                claim: None,
                failures: Vec::new(),
                pushed: Stamp {
                    by: by.to_string(),
                    at: at.clone(),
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
            let items: Vec<Item> = record
                .items
                .iter()
                .map(|remote| remote.item.clone())
                .collect();
            if let Some(dedupe) = folds
                && let Some(mut folded) = dedupe.target(&items, &item.fields)
                && let Some(remote) = record
                    .items
                    .iter_mut()
                    .find(|remote| remote.item.id == folded.id && remote.item.seq == folded.seq)
            {
                link(&mut folded, &items, &item.pushed)?;
                dedupe.add_stop(&mut folded, &item.fields, &item.pushed.at);
                if let Some(bid) = dedupe.heal
                    && crate::hosted_retries::may_take(&folded, self.release.as_deref())
                    && bid.judge(&mut folded, remote.holder.is_some(), &item.pushed.at)
                        == HealVerdict::Allowed
                {
                    remote.holder = Some(self.engine.clone());
                    remote.run = taking_run.clone();
                }
                remote.item = folded.clone();
                return Ok(Some(Pushed {
                    item: folded,
                    folded: true,
                }));
            }
            let added = item.pushed.clone();
            link(&mut item, &items, &added)?;
            let mut holder = None;
            let mut run = None;
            if let Some(dedupe) = folds {
                dedupe.first_stop(&mut item);
                if let Some(bid) = dedupe.heal
                    && bid.judge(&mut item, false, &added.at) == HealVerdict::Allowed
                {
                    holder = Some(self.engine.clone());
                    run = taking_run.clone();
                }
            }
            record.items.push(RemoteItem {
                holder,
                run,
                item: item.clone(),
            });
            Ok(Some(Pushed {
                item,
                folded: false,
            }))
        })
        .await?
        .context("a push always writes")
    }

    /// Changes the links of the item of `queue` that `select` picks, with `link`, as one swap of
    /// the record read: `link` gets the item and the queue's items as read. `None` when no item
    /// is picked, with nothing written. An error from `link` writes nothing and is returned as it
    /// is; after a lost swap both decide again on the new read.
    pub async fn relink(
        &self,
        queue: &str,
        mut select: impl FnMut(&Item) -> bool,
        mut link: impl FnMut(&mut Item, &[Item]) -> Result<()>,
    ) -> Result<Option<Item>> {
        self.change(queue, "linking an item of", |record| {
            let items: Vec<Item> = record
                .items
                .iter()
                .map(|remote| remote.item.clone())
                .collect();
            let Some(remote) = record.items.iter_mut().find(|remote| select(&remote.item)) else {
                return Ok(None);
            };
            let mut item = remote.item.clone();
            link(&mut item, &items)?;
            remote.item = item.clone();
            Ok(Some(item))
        })
        .await
    }

    /// Changes the items of `queue` with `change`, as one swap of the record read: `change` gets
    /// the items as read, changes them in place and answers what it changed, or `None` to write
    /// nothing. It may change items but not add, remove or reorder them. After a lost swap it
    /// decides again on the new read.
    pub async fn change_items<T>(
        &self,
        queue: &str,
        what: &str,
        mut change: impl FnMut(&mut [Item]) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        self.change(queue, what, |record| {
            let mut items: Vec<Item> = record
                .items
                .iter()
                .map(|remote| remote.item.clone())
                .collect();
            let Some(value) = change(&mut items)? else {
                return Ok(None);
            };
            for (remote, item) in record.items.iter_mut().zip(items) {
                remote.item = item;
            }
            Ok(Some(value))
        })
        .await
    }

    /// Takes the oldest takeable item of `queue` (by commit position) for this engine, claimed by
    /// `by` with the reserved `run`. `None` when no item is takeable, with nothing written.
    pub async fn take(&self, queue: &str, by: ClaimBy, run: &str) -> Result<Option<Item>> {
        self.take_where(queue, by, run, |_| true).await
    }

    /// [`RemoteQueueStore::take`] of the oldest takeable item that `eligible` accepts.
    pub async fn take_where(
        &self,
        queue: &str,
        by: ClaimBy,
        run: &str,
        mut eligible: impl FnMut(&Item) -> bool,
    ) -> Result<Option<Item>> {
        let since = self.now_stamp();
        let taking_run = self.taking_run();
        self.change(queue, "taking from", |record| {
            let Some(remote) = record
                .items
                .iter_mut()
                .filter(|remote| {
                    remote.holder.is_none()
                        && remote.item.is_takeable()
                        && crate::hosted_retries::may_take(&remote.item, self.release.as_deref())
                        && eligible(&remote.item)
                })
                .min_by_key(|remote| remote.item.seq)
            else {
                return Ok(None);
            };
            remote.holder = Some(self.engine.clone());
            remote.run = taking_run.clone();
            remote.item.state = ItemState::Claimed;
            remote.item.claim = Some(Claim {
                by: by.clone(),
                run: run.to_string(),
                since: since.clone(),
            });
            Ok(Some(remote.item.clone()))
        })
        .await
    }

    /// Takes for this engine the item of `queue` that `choose` names (by id) from the items of the
    /// record read for the swap, claimed by `by` with the reserved `run`, so the decision and the
    /// take come from one version. A swap lost to another engine reads again and `choose` decides
    /// again from the new read. Nothing is written when `choose` names none, or names an item that
    /// is not takeable or is held. The answer carries the record as this engine last saw it, for
    /// the caller's cache.
    pub async fn take_planned(
        &self,
        queue: &str,
        by: ClaimBy,
        run: &str,
        mut choose: impl FnMut(&[Item]) -> Option<String>,
    ) -> PlannedTake {
        let since = self.now_stamp();
        let taking_run = self.taking_run();
        let (taken, record) = self
            .change_seen(queue, "taking from", |record| {
                let items: Vec<Item> = record
                    .items
                    .iter()
                    .map(|remote| remote.item.clone())
                    .collect();
                let Some(id) = choose(&items) else {
                    return Ok(None);
                };
                let Some(remote) = record.items.iter_mut().find(|remote| {
                    remote.item.id == id
                        && remote.holder.is_none()
                        && remote.item.is_takeable()
                        && crate::hosted_retries::may_take(&remote.item, self.release.as_deref())
                }) else {
                    return Ok(None);
                };
                remote.holder = Some(self.engine.clone());
                remote.run = taking_run.clone();
                remote.item.state = ItemState::Claimed;
                remote.item.claim = Some(Claim {
                    by: by.clone(),
                    run: run.to_string(),
                    since: since.clone(),
                });
                Ok(Some(remote.item.clone()))
            })
            .await;
        PlannedTake { taken, record }
    }

    /// Settles the item this engine took, as this engine settled its own copy `item`: the item
    /// takes the copy's state, attempts, failures and end, and is held by nobody, so a reopened
    /// item is taken again and an ended one is never shown as taken. A refused start stays on the
    /// copy alone (this engine skips the item while its copy is refused), so the item reopens
    /// without it. Nothing is written while the copy is still claimed or when this engine does not
    /// hold the item. Answers whether it was settled.
    ///
    /// Under self-healing's repair rule ([`RemoteQueueStore::set_repair`]) the same swap decides,
    /// on the record it read, what follows for a self-healing item of the fix queue: one that
    /// becomes exhausted there below the repair depth gets its repair (one deeper, linked before
    /// it) pushed into the record, one at the depth is marked as owing its needs-you item (written after
    /// the swap, [`RemoteQueueStore::deliver_needs_you`]), and a repair that becomes done
    /// requeues its subject. A swap lost to another engine reads again and decides again, so one
    /// exhaustion files one repair; a swap that fails writes none of it. While retries are on the
    /// same swap also writes the root's retry record ([`exhausted_under`]).
    pub async fn settle(&self, item: &Item) -> Result<bool> {
        if item.is_claimed() {
            return Ok(false);
        }
        let repair = self.repair_rule();
        let rule = repair
            .as_ref()
            .map(|(rule, _)| rule)
            .filter(|rule| rule.repairs(item));
        let at = self.now_stamp();
        let context = self.retry_context();
        let settled = self
            .change(&item.queue, "settling an item of", |record| {
                let Some(index) = record.items.iter().position(|remote| {
                    remote.item.seq == item.seq
                        && remote.item.id == item.id
                        && remote.holder.as_ref() == Some(&self.engine)
                }) else {
                    return Ok(None);
                };
                let sequence = record.sequence;
                let remote = &mut record.items[index];
                remote.holder = None;
                remote.run = None;
                let read = std::mem::replace(
                    &mut remote.item,
                    Item {
                        refused: None,
                        ..item.clone()
                    },
                );
                let was = read.state;
                // The item as written, with each stopped task link of the record read that the
                // copy lacks or has not stopped (a stop added on the remote after the take), so
                // its task is released too.
                let mut released = remote.item.clone();
                for link in read.before {
                    if link.kind != LinkKind::Task || !link.stopped {
                        continue;
                    }
                    match released
                        .before
                        .iter_mut()
                        .find(|kept| kept.kind == LinkKind::Task && kept.id == link.id)
                    {
                        Some(kept) => kept.stopped = true,
                        None => released.before.push(link),
                    }
                }
                if let Some(rule) = rule {
                    if item.state == ItemState::Exhausted && was != ItemState::Exhausted {
                        exhausted_under(record, item, rule, sequence, &at, &context);
                    }
                    if item.state == ItemState::Done && was != ItemState::Done {
                        requeue_subject(
                            item,
                            record.items.iter_mut().map(|remote| &mut remote.item),
                            Some(rule),
                        );
                    }
                }
                let owes = !record.needs_you.is_empty();
                Ok(Some((released, owes)))
            })
            .await?;
        let Some((released, owes)) = settled else {
            return Ok(false);
        };
        self.release_held_tasks(&released).await;
        if owes && let Err(error) = self.deliver_needs_you(&item.queue).await {
            log::warn!(
                "queues: the needs-you items of {} were not written ({error:#}); the next pass writes them",
                item.queue
            );
        }
        Ok(true)
    }

    /// Writes each needs-you inbox item the record of `queue` owes ([`QueueRecord::needs_you`])
    /// that the inbox does not hold yet, each its own record (`inbox/self-healing-<item id>`)
    /// written only while absent, so a second write of one is a no-op; then clears the marks of
    /// those now known written, in one more swap. A crash or a failed write between the swap that
    /// marked an item and its inbox item leaves the mark, and the next pass (the next settle of
    /// the queue, or a call of this) writes the missing item. Answers how many were written.
    pub async fn deliver_needs_you(&self, queue: &str) -> Result<usize> {
        let Some((rule, project)) = self.repair_rule() else {
            return Ok(0);
        };
        let key = queue_key(queue)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading queue {queue}"))?;
        let record = record_in(&fresh, &key)?;
        if record.needs_you.is_empty() {
            return Ok(0);
        }
        let items: Vec<Item> = record
            .items
            .iter()
            .map(|remote| remote.item.clone())
            .collect();
        let now = self.now_seconds();
        let mut owed: Vec<(RecordKey, String)> = Vec::new();
        for id in &record.needs_you {
            // An item no longer in the record owes nothing; its mark is cleared below.
            let Some(item) = items.iter().find(|item| &item.id == id) else {
                continue;
            };
            match needs_you_key(id) {
                Ok(key) => owed.push((
                    key,
                    needs_you_body(
                        &project,
                        item,
                        &needs_you_text(item, &items),
                        // The retry record is written on the root of the repair chain.
                        root_index(&record, item).map_or(item, |index| &items[index]),
                        now,
                        rule.retry_rounds,
                    ),
                )),
                Err(error) => log::warn!("queues: {error:#}; its mark is cleared"),
            }
        }
        let keys: Vec<RecordKey> = owed.iter().map(|(key, _)| key.clone()).collect();
        let found = if keys.is_empty() {
            Fresh::default()
        } else {
            self.state
                .read_fresh(&keys)
                .await
                .context("reading the needs-you items")?
        };
        let mut written = 0;
        for (key, body) in owed {
            if found.get(&key).is_some() {
                continue;
            }
            let write = RecordWrite {
                key: key.clone(),
                expected: None,
                body: Some(body),
            };
            match self.state.swap(vec![write]).await {
                Ok(_) => written += 1,
                // Another engine wrote it meanwhile.
                Err(StateError::Contention { .. }) => {}
                Err(error) => {
                    return Err(anyhow::Error::new(error)
                        .context(format!("writing the needs-you item {}", key.ref_name())));
                }
            }
        }
        let delivered = record.needs_you;
        self.change(queue, "clearing the needs-you marks of", |record| {
            let before = record.needs_you.len();
            record.needs_you.retain(|id| !delivered.contains(id));
            Ok((record.needs_you.len() != before).then_some(()))
        })
        .await?;
        Ok(written)
    }

    /// Finishes what a crash or a later retry round left undone for the settled fixes of `queue`,
    /// for a pass to call while self-healing is on: releases the tasks each done or closed fix
    /// still holds ([`RemoteQueueStore::release_held_tasks`], which changes nothing for a task
    /// already free), and deletes the needs-you inbox items (`inbox/self-healing-<item id>`) of
    /// each fix a retry round healed, its own and those of the repairs filed for it. Answers how
    /// many inbox items were deleted. An item that fails to delete is left for the next pass.
    pub async fn settle_healed(&self, queue: &str) -> Result<usize> {
        let key = queue_key(queue)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading queue {queue}"))?;
        let items: Vec<Item> = record_in(&fresh, &key)?
            .items
            .into_iter()
            .map(|remote| remote.item)
            .collect();
        self.release_held_of(&items).await;
        let mut healed: Vec<&str> = items
            .iter()
            .filter(|item| {
                item.state == ItemState::Done
                    && item
                        .healing
                        .as_ref()
                        .and_then(|healing| healing.retry.as_ref())
                        .is_some_and(|retry| retry.retried.is_some())
            })
            .map(|item| item.id.as_str())
            .collect();
        let mut at = 0;
        while at < healed.len() {
            let subject = healed[at];
            at += 1;
            for item in &items {
                let of_subject = item
                    .healing
                    .as_ref()
                    .is_some_and(|healing| healing.subject.as_deref() == Some(subject));
                if of_subject && !healed.contains(&item.id.as_str()) {
                    healed.push(item.id.as_str());
                }
            }
        }
        let keys: Vec<RecordKey> = healed
            .iter()
            .filter_map(|id| needs_you_key(id).ok())
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        let found = self
            .state
            .read_fresh(&keys)
            .await
            .context("reading the needs-you items")?;
        let mut deleted = 0;
        for key in keys {
            let Some(record) = found.get(&key) else {
                continue;
            };
            let write = RecordWrite {
                key: key.clone(),
                expected: Some(record.version.clone()),
                body: None,
            };
            match self.state.swap(vec![write]).await {
                Ok(_) => deleted += 1,
                // Changed or deleted meanwhile: the next pass looks again.
                Err(StateError::Contention { .. }) => {}
                Err(error) => {
                    return Err(anyhow::Error::new(error)
                        .context(format!("deleting the needs-you item {}", key.ref_name())));
                }
            }
        }
        Ok(deleted)
    }

    /// Removes from `queue` the settled items that ended more than `keep_seconds` ago, and
    /// answers how many it removed ([`prunable`] says which): nothing is written when none is
    /// due. The tasks the removed fixes still hold are released first.
    pub async fn prune_settled(&self, queue: &str, keep_seconds: u64) -> Result<usize> {
        let key = queue_key(queue)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading queue {queue}"))?;
        let record = record_in(&fresh, &key)?;
        let now = self.now_seconds();
        let due: Vec<Item> = prunable(&record, now, keep_seconds)
            .into_iter()
            .zip(&record.items)
            .filter_map(|(prune, remote)| prune.then(|| remote.item.clone()))
            .collect();
        if due.is_empty() {
            return Ok(0);
        }
        self.release_held_of(&due).await;
        let released: std::collections::HashSet<String> =
            due.iter().map(|item| item.id.clone()).collect();
        let pruned = self
            .change(queue, "pruning", |record| {
                // Only what the first read released: a later read may find more due.
                let drop: Vec<bool> = prunable(record, now, keep_seconds)
                    .into_iter()
                    .zip(&record.items)
                    .map(|(prune, remote)| prune && released.contains(&remote.item.id))
                    .collect();
                let count = drop.iter().filter(|prune| **prune).count();
                let mut flags = drop.into_iter();
                record.items.retain(|_| !flags.next().unwrap_or(false));
                Ok((count > 0).then_some(count))
            })
            .await?;
        Ok(pruned.unwrap_or(0))
    }

    /// Ends the heal claim this engine holds on item `seq` of `queue` (claimed by a heal on
    /// `engine` under run id `run`), in one swap of the record read: `done` makes the item done
    /// (`ended` by `by` with `why`) and releases the tasks it held, otherwise it is open again for
    /// the fix workflow. Stops other engines folded in since the claim are kept. Answers the item
    /// as written, `None` when this engine holds no such claim (ended already, or claimed again by
    /// a later heal), with nothing written.
    pub async fn end_heal(
        &self,
        queue: &str,
        seq: u64,
        engine: &str,
        run: &str,
        done: Option<Ended>,
    ) -> Result<Option<Item>> {
        let ended = self
            .change(queue, "ending a heal of", |record| {
                let Some(remote) = record.items.iter_mut().find(|remote| {
                    remote.item.seq == seq
                        && remote.holder.as_ref() == Some(&self.engine)
                        && holds_heal_claim(&remote.item, engine, run)
                }) else {
                    return Ok(None);
                };
                remote.holder = None;
                remote.run = None;
                end_heal_claim(&mut remote.item, done.clone());
                Ok(Some(remote.item.clone()))
            })
            .await?;
        if let Some(item) = &ended {
            self.release_held_tasks(item).await;
        }
        Ok(ended)
    }

    /// Opens item `seq` of `queue`, which is done, again with one more attempt and a failure
    /// recorded (`why`, by `by`, at `now`), or exhausts it once its attempts reach
    /// `max_attempts` ([`reopen_counted_in`]), in one swap of the record read. After a lost swap
    /// it decides again on the new read, so of two reopens of one done item one counts its
    /// attempt and the other finds the item open and is refused ([`crate::queues::NotDone`]). An
    /// item that is not done, or missing, is refused and nothing is written; a swap that fails
    /// writes nothing and says why.
    #[allow(clippy::too_many_arguments)]
    pub async fn reopen_counted(
        &self,
        queue: &str,
        seq: u64,
        why: &str,
        by: &str,
        limits: QueueLimits,
        max_attempts: u32,
        now: &str,
    ) -> Result<Item> {
        self.change(queue, "reopening an item of", |record| {
            let remote = record
                .items
                .iter_mut()
                .find(|remote| remote.item.seq == seq)
                .with_context(|| format!("queue {queue} has no item {seq}"))?;
            let mut item = remote.item.clone();
            reopen_counted_in(&mut item, why, by, limits, max_attempts, now.to_string())?;
            remote.holder = None;
            remote.run = None;
            remote.item = item.clone();
            Ok(Some(item))
        })
        .await?
        .context("a reopen always writes")
    }

    /// Releases each task that the fix `item` held halted while it worked on it, now that the item
    /// is written settled: for an item with a self-healing record that ended done or closed, every
    /// stopped task it comes before ([`release_held`]). Nothing for any other item. A release that
    /// fails is logged and the item stays settled; the task stays held for a later pass.
    pub async fn release_held_tasks(&self, item: &Item) {
        self.release_held_of(std::slice::from_ref(item)).await;
    }

    /// [`RemoteQueueStore::release_held_tasks`] for many items: the task records of every stopped
    /// link of the settled self-healing items are read in one batch, and only a task still kept
    /// halted and held by its item is released, so tasks freed long ago cost no more reads.
    async fn release_held_of(&self, items: &[Item]) {
        let mut wanted: Vec<(RecordKey, String, String)> = Vec::new();
        for item in items {
            if item.healing.is_none() || !matches!(item.state, ItemState::Done | ItemState::Closed)
            {
                continue;
            }
            let name = bongos_pools_model::links::item_name(item);
            for link in &item.before {
                if link.kind != LinkKind::Task || !link.stopped {
                    continue;
                }
                if let Ok(key) = bongos_lanes::remote_claims::task_key(&TaskId::new(&link.id)) {
                    wanted.push((key, link.id.clone(), name.clone()));
                }
            }
        }
        if wanted.is_empty() {
            return;
        }
        let keys: Vec<RecordKey> = wanted.iter().map(|(key, ..)| key.clone()).collect();
        let found = match self.state.read_fresh(&keys).await {
            Ok(found) => found,
            Err(error) => {
                log::warn!("queues: reading the tasks held by settled fixes: {error:#}");
                return;
            }
        };
        for (key, id, name) in wanted {
            let held = found.get(&key).is_some_and(|record| {
                bongos_lanes::remote_claims::halted_held_by(&record.body, &name)
            });
            if !held {
                continue;
            }
            let task = TaskId::new(&id);
            let released = release_held(
                self.state.as_ref(),
                &task,
                &name,
                self.retry,
                self.waiter.as_ref(),
            )
            .await;
            if let Err(error) = released {
                log::warn!("queues: releasing task {id} held by fix {name}: {error:#}");
            }
        }
    }

    /// Gives item `seq` of `queue` back after the hosted run `run_id` that held it for the engine
    /// `holder` was lost: when the item is claimed by `holder` under that run, the lost run
    /// counts as one failed try (`why`), the item is open again with no holder or run, or
    /// exhausted at `max_attempts` ([`crate::queues::count_failure`]'s rule), in one swap. Answers
    /// whether the item was given back; an item with another holder or run, or not claimed, is
    /// left alone.
    ///
    /// Under self-healing's retries a self-healing item of the fix queue counts the loss as
    /// [`crate::queues::count_end`] does: the leading class word of `why` (as the health pass writes it, read
    /// with [`bongos_hosted::finish::parse_class`] and [`lost_class`]) decides, so a lost runner
    /// or a cancelled job counts no try and a job time limit counts one.
    ///
    /// Under self-healing's repair rule an item of the fix queue exhausted by the give-back is
    /// followed as [`RemoteQueueStore::settle`] follows one: its repair is filed in the same swap,
    /// or its needs-you item is owed and written after it, and while retries are on the root's
    /// retry record is written in that swap too.
    #[allow(clippy::too_many_arguments)]
    pub async fn give_back_lost(
        &self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
        limits: QueueLimits,
        max_attempts: u32,
        now: &str,
    ) -> Result<bool> {
        let repair = self.repair_rule();
        let lost = lost_class_of(why);
        let context = self.retry_context();
        let given = self
            .change(queue, "giving back an item of", |record| {
                let sequence = record.sequence;
                let Some(remote) = record.items.iter_mut().find(|remote| {
                    remote.item.seq == seq
                        && remote.item.state == ItemState::Claimed
                        && remote
                            .holder
                            .as_ref()
                            .is_some_and(|engine| engine.as_str() == holder)
                        && remote.run.as_ref().is_some_and(|run| run.run_id == run_id)
                }) else {
                    return Ok(None);
                };
                remote.holder = None;
                remote.run = None;
                let (kind, bound) = attempt_kind_of(
                    repair.as_ref().map(|(rule, _)| rule),
                    &remote.item,
                    true,
                    None,
                    Some(lost),
                );
                count_end(
                    &mut remote.item,
                    run_id,
                    why.to_string(),
                    kind,
                    limits,
                    max_attempts,
                    bound,
                    self.engine.as_str().to_string(),
                    now.to_string(),
                );
                let item = remote.item.clone();
                if item.state == ItemState::Exhausted
                    && let Some((rule, _)) = repair.as_ref().filter(|(rule, _)| rule.repairs(&item))
                {
                    exhausted_under(record, &item, rule, sequence, now, &context);
                }
                Ok(Some(!record.needs_you.is_empty()))
            })
            .await?;
        let Some(owes) = given else {
            return Ok(false);
        };
        if owes && let Err(error) = self.deliver_needs_you(queue).await {
            log::warn!(
                "queues: the needs-you items of {queue} were not written ({error:#}); the next pass writes them"
            );
        }
        Ok(true)
    }

    /// A person releases item `seq` of `queue`, whoever holds it and stale or not: it is open
    /// again with no holder. Nothing else ever releases an item another engine took. Answers
    /// whether the item was taken to release.
    pub async fn release_by_person(&self, queue: &str, seq: u64) -> Result<bool> {
        let released = self
            .change(queue, "releasing an item of", |record| {
                let Some(remote) = record
                    .items
                    .iter_mut()
                    .find(|remote| remote.item.seq == seq && remote.holder.is_some())
                else {
                    return Ok(None);
                };
                remote.holder = None;
                remote.run = None;
                remote.item.state = ItemState::Open;
                remote.item.claim = None;
                Ok(Some(()))
            })
            .await?;
        Ok(released.is_some())
    }

    /// The items of `queue`, read fresh, that this engine holds under a claim by a heal on
    /// `engine`, oldest first.
    pub async fn heal_claims(&self, queue: &str, engine: &str) -> Result<Vec<Item>> {
        let key = queue_key(queue)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading queue {queue}"))?;
        let mut record = record_in(&fresh, &key)?;
        record.items.sort_by_key(|remote| remote.item.seq);
        Ok(record
            .items
            .into_iter()
            .filter(|remote| {
                remote.holder.as_ref() == Some(&self.engine)
                    && heal_claimed_by(&remote.item, engine)
            })
            .map(|remote| remote.item)
            .collect())
    }

    /// The items of `queue` read fresh, oldest first, each taken item with its holder and marked
    /// stale when its holder's ledger ref has not changed for `lock_expiry_seconds`.
    pub async fn view(&self, queue: &str) -> Result<RemoteQueueView> {
        let key = queue_key(queue)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading queue {queue}"))?;
        let mut record = record_in(&fresh, &key)?;
        record.items.sort_by_key(|remote| remote.item.seq);
        let watch = self.ledgers_of(queue);
        let engines = watch.others(
            record
                .items
                .iter()
                .filter_map(|remote| remote.holder.as_ref()),
        );
        let ledger_keys: Vec<RecordKey> = engines.iter().map(ledger_key).collect();
        let ledgers = if ledger_keys.is_empty() {
            Fresh::default()
        } else {
            self.state
                .read_fresh(&ledger_keys)
                .await
                .with_context(|| format!("reading the ledgers of queue {queue}'s holders"))?
        };
        let now = (self.clock)();
        watch.note(&engines, &ledgers, now);
        Ok(RemoteQueueView {
            name: queue.to_string(),
            sequence: record.sequence,
            items: record
                .items
                .into_iter()
                .map(|remote| ItemView {
                    stale: remote
                        .holder
                        .as_ref()
                        .is_some_and(|holder| watch.is_stale(holder, now)),
                    holder: remote.holder,
                    item: remote.item,
                })
                .collect(),
            provenance: Provenance::Remote { at: now },
        })
    }
}

/// Makes `store` scrub an item's fields with the item scrub of this process: the one set now, and
/// each one [`bongos_lanes::hosted_write_filter::install`] sets later (the observer drops once
/// the store does). A store the scrub does not reach is one built for a test or the desktop.
pub fn follow_item_scrub(store: &Arc<RemoteQueueStore>, cx: &mut gpui::App) {
    use bongos_lanes::hosted_write_filter::{item_scrub, on_item_scrub};
    store.set_item_scrub(item_scrub(cx));
    let store = Arc::downgrade(store);
    on_item_scrub(
        std::rc::Rc::new(move |scrub, _| match store.upgrade() {
            Some(store) => {
                store.set_item_scrub(Some(scrub.clone()));
                true
            }
            None => false,
        }),
        cx,
    );
}
