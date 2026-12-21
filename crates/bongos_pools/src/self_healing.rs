//! The fix-queue sink: where a stopped hosted run is filed so a repair run takes it.
//!
//! [`PoolsStopSink`] implements [`StopSink`] over the project's [`Queues`] for the one queue the
//! hosted setting `[self_healing] queue` names. A stop is one push through the de-duplicating
//! path, so two stops with one signature (on this runner or two) become one item with two stops;
//! nothing else is written. The push stamps come from the queues' own clock.

use std::collections::BTreeMap;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::healing::{Filed, StopFacts, StopSink};

use crate::queue_links::Links;
use crate::queues::{HealSeed, PushRefused, Pushed, Queues};

/// Who the sink pushes as.
const FILED_BY: &str = "self-healing";
/// The field the fix queue de-duplicates its stops on.
const DEDUPE_FIELD: &str = "signature";
/// The refusal of a queue that does not de-duplicate on the stop's signature.
pub const DEDUPE_REQUIRED: &str = "the fix queue must declare dedupe = \"signature\"";
/// How deep a stop's own repair is (a repair of a repair is 2).
const STOP_DEPTH: u32 = 1;

/// Files stops as items of the fix queue.
pub struct PoolsStopSink {
    queues: Queues,
    queue: String,
}

impl PoolsStopSink {
    /// A sink filing in `queue` over `queues`, which keep the newest `stops_kept` stops of an item.
    pub fn new(queues: Queues, queue: impl Into<String>, stops_kept: u32) -> PoolsStopSink {
        let kept = usize::try_from(stops_kept).unwrap_or(usize::MAX);
        PoolsStopSink {
            queues: queues.with_stops_kept(kept),
            queue: queue.into(),
        }
    }

    /// The sink of the settings `settings`: `None` while self-healing is off or names no queue.
    pub fn from_settings(queues: Queues, settings: &SelfHealing) -> Option<PoolsStopSink> {
        if !settings.enabled {
            return None;
        }
        let queue = settings.queue.as_deref()?;
        Some(PoolsStopSink::new(queues, queue, settings.stops_kept))
    }

    /// The fields of the item a stop is filed as (D3): those the stop knows.
    fn fields(stop: &StopFacts) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        for (name, value) in [
            ("run", stop.run.as_deref()),
            ("workflow", stop.workflow.as_deref()),
            ("task", stop.task.as_deref()),
            ("reason", Some(stop.reason.as_str())),
            ("class", Some(stop.class.as_str())),
            ("evidence", stop.evidence.as_deref()),
        ] {
            if let Some(value) = value {
                fields.insert(name.to_string(), value.to_string());
            }
        }
        fields.insert(DEDUPE_FIELD.to_string(), stop.signature());
        fields
    }

    /// Files `stop`: one push, folded into the live item of its signature when there is one. On a
    /// remote authority the push is one swap, so a loser of the swap folds into the winner's item.
    pub async fn file_stop(&self, stop: &StopFacts) -> Result<Filed, String> {
        let declared = self
            .queues
            .dedupe_field(&self.queue)
            .map_err(|refused| refused.to_string())?;
        if declared.as_deref() != Some(DEDUPE_FIELD) {
            return Err(DEDUPE_REQUIRED.to_string());
        }
        let person = stop.person_must_act();
        let links = Links {
            before: stop.task.iter().cloned().collect(),
            after: Vec::new(),
            stopped: true,
        };
        let seed = HealSeed {
            depth: STOP_DEPTH,
            person,
        };
        let pushed = self
            .queues
            .push_shared_seeded(
                &self.queue,
                Self::fields(stop),
                None,
                links,
                FILED_BY,
                Some(seed),
            )
            .await
            .map_err(|refused: PushRefused| refused.to_string())?;
        Ok(self.filed(&pushed, person.is_some()))
    }

    fn filed(&self, pushed: &Pushed, person: bool) -> Filed {
        let item = &pushed.item;
        let stops = item.healing.as_ref().map_or(1, |healing| healing.count);
        Filed {
            id: format!("{}#{}.{stops}", item.queue, item.seq),
            item: format!("{}#{}", item.queue, item.seq),
            new: !pushed.folded,
            person,
            stops,
        }
    }
}

/// Blocks until the stop is filed, so a caller must not invoke it on the UI thread when the queue
/// is on a remote authority; use [`PoolsStopSink::file_stop`] off-thread there.
impl StopSink for PoolsStopSink {
    fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
        smol::block_on(self.file_stop(stop))
    }
}

/// The sink to file stops through under `settings`: `None` while self-healing is off (then
/// `queues` is not even asked for), or when the queues are not ready. It is `Send`, so a
/// give-back running on a thread of its own can file through it.
pub fn stop_sink_for(
    settings: &SelfHealing,
    queues: impl FnOnce() -> Option<Queues>,
) -> Option<Box<dyn StopSink + Send>> {
    if !settings.enabled {
        return None;
    }
    PoolsStopSink::from_settings(queues()?, settings)
        .map(|sink| Box::new(sink) as Box<dyn StopSink + Send>)
}
