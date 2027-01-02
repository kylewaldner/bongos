//! The fix-queue sink: where a stopped hosted run is filed so a repair run takes it.
//!
//! [`PoolsStopSink`] implements [`StopSink`] over the project's [`Queues`] for the one queue the
//! hosted setting `[self_healing] queue` names. A stop is one push through the de-duplicating
//! path, so two stops with one signature (on this runner or two) become one item with two stops;
//! nothing else is written. The push stamps come from the queues' own clock.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::healing::{
    Filed, HealBegin, HealBudget, HealClaim, NoStopTriggers, StopFacts, StopFired, StopSink,
    StopTriggers,
};

use crate::queue_links::Links;
use crate::queues::{HealBid, HealSeed, HealVerdict, PushRefused, Pushed, Queues};
use crate::scope_facts::{scope_links, stop_scope};

/// Who the sink pushes as.
const FILED_BY: &str = "self-healing";
/// The field the fix queue de-duplicates its stops on.
const DEDUPE_FIELD: &str = "signature";
/// The refusal of a queue that does not de-duplicate on the stop's signature.
pub const DEDUPE_REQUIRED: &str = "the fix queue must declare dedupe = \"signature\"";
/// The most bytes of the `failing_tests` field, as JSON (a record's fields hold 4096 in all).
const TESTS_FIELD_BYTES: usize = 2500;
/// Room kept inside [`TESTS_FIELD_BYTES`] for the closing `\nand N more` line (N up to 10 digits).
const MORE_LINE_BYTES: usize = 24;
/// How deep a stop's own repair is (a repair of a repair is 2).
const STOP_DEPTH: u32 = 1;

/// Files stops as items of the fix queue.
pub struct PoolsStopSink {
    queues: Queues,
    queue: String,
    /// The hosted setting `approvals.unattended`: a question with no default is then not
    /// person-only.
    unattended_approvals: bool,
    /// `SelfHealing::branch_fix_on()`: a fix continues on the task branch a stop left behind.
    branch_fix: bool,
    /// The hosted setting `self_healing.evidence_value_kib`: the most KiB of `failing_output`.
    evidence_value_kib: u32,
}

impl PoolsStopSink {
    /// A sink filing in `queue` over `queues`, which keep the newest `stops_kept` stops of an item.
    pub fn new(queues: Queues, queue: impl Into<String>, stops_kept: u32) -> PoolsStopSink {
        let kept = usize::try_from(stops_kept).unwrap_or(usize::MAX);
        PoolsStopSink {
            queues: queues.with_stops_kept(kept),
            queue: queue.into(),
            unattended_approvals: false,
            branch_fix: false,
            evidence_value_kib: SelfHealing::default().evidence_value_kib,
        }
    }

    /// The same sink, told whether the hosted setting `approvals.unattended` is on.
    pub fn with_unattended_approvals(mut self, unattended_approvals: bool) -> PoolsStopSink {
        self.unattended_approvals = unattended_approvals;
        self
    }

    /// The same sink, told whether fixes continue on task branches (`branch_fix_on()`) and how
    /// many KiB of a stop's failing output its item keeps (`evidence_value_kib`).
    pub fn with_branch_fix(mut self, branch_fix: bool, evidence_value_kib: u32) -> PoolsStopSink {
        self.branch_fix = branch_fix;
        self.evidence_value_kib = evidence_value_kib;
        self
    }

    /// The sink `settings` make for `queue` over `queues`.
    fn of_settings(
        queues: Queues,
        queue: &str,
        settings: &SelfHealing,
        unattended_approvals: bool,
    ) -> PoolsStopSink {
        PoolsStopSink::new(queues, queue, settings.stops_kept)
            .with_unattended_approvals(unattended_approvals)
            .with_branch_fix(settings.branch_fix_on(), settings.evidence_value_kib)
    }

    /// The branch rule: fixes continue on task branches, and the queues are on a remote
    /// authority (a local store or a project of local lanes only files as before).
    fn branch_rule(&self) -> bool {
        self.branch_fix && self.queues.remote_engine().is_some()
    }

    /// The sink of the settings `settings`: `None` while self-healing is off or names no queue.
    pub fn from_settings(
        queues: Queues,
        settings: &SelfHealing,
        unattended_approvals: bool,
    ) -> Option<PoolsStopSink> {
        if !settings.enabled {
            return None;
        }
        let queue = settings.queue.as_deref()?;
        Some(PoolsStopSink::of_settings(
            queues,
            queue,
            settings,
            unattended_approvals,
        ))
    }

