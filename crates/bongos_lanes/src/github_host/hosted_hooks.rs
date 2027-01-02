use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_hosted::checkouts::Repository;
use bongos_hosted::dispatch::{PassStore, SeamInput, SeamReport};
use bongos_hosted::triggers::{TriggerEffects, TriggerSweep};
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::watchers::Declaration;
use gpui::{App, Global, Task};

/// Told the hosted settings of a project each time they are read and differ from the last read:
/// `None` when the project has no hosted settings file (or it cannot be read).
pub type HostedSettingsObserver = Rc<dyn Fn(Option<&HostedSettings>, &mut App)>;

/// Runs the runner preflight of the project with this id; an error is the text of the problems.
pub type RunnerPreflight = Rc<dyn Fn(&str, &mut App) -> Task<Result<(), String>>>;

/// Runs the profile check of the verify job for the project with this id: the profile's install
/// actions, then `profile verify --deep`. `Ok` says what passed, an error why it failed. It runs
/// before the job's sandbox and agent checks, so they see what the install actions installed.
pub type RunnerVerify = Rc<dyn Fn(&str, &mut App) -> Task<Result<String, String>>>;

/// What the trigger step of the dispatcher pass is built from: the project, its authority's
/// shared state, the triggers file at the commit the pass reads, and the declared code
/// repositories.
pub struct PassTriggersRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    /// The text of the triggers file ([`TRIGGERS_DEFINITIONS_FILE`]) at that commit; empty when
    /// there is none.
    pub triggers_text: String,
    /// The text of the queues file ([`QUEUES_DEFINITIONS_FILE`]) at that commit; empty when there
    /// is none.
    pub queues_text: String,
    /// The tasks of the graph at that commit, for the `task_done` and `all_done` conditions.
    pub tasks: Vec<bongos_pools_model::TaskFacts>,
    pub repositories: Vec<Repository>,
    /// The `[self_healing]` table and `approvals.unattended`, for the sink a failed trigger run of
    /// the pass's own is filed through.
    pub self_healing: bongos_hosted_model::SelfHealing,
    pub unattended_approvals: bool,
}

/// What the conditions of the triggers read of each task of `graph`: its work kind, its
/// ancestors and whether it is Done. The remote keeps no checks rows, so none is held by owed
/// checks.
pub fn task_facts(graph: &bongos_lanes_model::PickGraph) -> Vec<bongos_pools_model::TaskFacts> {
    let mut facts = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(bongos_lanes_model::TaskId, Vec<String>)> = graph
        .top()
        .iter()
        .rev()
        .map(|id| (id.clone(), Vec::new()))
        .collect();
    while let Some((id, ancestors)) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(task) = graph.task(&id) else {
            continue;
        };
        let mut below = ancestors.clone();
        below.push(id.0.clone());
        for child in task.children.iter().rev() {
            stack.push((child.clone(), below.clone()));
        }
        facts.push(bongos_pools_model::TaskFacts {
            id: id.0.clone(),
            work_kind: task.work_kind.clone(),
            ancestors,
            state_done: task.state == bongos_lanes_model::TaskState::Done,
            checks_owed: false,
            checks_done: false,
        });
    }
    facts
}

/// The pass's trigger step: which triggers are due, and the remote writes of a firing. Both run
/// on the pass's own thread.
pub struct PassTriggers {
    pub sweep: Box<dyn TriggerSweep + Send>,
    pub effects: Box<dyn TriggerEffects + Send + Sync>,
}

/// Builds the trigger step of the dispatcher pass; `None` runs the pass with no trigger step.
pub type PassTriggersFactory = Rc<dyn Fn(PassTriggersRequest, &mut App) -> Option<PassTriggers>>;

/// What the dead-hold step of the dispatcher pass is built from: the project and the pools file
/// at the commit the pass reads.
pub struct PassHoldsRequest {
    pub project: String,
    /// The text of the pools file ([`POOLS_DEFINITIONS_FILE`]) at that commit; empty when there is
    /// none.
    pub pools_text: String,
}

/// The pass's dead-hold step: releases the pool holds of hosted jobs whose run is gone. It runs on
/// the pass's own thread, in the health step after the give-backs, over the pass's store.
pub trait PassHolds: Send {
    fn release(&mut self, store: &dyn PassStore, input: &SeamInput) -> SeamReport;
}

