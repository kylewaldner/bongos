//! The parts the hosted engine is built from, and the services one app holds for it.
//!
//! Each part is a plain function value, never optional, so a part left out does not compile.
//! [`HostedParts::production`] fills every part; for now each is an adapter that looks up, at
//! each call, the hook the pools, supervision or profile crate set (`bongos_lanes::github_host`),
//! and gives what today's code gave with no hook while none is set. The runner preflight calls
//! the profile crate directly, and is found once that crate set its lane source. A part that a setting can
//! switch off answers [`Gated`]: the setting is still read inside the function that owns it, at
//! each call.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use bongos_hosted_model::healing::{HealBudget, StopSink, StopTriggers};
use bongos_hosted_model::parts::{Gate, Gated};
use bongos_hosted_model::{HostedSettings, SelfHealing};
use bongos_lanes::github_host::{
    ItemGiveBack, ItemGiveBackRequest, PassHolds, PassHoldsRequest, PassQueueNames, PassTriggers,
    PassTriggersRequest, PassWatchRules,
};
use bongos_lanes_model::LaneTable;
use gpui::{App, Global, Task};
use settings::Settings as _;

use crate::writers::{SharedEvidence, SharedWriter, process_evidence_writer, process_writer};

/// Builds the trigger step of the dispatcher pass; off while `pools.enabled` is off, or while
/// this executable or the sweep directory is not known.
pub type TriggersPart = Rc<dyn Fn(PassTriggersRequest, &mut App) -> Gated<PassTriggers>>;

/// Builds the dead-hold step of the dispatcher pass; off while `pools.enabled` is off.
pub type HoldsPart = Rc<dyn Fn(PassHoldsRequest, &mut App) -> Gated<Box<dyn PassHolds>>>;

/// Builds the queue-item give-back of the pass's health step; off while `pools.enabled` is off.
pub type ItemGiveBackPart =
    Rc<dyn Fn(ItemGiveBackRequest, &mut App) -> Gated<Box<dyn ItemGiveBack>>>;

/// Names the queues the dispatcher pass reads, given the lane table, the hosted kinds and the
/// `[self_healing]` table; none while no queue is read.
pub type QueuesPart = Rc<dyn Fn(&LaneTable, &[String], &SelfHealing, &mut App) -> PassQueueNames>;

/// Builds the watchers step's rules from the `watchers/` files at the commit the pass reads (or
/// why they could not be read); off while `supervision.enabled` is off.
pub type WatchPart =
    Rc<dyn Fn(Result<BTreeMap<String, String>, String>, &mut App) -> Gated<PassWatchRules>>;

/// The sink the stops of a project are filed through, under its `[self_healing]` table and
/// `approvals.unattended`; `None` while self-healing is off or the queue is not ready.
pub type StopSinkPart =
    Rc<dyn Fn(&str, &SelfHealing, bool, &mut App) -> Option<Box<dyn StopSink + Send>>>;

/// The triggers fired for a stop of a project, on or off; they fire nothing while none are known.
pub type StopTriggersPart = Rc<dyn Fn(&str, &mut App) -> Box<dyn StopTriggers + Send>>;

/// The bound on the heals of a project's stops, under its `[self_healing]` table and
/// `approvals.unattended`; `None` while the queues cannot be reached.
pub type HealBudgetPart =
    Rc<dyn Fn(&str, &SelfHealing, bool, &mut App) -> Option<Box<dyn HealBudget + Send>>>;

/// Whether a heal is in flight for any of the runs of a project; `false` while nothing answers.
pub type HealingProbePart = Rc<dyn Fn(&str, &[String], &mut App) -> bool>;

/// Whether a give-back writes the changed-file records of the tasks it pushed.
pub type ChangedRecordsPart = Rc<dyn Fn(&App) -> bool>;

/// Runs the runner preflight of a project; an error is the text of the problems. Off while no
/// profile source is installed.
pub type PreflightPart = Rc<dyn Fn(&str, &mut App) -> Gated<Task<Result<(), String>>>>;

/// Runs the profile check of the verify job of a project: `Ok` says what passed, an error why it
/// failed. Off while no profile source is installed.
pub type VerifyPart = Rc<dyn Fn(&str, &mut App) -> Gated<Task<Result<String, String>>>>;

/// Told the hosted settings of a project each time they are read and differ from the last read.
pub type ObserverPart = Rc<dyn Fn(Option<&HostedSettings>, &mut App)>;

/// Every part of the hosted engine.
pub struct HostedParts {
    pub pass: PassParts,
    pub healing: HealingParts,
    pub job: JobParts,
    pub settings: SettingsParts,
}

/// The steps of the dispatcher pass that other crates build.
pub struct PassParts {
    /// The trigger step (pools).
    pub triggers: TriggersPart,
    /// The dead-hold step of the health step (pools).
    pub holds: HoldsPart,
    /// The queue-item give-back of the health step (pools).
    pub item_give_back: ItemGiveBackPart,
    /// The queues the pass reads (pools).
    pub queues: QueuesPart,
    /// The watchers step (supervision).
    pub watch: WatchPart,
}