    /// The fields of the item a stop is filed as (D3): those the stop knows.
    pub(crate) fn fields(stop: &StopFacts) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        for (name, value) in [
            ("run", stop.run.as_deref()),
            ("workflow", stop.workflow.as_deref()),
            ("task", stop.task.as_deref()),
            ("reason", Some(stop.reason.as_str())),
            ("class", Some(stop.class.as_str())),
            ("evidence", stop.evidence.as_deref()),
            ("run_name", stop.extra.run_name.as_deref()),
        ] {
            if let Some(value) = value {
                fields.insert(name.to_string(), value.to_string());
            }
        }
        if let Some(tests) = Self::failing_tests(stop) {
            fields.insert("failing_tests".to_string(), tests);
        }
        fields.insert(DEDUPE_FIELD.to_string(), stop.signature());
        fields
    }

    /// The fields of the item this sink files `stop` as: [`PoolsStopSink::fields`] and, under the
    /// branch rule, the stop's task branch (`branch`, `snapshot`, `node`) and its `failing_output`
    /// cut to `evidence_value_kib` KiB, each only when the queue declares it (so a fix queue
    /// declared before these fields still takes the stop).
    fn fields_of(&self, stop: &StopFacts) -> BTreeMap<String, String> {
        let mut fields = Self::fields(stop);
        if !self.branch_rule() {
            return fields;
        }
        for (name, value) in Self::branch_fields(stop, self.evidence_value_kib) {
            if self.queues.declares_field(&self.queue, &name) {
                fields.insert(name, value);
            }
        }
        fields
    }

    /// The branch fields of `stop`, with `failing_output` cut to `evidence_value_kib` KiB.
    pub(crate) fn branch_fields(
        stop: &StopFacts,
        evidence_value_kib: u32,
    ) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        if let Some(branch) = &stop.extra.branch {
            for (name, value) in [
                ("branch", Some(branch.branch.as_str())),
                ("snapshot", branch.snapshot.as_deref()),
                ("node", branch.node.as_deref()),
            ] {
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    fields.insert(name.to_string(), value.to_string());
                }
            }
        }
        if let Some(output) = stop.extra.failing_output.as_deref() {
            let bound = usize::try_from(evidence_value_kib)
                .unwrap_or(usize::MAX)
                .saturating_mul(1024);
            fields.insert(
                "failing_output".to_string(),
                cut_on_char(output, bound).to_string(),
            );
        }
        fields
    }

    /// The `failing_tests` field: the test lines one per line, then `and N more` for the lines
    /// left out. Whole trailing lines move into that count so the field stays within
    /// [`TESTS_FIELD_BYTES`] as JSON, well inside the size limit of a record.
    fn failing_tests(stop: &StopFacts) -> Option<String> {
        let extra = &stop.extra;
        if extra.tests.is_empty() && extra.tests_more == 0 {
            return None;
        }
        let mut text = String::new();
        let mut used = 0usize;
        let mut kept = 0usize;
        for line in &extra.tests {
            // The line as JSON (quotes dropped), plus its separator `\n`.
            let size =
                serde_json::to_string(line).map_or(line.len() * 6, |json| json.len() - 2) + 2;
            if used + size > TESTS_FIELD_BYTES - MORE_LINE_BYTES {
                break;
            }
            used += size;
            kept += 1;
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
        let more = extra.tests_more as usize + (extra.tests.len() - kept);
        if more > 0 {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("and {more} more"));
        }
        Some(text)
    }

    /// Files `stop`: one push, folded into the live item of its signature when there is one. On a
    /// remote authority the push is one swap, so a loser of the swap folds into the winner's item.
    pub async fn file_stop(&self, stop: &StopFacts) -> Result<Filed, String> {
        let pushed = self.push(stop, None).await?;
        Ok(self.filed(
            &pushed,
            stop.person_must_act(self.unattended_approvals).is_some(),
        ))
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
        let person = stop.person_must_act(self.unattended_approvals);
        let mut links = Links {
            before: stop.task.iter().cloned().collect(),
            after: Vec::new(),
            stopped: true,
            ..Links::default()
        };
        if self.queues.fix_scope_on() {
            let facts = self.queues.scope_facts();
            let graph_open = self.queues.task_graph().is_some();
            scope_links(
                &mut links,
                stop_scope(facts.as_ref(), stop.task.as_deref(), graph_open),
            );
        }
        let branch = if self.branch_rule() {
            stop.extra.branch.as_ref()
        } else {
            None
        };
        let seed = HealSeed {
            depth: STOP_DEPTH,
            person,
            branch,
        };
        self.queues
            .push_shared_bidding(
                &self.queue,
                self.fields_of(stop),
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

/// The longest start of `text` of at most `bound` bytes that ends on a char boundary.
fn cut_on_char(text: &str, bound: usize) -> &str {
    if text.len() <= bound {
        return text;
    }
    let mut end = bound;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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
    unattended_approvals: bool,
    queues: impl FnOnce() -> Option<Queues>,
) -> Option<Box<dyn StopSink + Send>> {
    if !settings.enabled {
        return None;
    }
    PoolsStopSink::from_settings(queues()?, settings, unattended_approvals)
        .map(|sink| Box::new(sink) as Box<dyn StopSink + Send>)
}

/// Where a [`PoolsHealBudget`] reads the project's [`Queues`] from: asked again on every begin
/// and end, so a remote authority opened (or closed) since the budget was made is the one written
/// to. `None` while the queues are not ready.
pub type QueuesSource = Arc<dyn Fn() -> Option<Queues> + Send + Sync>;

/// The bound on the heals of a stop, kept on its item of the fix queue: [`HealBudget`] over the
/// project's [`Queues`] for the queue `[self_healing] queue` names, with `[self_healing]
/// max_heals`. A begin is the stop sink's push with the heal's count and claim in its one write
/// (a local transaction, or one swap of the queue's record decided again after a lost swap), so
/// every engine over the same queues counts the same heals.
///
/// The queues, and with them the engine a claim is made for ([`heal_engine`]), are read from the
/// source on every call. An end takes the queue from the claim's item and the engine from the
/// claim, so a claim begun under other settings (another queue, self-healing turned off since)
/// still ends.
pub struct PoolsHealBudget {
    queues: QueuesSource,
    settings: SelfHealing,
    unattended_approvals: bool,
}

impl PoolsHealBudget {
    /// A budget under `settings` over the queues `queues` gives.
    pub fn new(queues: QueuesSource, settings: SelfHealing) -> PoolsHealBudget {
        PoolsHealBudget {
            queues,
            settings,
            unattended_approvals: false,
        }
    }

    /// The same budget, told whether the hosted setting `approvals.unattended` is on.
    pub fn with_unattended_approvals(mut self, unattended_approvals: bool) -> PoolsHealBudget {
        self.unattended_approvals = unattended_approvals;
        self
    }

    fn queues(&self) -> Result<Queues, String> {
        (self.queues)().ok_or_else(|| "the fix queue is not ready".to_string())
    }

    /// Files `stop` and, in the same write, counts a heal on its item and claims the item for
    /// this engine while fewer than `max_heals` heals were counted and nobody holds it. Refused
    /// while self-healing is off or names no queue.
    pub async fn begin(&self, stop: &StopFacts) -> Result<HealBegin, String> {
        let queue = match (&self.settings.queue, self.settings.enabled) {
            (Some(queue), true) => queue.clone(),
            _ => return Err("self-healing is off".to_string()),
        };
        let queues = self.queues()?;
        let engine = heal_engine(&queues);
        let sink =
            PoolsStopSink::of_settings(queues, &queue, &self.settings, self.unattended_approvals);
        let run = format!("heal-{}", bongos_work_model::new_id());
        let bid = HealBid {
            engine: &engine,
            run: &run,
            max_heals: self.settings.max_heals,
        };
        let pushed = sink.push(stop, Some(bid)).await?;
        let item = &pushed.item;
        let name = format!("{}#{}", item.queue, item.seq);
        let heals = item.healing.as_ref().map_or(0, |healing| healing.heals);
        Ok(match bid.verdict_of(item) {
            HealVerdict::Allowed => HealBegin::Allowed {
                item: name,
                heals,
                engine,
                run,
            },
            HealVerdict::Spent => HealBegin::Spent { item: name, heals },
            HealVerdict::Held => HealBegin::Held { item: name, heals },
        })
    }

    /// Ends the heal claim `claim` names (its item `queue#seq`, its engine, its run id): done when
    /// `healed`, else open again for the fix workflow. An item that no longer holds that claim
    /// (ended already, or claimed again by a later heal of the same engine) is left as it is.
    pub async fn end(&self, claim: &HealClaim, healed: bool) -> Result<(), String> {
        let (queue, seq) = claim
            .item
            .rsplit_once('#')
            .and_then(|(queue, seq)| Some((queue, seq.parse::<u64>().ok()?)))
            .filter(|(queue, _)| !queue.is_empty())
            .ok_or_else(|| format!("{} is not a queue item", claim.item))?;
        self.queues()?
            .end_heal(queue, seq, &claim.engine, &claim.run, healed)
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(())
    }

    /// The claims heals on this engine hold now in the queue the settings name; none when they
    /// name no queue.
    pub async fn claims(&self) -> Result<Vec<HealClaim>, String> {
        let Some(queue) = &self.settings.queue else {
            return Ok(Vec::new());
        };
        let queues = self.queues()?;
        let engine = heal_engine(&queues);
        let items = queues
            .heal_claims(queue, &engine)
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(items
            .into_iter()
            .map(|item| HealClaim {
                item: format!("{}#{}", item.queue, item.seq),
                engine: engine.clone(),
                run: item.claim.map(|claim| claim.run).unwrap_or_default(),
            })
            .collect())
    }
}

/// Blocks until the queue is written, so a caller must not invoke it on the UI thread when the
/// queue is on a remote authority.
impl HealBudget for PoolsHealBudget {
    fn begin_heal(&mut self, stop: &StopFacts) -> Result<HealBegin, String> {
        smol::block_on(self.begin(stop))
    }

    fn end_heal(&mut self, claim: &HealClaim, healed: bool) -> Result<(), String> {
        smol::block_on(self.end(claim, healed))
    }

    fn heal_claims(&mut self) -> Result<Vec<HealClaim>, String> {
        smol::block_on(self.claims())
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
pub const LOCAL_ENGINE: &str = "local";

/// The budget heals are bounded by under `settings`, over the queues `queues` gives on each call.
/// It is made whether or not self-healing is on, so a claim begun before it was turned off still
/// ends; its begins are refused while it is off. `Send`, so a heal coordinator on a thread of its
/// own can begin and end heals through it.
pub fn heal_budget_for(settings: &SelfHealing, queues: QueuesSource) -> Box<dyn HealBudget + Send> {
    Box::new(PoolsHealBudget::new(queues, settings.clone()))
}

/// Fires the halt and alert triggers a project declares ([`crate::triggers::fire_stop`]) over its
/// queues. Made whether or not self-healing is on: the triggers are the project's own.
pub struct PoolsStopTriggers {
    decls: Vec<bongos_pools_model::TriggerDecl>,
    queues: Queues,
}

impl PoolsStopTriggers {
    pub fn new(decls: Vec<bongos_pools_model::TriggerDecl>, queues: Queues) -> PoolsStopTriggers {
        PoolsStopTriggers { decls, queues }
    }
}

/// Blocks until the pushes are written, so a caller must not invoke it on the UI thread.
impl StopTriggers for PoolsStopTriggers {
    fn fire(&mut self, stop: &StopFacts) -> Result<Vec<StopFired>, String> {
        smol::block_on(crate::triggers::fire_stop(&self.decls, &self.queues, stop))
    }
}

/// The stop triggers of a project: its halt and alert triggers when it declares any and its queues
/// are ready, else ones that fire nothing. Never absent, so a caller needs no `None` case.
pub fn stop_triggers_for(
    decls: Vec<bongos_pools_model::TriggerDecl>,
    queues: impl FnOnce() -> Option<Queues>,
) -> Box<dyn StopTriggers + Send> {
    let decls: Vec<_> = decls
        .into_iter()
        .filter(|decl| {
            matches!(
                decl.on,
                bongos_pools_model::On::Halt | bongos_pools_model::On::Alert { .. }
            )
        })
        .collect();
    if decls.is_empty() {
        return Box::new(NoStopTriggers);
    }
    match queues() {
        Some(queues) => Box::new(PoolsStopTriggers::new(decls, queues)),
        None => Box::new(NoStopTriggers),
    }
}
