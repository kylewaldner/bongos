//! The last-fired marks of a project's triggers on a remote authority.
//!
//! When the project's authority writes shared state with compare-and-swap, each trigger's
//! last-fired mark lives on the remote (`trigger/<name>`, [`RecordKey::Trigger`]), so every engine
//! of the project that runs the trigger's timer agrees on which due times have fired.
//!
//! - The mark is swapped before the firing starts ([`RemoteTriggerMarks::fire_due`]): the engine
//!   whose swap wins fires; an engine that finds the due time marked (by a swap that beat its
//!   own, or one from before) skips it. So a timer fires a due time once across engines.
//! - A due time at or before the marked one is never fired again, even when the engine that
//!   marked it stopped before its firing started: a firing is started at most once.
//! - When the mark cannot be swapped (the remote cannot be reached) nothing fires and the error
//!   says why; nothing is marked, so the trigger fires at its next due check.
//! - A mark without a record means the trigger never fired here; the first swap creates the
//!   record at sequence 1, and each swap since carries one more.
//! - A `push` trigger's mark holds the branch tip last fired for, in the same record and the same
//!   swap that claims the firing. The first tip seen is only recorded (nothing fires), a tip the
//!   mark holds fires nothing, and a new tip fires once: the engine whose swap wins fires. The mark
//!   is never cleared. A record written before tips existed has none, and reads as a mark that
//!   holds no tip yet.
//! - The firing of a push trigger is not on the remote, so an engine's swap of the tip
//!   ([`RemoteTriggerMarks::mark_tip`]) leaves a pending claim on the mark (its engine). Once the
//!   engine's own claim of the firing is written ([`crate::Triggers`]), it settles the pending
//!   claim ([`RemoteTriggerMarks::settle_tip`]); when its claim refused, skipped or failed, or the
//!   claim is handed back later, it gives the tip back ([`RemoteTriggerMarks::give_back_tip`]): the
//!   mark holds the tip before it again, so the tip is fired by the next sweep that sees it. A
//!   skipped claim (the run before is still active) is final, as it is locally: the tip is
//!   settled, not given back. A pending claim of another engine for the tip swept fires nothing
//!   here, while that engine's ledger ref still changes; once a sweeping engine has seen it
//!   unchanged for the lock expiry (an engine that stopped between its swap and its settle) the
//!   claim is taken over and fired there. An engine always takes over its own pending claim after
//!   a restart (it stopped before settling it): its own record then says whether the firing was
//!   written. So a tip is never lost; it fires twice only when an engine wrote its firing and
//!   stopped before settling, and stayed away longer than the lock expiry. Only sweeping engines
//!   and a restarted engine take claims over: the dispatcher pass builds its marks afresh for each
//!   dispatch, so it never sees a claim as stale and leaves another engine's pending claim alone.
//! - The dispatcher pass writes its firing record on the remote, in the same swap as the mark
//!   ([`RemoteTriggerMarks::mark_tip_with`], [`RemoteTriggerMarks::mark_with`]), so it leaves no
//!   pending claim: both are written or neither is.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use bongos_project_repo::{
    Decision, Fresh, RecordWrite, RetryWaiter, SharedState, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::remote_ledgers::{LedgerWatch, ledger_key};
use crate::remote_queues::SecondsClock;
use crate::triggers::{parse_stamp, stamp};

/// A push trigger's firing claimed by an engine's swap of the tip and not yet settled by it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTip {
    /// The engine whose swap claimed the firing.
    pub engine: EngineId,
    /// When it claimed it, by its own clock; informational only.
    pub since: u64,
}

/// The body of a trigger's record: the latest due time marked fired, and by which engine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerMark {
    /// The commit position of the record: 1 for the swap that created it, one more for every
    /// swap since.
    pub sequence: u64,
    /// The latest due time marked, a [`stamp`]; a due time at or before it never fires again.
    pub last_slot: String,
    /// The engine whose swap marked it, and so fired it.
    pub engine: EngineId,
    /// When that engine marked it, by its own clock; informational only.
    pub marked_at: u64,
    /// The branch tip a `push` trigger last fired for; absent for a timer's record and for a
    /// record written before tips existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    /// The tip the mark held before `tip`, which a firing given back restores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_tip: Option<String>,
    /// The claim of the firing of `tip` while the engine that claimed it has not settled it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingTip>,
}

