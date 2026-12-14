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
                    sequence: mark.map_or(0, |mark| mark.sequence) + 1,
                    last_slot: slot.clone(),
                    engine: self.engine.clone(),
                    marked_at,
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