/// Builds the dead-hold step of the dispatcher pass; `None` runs the pass with no such step.
pub type PassHoldsFactory = Rc<dyn Fn(PassHoldsRequest, &mut App) -> Option<Box<dyn PassHolds>>>;

/// What the queue-item give-back of the dispatcher pass is built from: the pass's engine and
/// shared state, the project, its `[self_healing]` table and the queues file at the commit the
/// pass reads.
pub struct ItemGiveBackRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    pub self_healing: bongos_hosted_model::SelfHealing,
    /// The text of the queues file ([`QUEUES_DEFINITIONS_FILE`]) at that commit; empty when there
    /// is none.
    pub queues_text: String,
}

/// Gives back a queue item whose hosted run was lost: the health step's
/// [`HealthSeams::give_back_item`], over the queue records the pools crate owns. It runs on the
/// pass's own thread and blocks it.
pub trait ItemGiveBack: Send {
    /// Gives item `seq` of `queue` back after the run `run_id` of `holder` was lost (`why`), one
    /// try used; `Ok(false)` when it is no longer claimed by `holder` under `run_id`.
    fn give_back(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, bongos_hosted::health::WriteError>;
}

/// Builds the queue-item give-back of the dispatcher pass; `None` leaves the health step with no
/// queue to write, so it gives back no item.
pub type ItemGiveBackFactory =
    Rc<dyn Fn(ItemGiveBackRequest, &mut App) -> Option<Box<dyn ItemGiveBack>>>;

/// What the watchers step of the dispatcher pass judges with: the watcher declarations in force at
/// the commit the pass reads (or why they could not be read) and the thresholds they override.
pub struct PassWatchRules {
    pub declarations: Result<Vec<Declaration>, String>,
    pub thresholds: Thresholds,
}

/// Builds the watchers step's rules from the files under `watchers/` at the commit the pass reads
/// (text by path relative to `definitions/`), or why they could not be read; `None` runs the pass
/// with no watchers step.
pub type PassWatchFactory =
    Rc<dyn Fn(Result<BTreeMap<String, String>, String>, &mut App) -> Option<PassWatchRules>>;

/// The queues whose records the dispatcher pass reads for the links of their fixes, given the
/// lane table and the hosted kinds: the queues those kinds pull while `queues.links` is on, none
/// while it is off (then the pass reads no queue record and plans as it did without links); and,
/// given the `[self_healing]` table, the fix queue while self-healing is on, for the health step
/// to release the records its ended items hold.
pub type PassQueuesFactory = Rc<
    dyn Fn(
        &bongos_lanes_model::LaneTable,
        &[String],
        &bongos_hosted_model::SelfHealing,
        &mut App,
    ) -> PassQueueNames,
>;

/// The queues the dispatcher pass reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassQueueNames {
    /// The queues whose fixes' links the plan follows; empty while `queues.links` is off.
    pub links: Vec<String>,
    /// The fix queue, read for the health step while self-healing is on; `None` while it is off.
    pub fix: Option<String>,
    /// Whether `queues.fix_scope` is on.
    pub fix_scope: bool,
}

impl PassQueueNames {
    /// Every queue the pass reads, each once.
    pub fn read(&self) -> Vec<String> {
        let mut names = self.links.clone();
        if let Some(fix) = &self.fix
            && !names.contains(fix)
        {
            names.push(fix.clone());
        }
        names
    }
}

/// Builds the sink a stopped hosted run is filed through, for the project with id `project`
/// under its `[self_healing]` table (the pools crate, which sits above this one, owns the queues
/// the stops are filed in); `None` while self-healing is off or the queue cannot be reached, and
/// the caller then keeps today's behavior. The sink is `Send`: the give-back files through it on a
/// thread of its own.
pub type StopSinkFactory = Rc<
    dyn Fn(
        &str,
        &bongos_hosted_model::SelfHealing,
        bool,
        &mut App,
    ) -> Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
>;

