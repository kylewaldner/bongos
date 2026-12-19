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
//! - A `push` trigger's mark holds the branch tip last fired for ([`RemoteTriggerMarks::fire_tip`]),
//!   in the same record and the same swap that claims the firing. The first tip seen is only
//!   recorded (nothing fires), a tip the mark holds fires nothing, and a new tip fires once: the
//!   engine whose swap wins fires. The mark is never cleared. A record written before tips existed
//!   has none, and reads as a mark that holds no tip yet.

use std::future::Future;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use bongos_project_repo::{
    Decision, Fresh, RecordWrite, RetryWaiter, SharedState, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::remote_queues::SecondsClock;
use crate::triggers::{parse_stamp, stamp};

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
    /// The mark held a tip other than `tip`: this engine's swap moved it, so it fires.
    Won { previous: String },
    /// The mark holds `tip` already (set by `by`): nothing fires.
    Unchanged { by: EngineId },
}

/// What a sweep of a push trigger came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTip<T> {
    /// The first tip seen was recorded; nothing was fired.
    Recorded,
    /// This engine moved the tip and its firing ran, answering `T`.
    Fired(T),
    /// The tip was marked already, by `by`; nothing was fired.
    Unchanged { by: EngineId },
}

/// The record of trigger `name`, or why the name cannot be one.
pub fn trigger_key(name: &str) -> Result<RecordKey> {
    RecordKey::Trigger(name.to_string())
        .validated()
        .map_err(|error| anyhow!("trigger {name} cannot be shared: {error}"))
}

fn mark_in(fresh: &Fresh, key: &RecordKey) -> Result<Option<TriggerMark>> {
    fresh
        .get(key)
        .map(|record| {
            toml::from_str(&record.body)
                .with_context(|| format!("reading the record {}", key.ref_name()))
        })
        .transpose()
}

/// The triggers' marks of one engine on a remote authority.
pub struct RemoteTriggerMarks {
    engine: EngineId,
    state: Arc<dyn SharedState>,
    clock: SecondsClock,
    retry: RetryPolicy,
    waiter: Arc<dyn RetryWaiter>,
}

impl RemoteTriggerMarks {
    /// The marks of `engine` over `state`; `clock` is this engine's clock, `waiter` waits between
    /// lost swaps.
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
        }
    }

    pub fn engine(&self) -> &EngineId {
        &self.engine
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
                    tip: mark.and_then(|mark| mark.tip),
                };
                match toml::to_string(&next) {
                    Ok(body) => Decision::Writes(vec![RecordWrite {
                        key: key.clone(),
                        expected: fresh.version(&key),
                        body: Some(body),
                    }]),
                    Err(error) => {
                        failed = Some(anyhow::Error::new(error));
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

    /// Swaps push trigger `name`'s mark to `tip` unless it holds `tip` already. A swap lost to
    /// another engine reads again: when that engine marked `tip`, this one does nothing.
    pub async fn mark_tip(&self, name: &str, tip: &str) -> Result<TipOutcome> {
        let key = trigger_key(name)?;
        let keys = [key.clone()];
        let marked_at = (self.clock)();
        let marked = DateTime::<Utc>::from_timestamp(marked_at as i64, 0).unwrap_or_default();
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
                if let Some(mark) = &mark
                    && mark.tip.as_deref() == Some(tip)
                {
                    outcome = Some(TipOutcome::Unchanged {
                        by: mark.engine.clone(),
                    });
                    return Decision::GiveUp;
                }
                let previous = mark.as_ref().and_then(|mark| mark.tip.clone());
                let next = TriggerMark {
                    sequence: mark.as_ref().map_or(0, |mark| mark.sequence) + 1,
                    last_slot: mark
                        .map(|mark| mark.last_slot)
                        .unwrap_or_else(|| stamp(&marked)),
                    engine: self.engine.clone(),
                    marked_at,
                    tip: Some(tip.to_string()),
                };
                outcome = Some(match previous {
                    Some(previous) => TipOutcome::Won { previous },
                    None => TipOutcome::Recorded,
                });
                match toml::to_string(&next) {
                    Ok(body) => Decision::Writes(vec![RecordWrite {
                        key: key.clone(),
                        expected: fresh.version(&key),
                        body: Some(body),
                    }]),
                    Err(error) => {
                        failed = Some(anyhow::Error::new(error));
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
            (SwapOutcome::Written(_), _) | (SwapOutcome::GaveUp, TipOutcome::Unchanged { .. }) => {
                Ok(outcome)
            }
            (SwapOutcome::GaveUp, _) => Err(anyhow!("the mark of trigger {name} was not written")),
        }
    }

    /// The sweep of push trigger `name` that sees `tip`: marks it first, then runs `fire` only
    /// when this engine's swap moved the mark from another tip. The first tip is only recorded.
    /// When the mark cannot be swapped `fire` never runs and nothing is marked.
    pub async fn fire_tip<T, F>(
        &self,
        name: &str,
        tip: &str,
        fire: impl FnOnce() -> F,
    ) -> Result<RemoteTip<T>>
    where
        F: Future<Output = T>,
    {
        match self.mark_tip(name, tip).await? {
            TipOutcome::Recorded => Ok(RemoteTip::Recorded),
            TipOutcome::Won { .. } => Ok(RemoteTip::Fired(fire().await)),
            TipOutcome::Unchanged { by } => Ok(RemoteTip::Unchanged { by }),
        }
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