/// What self-healing files stops through and asks of heals.
pub struct HealingParts {
    /// The stop sink (pools).
    pub stop_sink: StopSinkPart,
    /// The triggers a stop fires (pools).
    pub stop_triggers: StopTriggersPart,
    /// The bound on heals (pools).
    pub heal_budget: HealBudgetPart,
    /// Whether a heal is in flight (supervision).
    pub probe: HealingProbePart,
    /// Whether a give-back writes the changed-file records (pools).
    pub changed_records: ChangedRecordsPart,
}

/// What a hosted job runs on its runner.
pub struct JobParts {
    /// The runner preflight of `github preflight` (profile, called directly).
    pub preflight: PreflightPart,
    /// The profile check of `github verify-job` (profile).
    pub verify: VerifyPart,
}

/// The observers of the hosted settings, told in this order.
pub struct SettingsParts {
    /// The engine-only secrets of the profile (profile).
    pub profile: ObserverPart,
    /// The heal budgets (supervision).
    pub heal_budgets: ObserverPart,
    /// The fix queue of the router (supervision).
    pub fix_queue: ObserverPart,
}

/// The order the observers are added in by the production inits: the profile crate's, then the
/// heal wiring's, then the router's fix queue.
const PROFILE_OBSERVER: usize = 0;
const HEAL_BUDGETS_OBSERVER: usize = 1;
const FIX_QUEUE_OBSERVER: usize = 2;

impl HostedParts {
    /// The parts of a production app: each looks up, at each call, the hook its crate set.
    pub fn production() -> Self {
        use bongos_lanes::github_host as hooks;
        HostedParts {
            pass: PassParts {
                triggers: Rc::new(|request, cx| {
                    let Some(factory) = hooks::pass_triggers_hook(cx) else {
                        return Gated::Off(Gate::PoolsOff);
                    };
                    match factory(request, cx) {
                        Some(triggers) => Gated::On(triggers),
                        None => Gated::Off(triggers_gate(cx)),
                    }
                }),
                holds: Rc::new(|request, cx| {
                    let Some(factory) = hooks::pass_holds_hook(cx) else {
                        return Gated::Off(Gate::PoolsOff);
                    };
                    factory(request, cx).map_or(Gated::Off(Gate::PoolsOff), Gated::On)
                }),
                item_give_back: Rc::new(|request, cx| {
                    let Some(factory) = hooks::item_give_back_hook(cx) else {
                        return Gated::Off(Gate::PoolsOff);
                    };
                    factory(request, cx).map_or(Gated::Off(Gate::PoolsOff), Gated::On)
                }),
                queues: Rc::new(|table, kinds, healing, cx| {
                    let Some(factory) = hooks::pass_queues_hook(cx) else {
                        return PassQueueNames::default();
                    };
                    factory(table, kinds, healing, cx)
                }),
                watch: Rc::new(|files, cx| {
                    let Some(factory) = hooks::pass_watch_hook(cx) else {
                        return Gated::Off(Gate::SupervisionOff);
                    };
                    factory(files, cx).map_or(Gated::Off(Gate::SupervisionOff), Gated::On)
                }),
            },
            healing: HealingParts {
                stop_sink: Rc::new(hooks::stop_sink),
                stop_triggers: Rc::new(hooks::stop_triggers),
                heal_budget: Rc::new(hooks::heal_budget),
                probe: Rc::new(hooks::heal_in_flight),
                changed_records: Rc::new(hooks::changed_records_on),
            },
            job: JobParts {
                preflight: Rc::new(|project, cx| {
                    use bongos_project_profile::lane_source::{preflight_text, runner_preflight};
                    use gpui::AppContext as _;
                    match runner_preflight(project, cx) {
                        Gated::On(check) => Gated::On(cx.background_spawn(async move {
                            check.await.map_err(|problems| preflight_text(&problems))
                        })),
                        Gated::Off(gate) => Gated::Off(gate),
                    }
                }),
                verify: Rc::new(|project, cx| match hooks::verify_hook(cx) {
                    Some(hook) => Gated::On(hook(project, cx)),
                    None => Gated::Off(Gate::NoProfiles),
                }),
            },
            settings: SettingsParts {
                profile: observer(PROFILE_OBSERVER..PROFILE_OBSERVER + 1),
                heal_budgets: observer(HEAL_BUDGETS_OBSERVER..HEAL_BUDGETS_OBSERVER + 1),
                // Any observer added after the three is told here too, so every one is told.
                fix_queue: observer(FIX_QUEUE_OBSERVER..usize::MAX),
            },
        }
    }