/// Builds the bound on the heals of a stop, kept with the stop's fix-queue item, for the project
/// with id `project` under its `[self_healing]` table (the pools crate, which sits above this one,
/// owns the queues); `None` while the queues cannot be reached from this process. It is made
/// whether or not self-healing is on, so a heal claim begun before it was turned off still ends;
/// the heal coordinator begins heals through it only while self-healing is on, and otherwise
/// bounds heals by its own count only. The budget is `Send`: the coordinator begins and ends
/// heals through it on a thread of its own.
pub type HealBudgetFactory = Rc<
    dyn Fn(
        &str,
        &bongos_hosted_model::SelfHealing,
        bool,
        &mut App,
    ) -> Option<Box<dyn bongos_hosted_model::healing::HealBudget + Send>>,
>;

/// Answers whether a heal is in flight for any of `runs` (the runs of one lane) of the project
/// with id `project` (the supervision crate, which sits above this one, holds the heal
/// coordinators). Asked only while self-healing is on.
pub type HealingProbe = Rc<dyn Fn(&str, &[String], &mut App) -> bool>;

/// Builds the triggers fired for a stop of `project` (the pools crate, which sits above this one,
/// knows the project's halt and alert triggers). Made whether or not self-healing is on.
pub type StopTriggersFactory =
    Rc<dyn Fn(&str, &mut App) -> Box<dyn bongos_hosted_model::healing::StopTriggers + Send>>;

/// Answers whether a give-back writes the changed-file records of the tasks it pushed (the pools
/// crate, which sits above this one, knows the `queues.fix_scope` setting).
pub type ChangedRecordsHook = Rc<dyn Fn(&App) -> bool>;

#[derive(Default)]
struct HostedHooks {
    /// What builds a project's stop triggers; while none is set a stop fires nothing.
    stop_triggers: Option<StopTriggersFactory>,
    observers: Vec<HostedSettingsObserver>,
    preflight: Option<RunnerPreflight>,
    verify: Option<RunnerVerify>,
    pass_triggers: Option<PassTriggersFactory>,
    pass_holds: Option<PassHoldsFactory>,
    item_give_back: Option<ItemGiveBackFactory>,
    pass_queues: Option<PassQueuesFactory>,
    pass_watch: Option<PassWatchFactory>,
    stop_sink: Option<StopSinkFactory>,
    heal_budget: Option<HealBudgetFactory>,
    healing_probe: Option<HealingProbe>,
    changed_records: Option<ChangedRecordsHook>,
}

impl Global for HostedHooks {}

/// The hosted settings last told to the observers, by project id.
#[derive(Default)]
struct LastHostedSettings(HashMap<String, Option<HostedSettings>>);

impl Global for LastHostedSettings {}

/// Which hooks are set in this process: each hook's field, and how many observers of the hosted
/// settings were added. The hosted engine checks that each of its parts finds its hook.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HooksSet {
    pub preflight: bool,
    pub verify: bool,
    pub pass_triggers: bool,
    pub pass_holds: bool,
    pub item_give_back: bool,
    pub pass_queues: bool,
    pub pass_watch: bool,
    pub stop_sink: bool,
    pub stop_triggers: bool,
    pub heal_budget: bool,
    pub healing_probe: bool,
    pub changed_records: bool,
    pub observers: usize,
}

/// Which hooks are set in this process.
pub fn hooks_set(cx: &App) -> HooksSet {
    let Some(hooks) = cx.try_global::<HostedHooks>() else {
        return HooksSet::default();
    };
    HooksSet {
        preflight: hooks.preflight.is_some(),
        verify: hooks.verify.is_some(),
        pass_triggers: hooks.pass_triggers.is_some(),
        pass_holds: hooks.pass_holds.is_some(),
        item_give_back: hooks.item_give_back.is_some(),
        pass_queues: hooks.pass_queues.is_some(),
        pass_watch: hooks.pass_watch.is_some(),
        stop_sink: hooks.stop_sink.is_some(),
        stop_triggers: hooks.stop_triggers.is_some(),
        heal_budget: hooks.heal_budget.is_some(),
        healing_probe: hooks.healing_probe.is_some(),
        changed_records: hooks.changed_records.is_some(),
        observers: hooks.observers.len(),
    }
}