impl TriggerMark {
    pub fn last_slot(&self) -> Option<DateTime<Utc>> {
        parse_stamp(&self.last_slot)
    }
}

/// What a swap of a trigger's mark came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkOutcome {
    /// This engine's swap marked the due time: it fires it.
    Won,
    /// The due time was marked already, by `by` at `last_slot`: skip it.
    Skipped { by: EngineId, last_slot: String },
}

/// What a due check of a trigger came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteFire<T> {
    /// This engine marked the due time and its firing ran, answering `T`.
    Fired(T),
    /// Another swap marked the due time; nothing was fired.
    Skipped { by: EngineId },
}

/// What a swap of a push trigger's tip came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipOutcome {
    /// The mark held no tip: this engine's swap recorded `tip` and nothing fires.
    Recorded,
    /// This engine's swap claimed the firing of `tip`, so it fires: it moved the mark from
    /// `previous`, or took over a pending claim of `tip` (its own, or a stale one of another
    /// engine) whose tip before was `previous`.
    Won { previous: String },
    /// The mark holds `tip` already (set by `by`) and no claim of it is pending: nothing fires.
    Unchanged { by: EngineId },
    /// The firing of `tip` is claimed by `by`, which has not settled it and still writes:
    /// nothing fires here.
    Claimed { by: EngineId },
}

/// The record of trigger `name`, or why the name cannot be one.
pub fn trigger_key(name: &str) -> Result<RecordKey> {
    RecordKey::Trigger(name.to_string())
        .validated()
        .map_err(|error| anyhow!("trigger {name} cannot be shared: {error}"))
}

fn mark_in(fresh: &Fresh, key: &RecordKey) -> Result<Option<TriggerMark>> {
    Ok(fresh.get(key).and_then(|record| match toml::from_str(&record.body) {
            Ok(mark) => Some(mark),
            Err(error) => {
                log::warn!(
                    "trigger record {} does not read as a mark; treated as unmarked, the first sighting replaces it: {error}",
                    key.ref_name()
                );
                None
            }
        }))
}

/// The write of `mark` at `key`, at the version `fresh` read.
fn write_of(key: &RecordKey, fresh: &Fresh, mark: &TriggerMark) -> Result<RecordWrite> {
    Ok(RecordWrite {
        key: key.clone(),
        expected: fresh.version(key),
        body: Some(toml::to_string(mark)?),
    })
}

/// The triggers' marks of one engine on a remote authority.
pub struct RemoteTriggerMarks {
    engine: EngineId,
    state: Arc<dyn SharedState>,
    clock: SecondsClock,
    retry: RetryPolicy,
    waiter: Arc<dyn RetryWaiter>,
    /// How long another engine's ledger ref is seen unchanged before its pending claims are
    /// taken over.
    lock_expiry_seconds: u64,
    /// The ledger refs of the engines whose pending claims this reader saw, by trigger.
    ledgers: Mutex<BTreeMap<String, Arc<LedgerWatch>>>,
}