    /// What each part gave with no hook set, for tests that ran that way.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inert() -> Self {
        HostedParts {
            pass: PassParts {
                triggers: Rc::new(|_, _| Gated::Off(Gate::PoolsOff)),
                holds: Rc::new(|_, _| Gated::Off(Gate::PoolsOff)),
                item_give_back: Rc::new(|_, _| Gated::Off(Gate::PoolsOff)),
                queues: Rc::new(|_, _, _, _| PassQueueNames::default()),
                watch: Rc::new(|_, _| Gated::Off(Gate::SupervisionOff)),
            },
            healing: HealingParts {
                stop_sink: Rc::new(|_, _, _, _| None),
                stop_triggers: Rc::new(|_, _| {
                    Box::new(bongos_hosted_model::healing::NoStopTriggers)
                }),
                heal_budget: Rc::new(|_, _, _, _| None),
                probe: Rc::new(|_, _, _| false),
                changed_records: Rc::new(|_| false),
            },
            job: JobParts {
                preflight: Rc::new(|_, _| Gated::Off(Gate::NoProfiles)),
                verify: Rc::new(|_, _| Gated::Off(Gate::NoProfiles)),
            },
            settings: SettingsParts {
                profile: Rc::new(|_, _| {}),
                heal_budgets: Rc::new(|_, _| {}),
                fix_queue: Rc::new(|_, _| {}),
            },
        }
    }

    /// The names of the parts, in field order.
    pub fn names(&self) -> [&'static str; 15] {
        PART_NAMES
    }

    /// The parts whose hook is not set in this app, by name, in field order; none after the
    /// production inits.
    pub fn unfound(cx: &App) -> Vec<&'static str> {
        let set = bongos_lanes::github_host::hooks_set(cx);
        let found = [
            set.pass_triggers,
            set.pass_holds,
            set.item_give_back,
            set.pass_queues,
            set.pass_watch,
            set.stop_sink,
            set.stop_triggers,
            set.heal_budget,
            set.healing_probe,
            set.changed_records,
            bongos_project_profile::lane_source::global_source(cx).is_some(),
            set.verify,
            set.observers > PROFILE_OBSERVER,
            set.observers > HEAL_BUDGETS_OBSERVER,
            set.observers > FIX_QUEUE_OBSERVER,
        ];
        PART_NAMES
            .into_iter()
            .zip(found)
            .filter(|(_, found)| !found)
            .map(|(name, _)| name)
            .collect()
    }
}

const PART_NAMES: [&str; 15] = [
    "pass.triggers",
    "pass.holds",
    "pass.item_give_back",
    "pass.queues",
    "pass.watch",
    "healing.stop_sink",
    "healing.stop_triggers",
    "healing.heal_budget",
    "healing.probe",
    "healing.changed_records",
    "job.preflight",
    "job.verify",
    "settings.profile",
    "settings.heal_budgets",
    "settings.fix_queue",
];

/// Why the pools crate's trigger step was not built: the checks its factory makes, in its order.
fn triggers_gate(cx: &App) -> Gate {
    if !bongos_pools::PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        Gate::PoolsOff
    } else if std::env::current_exe().is_err() {
        Gate::NoExecutable
    } else {
        Gate::NoSweepDir
    }
}

/// An observer part that tells the observers added at `range` (in the order they were added).
fn observer(range: std::ops::Range<usize>) -> ObserverPart {
    Rc::new(move |settings, cx| {
        let observers = bongos_lanes::github_host::hosted_settings_observers(cx);
        let start = range.start.min(observers.len());
        let end = range.end.min(observers.len());
        for observer in &observers[start..end] {
            observer(settings, cx);
        }
    })
}

/// What the hosted engine holds once per app: its parts, the progress and evidence writers, and
/// the projects whose hosted settings are watched.
pub struct HostedServices {
    pub parts: HostedParts,
    pub progress: Arc<SharedWriter>,
    pub evidence: Arc<SharedEvidence>,
    /// The projects whose hosted settings are re-read on every repository event.
    watched: RefCell<BTreeSet<String>>,
}

impl Global for HostedServices {}

impl HostedServices {
    /// The services of a production app, over `parts`; the writers are the process's.
    pub fn new(parts: HostedParts) -> Self {
        HostedServices {
            parts,
            progress: process_writer(),
            evidence: process_evidence_writer(),
            watched: RefCell::default(),
        }
    }

    /// Marks `project` as watched; `false` when it already was.
    pub fn watch_once(&self, project: &str) -> bool {
        self.watched.borrow_mut().insert(project.to_string())
    }

    /// Sets the services of this app unless it has them: one per app, a second call replaces
    /// nothing. `true` when they were set now.
    pub fn install(cx: &mut App) -> bool {
        if cx.has_global::<HostedServices>() {
            return false;
        }
        cx.set_global(HostedServices::new(HostedParts::production()));
        true
    }

    /// The services of this app, set first (as [`HostedServices::install`] does) when `init`
    /// has not run, so an app with no hooks gets today's answers.
    pub fn get(cx: &mut App) -> &HostedServices {
        HostedServices::install(cx);
        cx.global::<HostedServices>()
    }
}