/// The observers of the hosted settings, in the order they were added.
pub fn hosted_settings_observers(cx: &App) -> Vec<HostedSettingsObserver> {
    cx.try_global::<HostedHooks>()
        .map(|hooks| hooks.observers.clone())
        .unwrap_or_default()
}

/// What `github preflight` runs, when one is set.
pub fn preflight_hook(cx: &App) -> Option<RunnerPreflight> {
    cx.try_global::<HostedHooks>()?.preflight.clone()
}

/// What the profile check of `github verify-job` runs, when one is set.
pub fn verify_hook(cx: &App) -> Option<RunnerVerify> {
    cx.try_global::<HostedHooks>()?.verify.clone()
}

/// What builds the trigger step of the dispatcher pass, when one is set.
pub fn pass_triggers_hook(cx: &App) -> Option<PassTriggersFactory> {
    cx.try_global::<HostedHooks>()?.pass_triggers.clone()
}

/// What builds the dead-hold step of the dispatcher pass, when one is set.
pub fn pass_holds_hook(cx: &App) -> Option<PassHoldsFactory> {
    cx.try_global::<HostedHooks>()?.pass_holds.clone()
}

/// What builds the queue-item give-back of the dispatcher pass, when one is set.
pub fn item_give_back_hook(cx: &App) -> Option<ItemGiveBackFactory> {
    cx.try_global::<HostedHooks>()?.item_give_back.clone()
}

/// What names the queues the dispatcher pass reads, when one is set.
pub fn pass_queues_hook(cx: &App) -> Option<PassQueuesFactory> {
    cx.try_global::<HostedHooks>()?.pass_queues.clone()
}

/// What builds the watchers step of the dispatcher pass, when one is set.
pub fn pass_watch_hook(cx: &App) -> Option<PassWatchFactory> {
    cx.try_global::<HostedHooks>()?.pass_watch.clone()
}

/// Adds an observer of the hosted settings (the profile crate sets the engine-only secrets).
pub fn on_hosted_settings(observer: HostedSettingsObserver, cx: &mut App) {
    cx.default_global::<HostedHooks>().observers.push(observer);
}

/// Sets what `github preflight` runs.
pub fn set_runner_preflight(preflight: RunnerPreflight, cx: &mut App) {
    cx.default_global::<HostedHooks>().preflight = Some(preflight);
}

/// Sets what the profile check of `github verify-job` runs.
pub fn set_runner_verify(verify: RunnerVerify, cx: &mut App) {
    cx.default_global::<HostedHooks>().verify = Some(verify);
}

/// Sets what builds the trigger step of the dispatcher pass (the pools crate, which sits above
/// this one, sweeps the timers and the push triggers).
pub fn set_pass_triggers(factory: PassTriggersFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_triggers = Some(factory);
}

/// Sets what builds the dead-hold step of the dispatcher pass (the pools crate, which sits above
/// this one, owns the pool records and their declarations).
pub fn set_pass_holds(factory: PassHoldsFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_holds = Some(factory);
}

/// Sets what builds the queue-item give-back of the dispatcher pass's health step (the pools
/// crate, which sits above this one, owns the queue records).
pub fn set_item_give_back(factory: ItemGiveBackFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().item_give_back = Some(factory);
}

/// Sets what names the queues the dispatcher pass reads for the links of their fixes (the pools
/// crate, which sits above this one, knows the `queues.links` setting).
pub fn set_pass_queues(factory: PassQueuesFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_queues = Some(factory);
}

/// Sets what says whether a give-back writes the changed-file records (the pools crate, which
/// sits above this one, knows the `queues.fix_scope` setting).
pub fn set_changed_records(hook: ChangedRecordsHook, cx: &mut App) {
    cx.default_global::<HostedHooks>().changed_records = Some(hook);
}

/// Whether a give-back writes the changed-file records: what the hook says, off while none is
/// set.
pub fn changed_records_on(cx: &App) -> bool {
    cx.try_global::<HostedHooks>()
        .and_then(|hooks| hooks.changed_records.clone())
        .is_some_and(|hook| hook(cx))
}

/// Sets what builds the watchers step of the dispatcher pass (the supervision crate, which sits
/// above this one, knows the shipped declarations and the watch settings).
pub fn set_pass_watch(factory: PassWatchFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().pass_watch = Some(factory);
}