impl RemoteTriggerMarks {
    /// The marks of `engine` over `state`; `clock` is this engine's clock, `waiter` waits between
    /// lost swaps. Another engine's pending claim is stale after
    /// [`crate::DEFAULT_LOCK_EXPIRY_SECONDS`], as its pool holds are.
    pub fn new(
        engine: EngineId,
        state: Arc<dyn SharedState>,
        clock: SecondsClock,
        retry: RetryPolicy,
        waiter: Arc<dyn RetryWaiter>,
    ) -> RemoteTriggerMarks {
        RemoteTriggerMarks {
            engine,
            state,
            clock,
            retry,
            waiter,
            lock_expiry_seconds: crate::DEFAULT_LOCK_EXPIRY_SECONDS,
            ledgers: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn engine(&self) -> &EngineId {
        &self.engine
    }

    fn watch(&self, name: &str) -> Arc<LedgerWatch> {
        self.ledgers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(name.to_string())
            .or_insert_with(|| {
                Arc::new(LedgerWatch::new(
                    self.engine.clone(),
                    self.lock_expiry_seconds,
                ))
            })
            .clone()
    }

    /// Whether `engine`'s pending claim is stale at `now`: its ledger ref (read in `fresh` when
    /// `keys` hold it) has been seen unchanged by this reader for the lock expiry.
    fn is_stale(
        &self,
        watch: &LedgerWatch,
        engine: &EngineId,
        keys: &[RecordKey],
        fresh: &Fresh,
        now: u64,
    ) -> bool {
        if !keys.contains(&ledger_key(engine)) {
            return false;
        }
        watch.note(&BTreeSet::from([engine.clone()]), fresh, now);
        watch.is_stale(engine, now)
    }

    /// The mark of trigger `name`, read fresh; `None` when it never fired.
    pub async fn read(&self, name: &str) -> Result<Option<TriggerMark>> {
        let key = trigger_key(name)?;
        let fresh = self
            .state
            .read_fresh(std::slice::from_ref(&key))
            .await
            .with_context(|| format!("reading the mark of trigger {name}"))?;
        mark_in(&fresh, &key)
    }

    /// Swaps trigger `name`'s mark to `due` unless it is at or after `due` already. A swap lost to
    /// another engine reads again: when that engine marked `due`, this one skips it.
    pub async fn mark(&self, name: &str, due: DateTime<Utc>) -> Result<MarkOutcome> {
        self.mark_with(name, due, Vec::new()).await
    }

    /// [`RemoteTriggerMarks::mark`] that writes `writes` (the pass's firing record) in the same
    /// swap, only when the swap marks `due`: both are written or neither is.
    pub async fn mark_with(
        &self,
        name: &str,
        due: DateTime<Utc>,
        writes: Vec<RecordWrite>,
    ) -> Result<MarkOutcome> {
        let key = trigger_key(name)?;
        let keys = [key.clone()];
        let slot = stamp(&due);
        let marked_at = (self.clock)();
        let mut failed = None;
        let mut skipped = None;
        let outcome = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| {
                let mark = match mark_in(fresh, &key) {
                    Ok(mark) => mark,
                    Err(error) => {
                        failed = Some(error);
                        return Decision::GiveUp;
                    }
                };
                if let Some(mark) = &mark
                    && mark.last_slot().is_none_or(|last| last >= due)
                {
                    skipped = Some(MarkOutcome::Skipped {
                        by: mark.engine.clone(),
                        last_slot: mark.last_slot.clone(),
                    });
                    return Decision::GiveUp;
                }
                let next = TriggerMark {
                    sequence: mark.as_ref().map_or(0, |mark| mark.sequence) + 1,
                    last_slot: slot.clone(),
                    engine: self.engine.clone(),
                    marked_at,
                    tip: mark.as_ref().and_then(|mark| mark.tip.clone()),
                    previous_tip: mark.as_ref().and_then(|mark| mark.previous_tip.clone()),
                    pending: mark.and_then(|mark| mark.pending),
                };
                match write_of(&key, fresh, &next) {
                    Ok(write) => Decision::Writes(
                        std::iter::once(write)
                            .chain(writes.iter().cloned())
                            .collect(),
                    ),
                    Err(error) => {
                        failed = Some(error);
                        Decision::GiveUp
                    }
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("marking trigger {name} fired at {slot}"))?;
        if let Some(error) = failed {
            return Err(error);
        }
        match outcome {
            SwapOutcome::Written(_) => Ok(MarkOutcome::Won),
            SwapOutcome::GaveUp => skipped.context("the mark was never read"),
        }
    }

    /// Swaps push trigger `name`'s mark to `tip` unless it holds `tip` already, leaving this
    /// engine's pending claim of the firing on it when the swap claims one ([`TipOutcome::Won`]):
    /// the engine settles it ([`RemoteTriggerMarks::settle_tip`]) once its own claim of the
    /// firing is written, or gives it back ([`RemoteTriggerMarks::give_back_tip`]). A swap lost
    /// to another engine reads again: when that engine marked `tip`, this one does nothing.
    pub async fn mark_tip(&self, name: &str, tip: &str) -> Result<TipOutcome> {
        self.swap_tip(name, tip, None).await
    }

    /// [`RemoteTriggerMarks::mark_tip`] that writes `writes` (the pass's firing record) in the
    /// same swap, only when the swap claims the firing, and leaves no pending claim: the mark and
    /// the firing are written together or neither is.
    pub async fn mark_tip_with(
        &self,
        name: &str,
        tip: &str,
        writes: Vec<RecordWrite>,
    ) -> Result<TipOutcome> {
        self.swap_tip(name, tip, Some(writes)).await
    }

    /// The swap of [`RemoteTriggerMarks::mark_tip`] (`writes` is `None`: the claim is left
    /// pending) and of [`RemoteTriggerMarks::mark_tip_with`].
    async fn swap_tip(
        &self,
        name: &str,
        tip: &str,
        writes: Option<Vec<RecordWrite>>,
    ) -> Result<TipOutcome> {
        let key = trigger_key(name)?;
        let marked_at = (self.clock)();
        let marked = DateTime::<Utc>::from_timestamp(marked_at as i64, 0).unwrap_or_default();
        // Another engine's pending claim is judged by its ledger ref, read with the mark.
        let claimant = self
            .read(name)
            .await?
            .and_then(|mark| mark.pending)
            .map(|pending| pending.engine)
            .filter(|engine| *engine != self.engine);
        let mut keys = vec![key.clone()];
        keys.extend(claimant.iter().map(ledger_key));
        let watch = self.watch(name);
        let mut failed = None;
        let mut outcome = None;
        let written = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| {
                let mark = match mark_in(fresh, &key) {
                    Ok(mark) => mark,
                    Err(error) => {
                        failed = Some(error);
                        return Decision::GiveUp;
                    }
                };
                let mut previous = mark.as_ref().and_then(|mark| mark.tip.clone());
                if let Some(mark) = &mark
                    && mark.tip.as_deref() == Some(tip)
                {
                    match &mark.pending {
                        None => {
                            outcome = Some(TipOutcome::Unchanged {
                                by: mark.engine.clone(),
                            });
                            return Decision::GiveUp;
                        }
                        Some(pending)
                            if pending.engine != self.engine
                                && !self.is_stale(
                                    &watch,
                                    &pending.engine,
                                    &keys,
                                    fresh,
                                    marked_at,
                                ) =>
                        {
                            outcome = Some(TipOutcome::Claimed {
                                by: pending.engine.clone(),
                            });
                            return Decision::GiveUp;
                        }
                        // Its own claim, or a stale one, is taken over with the tip before it.
                        Some(_) => previous = mark.previous_tip.clone(),
                    }
                }
                let won = previous.is_some();
                outcome = Some(match &previous {
                    Some(previous) => TipOutcome::Won {
                        previous: previous.clone(),
                    },
                    None => TipOutcome::Recorded,
                });
                let next = TriggerMark {
                    sequence: mark.as_ref().map_or(0, |mark| mark.sequence) + 1,
                    last_slot: mark
                        .map(|mark| mark.last_slot)
                        .unwrap_or_else(|| stamp(&marked)),
                    engine: self.engine.clone(),
                    marked_at,
                    tip: Some(tip.to_string()),
                    previous_tip: previous,
                    pending: (won && writes.is_none()).then(|| PendingTip {
                        engine: self.engine.clone(),
                        since: marked_at,
                    }),
                };
                match write_of(&key, fresh, &next) {
                    Ok(write) => {
                        let mut all = vec![write];
                        if won {
                            all.extend(writes.iter().flatten().cloned());
                        }
                        Decision::Writes(all)
                    }
                    Err(error) => {
                        failed = Some(error);
                        Decision::GiveUp
                    }
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("marking trigger {name} at tip {tip}"))?;
        if let Some(error) = failed {
            return Err(error);
        }
        let outcome = outcome.context("the mark was never read")?;
        match (written, &outcome) {
            (SwapOutcome::Written(_), _)
            | (SwapOutcome::GaveUp, TipOutcome::Unchanged { .. } | TipOutcome::Claimed { .. }) => {
                Ok(outcome)
            }
            (SwapOutcome::GaveUp, _) => Err(anyhow!("the mark of trigger {name} was not written")),
        }
    }

    /// Swaps trigger `name`'s mark to what `change` makes of it. `Ok(false)` when there is no
    /// mark or `change` keeps it as it is (`None`).
    async fn change(
        &self,
        name: &str,
        what: &str,
        mut change: impl FnMut(TriggerMark) -> Option<TriggerMark>,
    ) -> Result<bool> {
        let key = trigger_key(name)?;
        let keys = [key.clone()];
        let mut failed = None;
        let written = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| {
                let mark = match mark_in(fresh, &key) {
                    Ok(Some(mark)) => mark,
                    Ok(None) => return Decision::GiveUp,
                    Err(error) => {
                        failed = Some(error);
                        return Decision::GiveUp;
                    }
                };
                let sequence = mark.sequence + 1;
                let Some(mut next) = change(mark) else {
                    return Decision::GiveUp;
                };
                next.sequence = sequence;
                match write_of(&key, fresh, &next) {
                    Ok(write) => Decision::Writes(vec![write]),
                    Err(error) => {
                        failed = Some(error);
                        Decision::GiveUp
                    }
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("{what} of trigger {name}"))?;
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(matches!(written, SwapOutcome::Written(_)))
    }

    /// Settles this engine's pending claim of the firing of `tip` once its own claim is written:
    /// the mark keeps the tip. `Ok(false)` when the mark holds no such claim (another engine took
    /// it over, or a newer tip moved the mark).
    pub async fn settle_tip(&self, name: &str, tip: &str) -> Result<bool> {
        let marked_at = (self.clock)();
        self.change(name, "settling the firing", |mut mark| {
            let ours = mark.tip.as_deref() == Some(tip)
                && mark
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.engine == self.engine);
            ours.then(|| {
                mark.pending = None;
                mark.marked_at = marked_at;
                mark
            })
        })
        .await
    }

    /// Gives back this engine's firing of `tip`, pending or settled (its own claim refused,
    /// skipped or failed, or was handed back): the mark holds the tip before it again, so the
    /// next sweep that sees `tip` fires it. `Ok(false)` when the mark is no longer this engine's
    /// claim of `tip` (another engine took it over, or a newer tip moved the mark).
    pub async fn give_back_tip(&self, name: &str, tip: &str) -> Result<bool> {
        let marked_at = (self.clock)();
        self.change(name, "giving back the firing", |mut mark| {
            let ours = mark.tip.as_deref() == Some(tip)
                && mark.engine == self.engine
                && mark
                    .pending
                    .as_ref()
                    .is_none_or(|pending| pending.engine == self.engine)
                && mark.previous_tip.is_some();
            ours.then(|| {
                mark.tip = mark.previous_tip.take();
                mark.pending = None;
                mark.marked_at = marked_at;
                mark
            })
        })
        .await
    }

    /// The due check of trigger `name` at `due`: marks it first, then runs `fire` only when this
    /// engine's swap won. When the mark cannot be swapped `fire` never runs.
    pub async fn fire_due<T, F>(
        &self,
        name: &str,
        due: DateTime<Utc>,
        fire: impl FnOnce() -> F,
    ) -> Result<RemoteFire<T>>
    where
        F: Future<Output = T>,
    {
        match self.mark(name, due).await? {
            MarkOutcome::Won => Ok(RemoteFire::Fired(fire().await)),
            MarkOutcome::Skipped { by, .. } => Ok(RemoteFire::Skipped { by }),
        }
    }
}
