//! The fix-queue sink: where a stopped hosted run is filed so a repair run takes it.
//!
//! [`PoolsStopSink`] implements [`StopSink`] over the project's [`Queues`] for the one queue the
//! hosted setting `[self_healing] queue` names. A stop is one push through the de-duplicating
//! path, so two stops with one signature (on this runner or two) become one item with two stops;
//! nothing else is written. The push stamps come from the queues' own clock.

use std::collections::BTreeMap;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::healing::{Filed, HealBegin, HealBudget, StopFacts, StopSink};

use crate::queue_links::Links;
use crate::queues::{HealBid, HealSeed, HealVerdict, PushRefused, Pushed, Queues};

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
        let pushed = self.push(stop, None).await?;
        Ok(self.filed(&pushed, stop.person_must_act().is_some()))
    }

    /// The push that files `stop`, beginning the heal `heal` in its write when given.
    async fn push(&self, stop: &StopFacts, heal: Option<HealBid<'_>>) -> Result<Pushed, String> {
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
        self.queues
            .push_shared_bidding(
                &self.queue,
                Self::fields(stop),
                None,
                links,
                FILED_BY,
                Some(seed),
                heal,
            )
            .await
            .map_err(|refused: PushRefused| refused.to_string())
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

/// The bound on the heals of a stop, kept on its item of the fix queue: [`HealBudget`] over the
/// project's [`Queues`] for the queue `[self_healing] queue` names, with `[self_healing]
/// max_heals`. A begin is the stop sink's push with the heal's count and claim in its one write
/// (a local transaction, or one swap of the queue's record decided again after a lost swap), so
/// every engine over the same queues counts the same heals.
pub struct PoolsHealBudget {
    sink: PoolsStopSink,
    max_heals: u32,
    /// The engine heal claims are made for: only it settles or releases them.
    engine: String,
}

impl PoolsHealBudget {
    /// A budget of `max_heals` heals per item of `queue` over `queues`, claiming for `engine`.
    pub fn new(
        queues: Queues,
        queue: impl Into<String>,
        stops_kept: u32,
        max_heals: u32,
        engine: impl Into<String>,
    ) -> PoolsHealBudget {
        PoolsHealBudget {
            sink: PoolsStopSink::new(queues, queue, stops_kept),
            max_heals,
            engine: engine.into(),
        }
    }

    /// The budget of `settings` for `engine`: `None` while self-healing is off or names no queue.
    pub fn from_settings(
        queues: Queues,
        settings: &SelfHealing,
        engine: impl Into<String>,
    ) -> Option<PoolsHealBudget> {
        if !settings.enabled {
            return None;
        }
        let queue = settings.queue.as_deref()?;
        Some(PoolsHealBudget::new(
            queues,
            queue,
            settings.stops_kept,
            settings.max_heals,
            engine,
        ))
    }

    /// Files `stop` and, in the same write, counts a heal on its item and claims the item for
    /// this engine while fewer than `max_heals` heals were counted and nobody holds it.
    pub async fn begin(&self, stop: &StopFacts) -> Result<HealBegin, String> {
        let run = format!("heal-{}", bongos_work_model::new_id());
        let bid = HealBid {
            engine: &self.engine,
            run: &run,
            max_heals: self.max_heals,
        };
        let pushed = self.sink.push(stop, Some(bid)).await?;
        let item = &pushed.item;
        let name = format!("{}#{}", item.queue, item.seq);
        let heals = item.healing.as_ref().map_or(0, |healing| healing.heals);
        Ok(match bid.verdict_of(item) {
            HealVerdict::Allowed => HealBegin::Allowed { item: name, heals },
            HealVerdict::Spent => HealBegin::Spent { item: name, heals },
            HealVerdict::Held => HealBegin::Held { item: name, heals },
        })
    }

    /// Ends this engine's heal claim on `item` (`queue#seq`): done when `healed`, else open
    /// again for the fix workflow. An item no heal of this engine claims (ended already) is left
    /// as it is.
    pub async fn end(&self, item: &str, healed: bool) -> Result<(), String> {
        let seq = item
            .strip_prefix(&format!("{}#", self.sink.queue))
            .and_then(|seq| seq.parse::<u64>().ok())
            .ok_or_else(|| format!("{item} is not an item of the fix queue {}", self.sink.queue))?;
        self.sink
            .queues
            .end_heal(&self.sink.queue, seq, &self.engine, healed)
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(())
    }
}

/// Blocks until the queue is written, so a caller must not invoke it on the UI thread when the
/// queue is on a remote authority.
impl HealBudget for PoolsHealBudget {
    fn begin_heal(&mut self, stop: &StopFacts) -> Result<HealBegin, String> {
        smol::block_on(self.begin(stop))
    }

    fn settle(&mut self, item: &str) -> Result<(), String> {
        smol::block_on(self.end(item, true))
    }

    fn release(&mut self, item: &str) -> Result<(), String> {
        smol::block_on(self.end(item, false))
    }
}

/// The engine a project's heal claims are made for: the remote authority's engine id while the
/// queues are on one, else this process (one writer holds a local store).
pub fn heal_engine(queues: &Queues) -> String {
    queues
        .remote_engine()
        .unwrap_or_else(|| LOCAL_ENGINE.to_string())
}

/// The engine of heal claims on a local store.
const LOCAL_ENGINE: &str = "local";

/// The budget heals are bounded by under `settings`: `None` while self-healing is off (then
/// `queues` is not even asked for), or when the queues are not ready. It is `Send`, so a heal
/// coordinator on a thread of its own can begin and end heals through it.
pub fn heal_budget_for(
    settings: &SelfHealing,
    queues: impl FnOnce() -> Option<Queues>,
) -> Option<Box<dyn HealBudget + Send>> {
    if !settings.enabled {
        return None;
    }
    let queues = queues()?;
    let engine = heal_engine(&queues);
    PoolsHealBudget::from_settings(queues, settings, engine)
        .map(|budget| Box::new(budget) as Box<dyn HealBudget + Send>)
}