/// Sets what builds the sink stops are filed through (the pools crate, which sits above this one,
/// files them in the fix queue).
pub fn set_stop_sink(factory: StopSinkFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().stop_sink = Some(factory);
}

/// The sink to file stops of `project` through, or `None` when none is set, self-healing is off
/// or the queue is not ready. `unattended_approvals` is the hosted setting `approvals.unattended`.
pub fn stop_sink(
    project: &str,
    settings: &bongos_hosted_model::SelfHealing,
    unattended_approvals: bool,
    cx: &mut App,
) -> Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>> {
    let factory = cx.default_global::<HostedHooks>().stop_sink.clone()?;
    factory(project, settings, unattended_approvals, cx)
}

/// Sets what builds the triggers fired for a stop (the pools crate, which sits above this one,
/// fires the project's halt and alert triggers).
pub fn set_stop_triggers(factory: StopTriggersFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().stop_triggers = Some(factory);
}

/// The triggers to fire for a stop of `project`, on or off; fires nothing when none are set.
pub fn stop_triggers(
    project: &str,
    cx: &mut App,
) -> Box<dyn bongos_hosted_model::healing::StopTriggers + Send> {
    let Some(factory) = cx.default_global::<HostedHooks>().stop_triggers.clone() else {
        return Box::new(bongos_hosted_model::healing::NoStopTriggers);
    };
    factory(project, cx)
}

/// Sets what builds the bound on the heals of a stop (the pools crate, which sits above this one,
/// keeps it on the stop's item of the fix queue).
pub fn set_heal_budget(factory: HealBudgetFactory, cx: &mut App) {
    cx.default_global::<HostedHooks>().heal_budget = Some(factory);
}

/// The bound on the heals of `project`'s stops under `settings`, on or off (see
/// [`HealBudgetFactory`]), or `None` when none is set or the queues cannot be reached.
/// `unattended_approvals` is the hosted setting `approvals.unattended`.
pub fn heal_budget(
    project: &str,
    settings: &bongos_hosted_model::SelfHealing,
    unattended_approvals: bool,
    cx: &mut App,
) -> Option<Box<dyn bongos_hosted_model::healing::HealBudget + Send>> {
    let factory = cx.default_global::<HostedHooks>().heal_budget.clone()?;
    factory(project, settings, unattended_approvals, cx)
}

/// Sets what `github healing` asks whether a heal is in flight (the supervision crate, which sits
/// above this one, answers from its heal coordinators).
pub fn set_healing_probe(probe: HealingProbe, cx: &mut App) {
    cx.default_global::<HostedHooks>().healing_probe = Some(probe);
}

/// Whether a heal is in flight for any of `runs` of `project`; `false` when no probe is set.
pub fn heal_in_flight(project: &str, runs: &[String], cx: &mut App) -> bool {
    let Some(probe) = cx.default_global::<HostedHooks>().healing_probe.clone() else {
        return false;
    };
    probe(project, runs, cx)
}

/// The hosted settings of `project` as last told to the observers; `None` when they were never
/// read in this process or the project has no hosted settings file.
pub fn last_hosted_settings(project: &str, cx: &App) -> Option<HostedSettings> {
    cx.try_global::<LastHostedSettings>()?
        .0
        .get(project)?
        .clone()
}

/// Keeps `settings` as the last told of `project`; `false` (and nothing kept) when they are the
/// same as the last told, so the observers need not hear them again.
pub fn hosted_settings_changed(
    project: &str,
    settings: &Option<HostedSettings>,
    cx: &mut App,
) -> bool {
    let last = cx.default_global::<LastHostedSettings>();
    if last.0.get(project) == Some(settings) {
        return false;
    }
    last.0.insert(project.to_string(), settings.clone());
    true
}

/// Tells the observers `settings` of `project` when they differ from the last told.
pub fn hosted_settings_read(project: &str, settings: Option<HostedSettings>, cx: &mut App) {
    if !hosted_settings_changed(project, &settings, cx) {
        return;
    }
    for observer in hosted_settings_observers(cx) {
        observer(settings.as_ref(), cx);
    }
}
