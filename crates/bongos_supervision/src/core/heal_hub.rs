//! The heal coordinators of the projects this process holds the writer of, behind the two seams
//! the alert router asks (step 10's hand-off): [`HealAlertSink`], whose alerts go to the
//! project's coordinator, and [`HealingPolicy`], answered from the coordinator's rows.
//!
//! The hub names no coordinator type: a coordinator is a [`HubCoordinator`], and the heal side
//! takes its own type back with [`HealHub::coordinator_of`]. The roll coordinators are not kept
//! here; the hub only answers a project's [`HealRoll`] through the lookup the wiring gives it.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::router::AlertRow;
use gpui::{App, Global};

use crate::core::heal_error::HealError;
use crate::core::rerun::HealRoll;
use crate::router::alert_router::RouterSeams;
use crate::router::router_seams::{HealAlertSink, HealingPolicy};
use crate::watch::supervision_participant::RouterWiring;

/// A project's coordinator as the hub uses it.
pub trait HubCoordinator: Any + Send + Sync {
    /// The project it heals.
    fn project(&self) -> &str;
    /// Handles an alert the router sends the healer.
    fn on_alert(&self, row: &AlertRow) -> Result<(), HealError>;
    /// Whether healing is on for `run_id`.
    fn healing_on(&self, run_id: &str) -> bool;
}

/// Writes the hand-off of a project on behalf of the `hand_off` host command, in the process that
/// holds the project's writer.
pub trait HandOffRun: Send + Sync {
    /// Gathers the project's state, writes the hand-off and returns its path.
    fn write(&self, project: &str) -> Result<PathBuf, String>;
}

/// Makes the coordinator of a project; `None` when this process does not hold its writer.
pub type CoordinatorFactory = Arc<dyn Fn(&str) -> Option<Arc<dyn HubCoordinator>> + Send + Sync>;

/// The roll answer of a project, when it has one.
pub type RollLookup = Arc<dyn Fn(&str) -> Option<Arc<dyn HealRoll>> + Send + Sync>;

#[derive(Default)]
struct Inner {
    factory: Option<CoordinatorFactory>,
    coordinators: BTreeMap<String, Arc<dyn HubCoordinator>>,
    hand_off: Option<Arc<dyn HandOffRun>>,
    rolls: Option<RollLookup>,
    /// The projects whose writer is moving away: no coordinator is made or answered for them.
    released: BTreeSet<String>,
}

/// The coordinators by project.
#[derive(Default)]
pub struct HealHub {
    inner: Mutex<Inner>,
}

impl HealHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Makes coordinators with `factory` from now on.
    pub fn set_factory(&self, factory: CoordinatorFactory) {
        self.inner().factory = Some(factory);
    }

    /// Writes hand-offs with `hand_off` from now on (the `hand_off` verb of the host command).
    pub fn set_hand_off(&self, hand_off: Arc<dyn HandOffRun>) {
        self.inner().hand_off = Some(hand_off);
    }

    /// What writes hand-offs in this process, when something does.
    pub fn hand_off(&self) -> Option<Arc<dyn HandOffRun>> {
        self.inner().hand_off.clone()
    }

    /// Answers each project's roll through `rolls` from now on.
    pub fn set_rolls(&self, rolls: RollLookup) {
        self.inner().rolls = Some(rolls);
    }

    /// The roll answer of `project`, when this process holds its writer and runs its roll.
    pub fn heal_roll(&self, project: &str) -> Option<Arc<dyn HealRoll>> {
        let rolls = {
            let inner = self.inner();
            if inner.released.contains(project) {
                return None;
            }
            inner.rolls.clone()?
        };
        rolls(project)
    }

    /// Whether the writer of `project` is moving away from this process.
    pub fn is_released(&self, project: &str) -> bool {
        self.inner().released.contains(project)
    }

    /// The writer of `project` moves to another process: its heal coordinator is dropped and none
    /// is made or answered until [`Self::resume`], so only the next writer's coordinator acts
    /// (stops a try, starts a heal, answers a lane).
    pub fn release(&self, project: &str) {
        let mut inner = self.inner();
        inner.released.insert(project.to_string());
        inner.coordinators.remove(project);
    }

    /// This process holds the writer of `project` (again): its coordinators may be made.
    pub fn resume(&self, project: &str) {
        self.inner().released.remove(project);
    }

    /// Uses `coordinator` for its project.
    pub fn attach(&self, coordinator: Arc<dyn HubCoordinator>) {
        self.inner()
            .coordinators
            .insert(coordinator.project().to_string(), coordinator);
    }

    /// The coordinator of `project`, made on first use.
    pub fn coordinator(&self, project: &str) -> Option<Arc<dyn HubCoordinator>> {
        let factory = {
            let inner = self.inner();
            if inner.released.contains(project) {
                return None;
            }
            if let Some(coordinator) = inner.coordinators.get(project) {
                return Some(coordinator.clone());
            }
            inner.factory.clone()?
        };
        let coordinator = factory(project)?;
        let mut inner = self.inner();
        if inner.released.contains(project) {
            // Released while it was made.
            return None;
        }
        inner
            .coordinators
            .insert(project.to_string(), coordinator.clone());
        Some(coordinator)
    }

    /// The coordinator of `project` as its own type `C`, made on first use.
    pub fn coordinator_of<C: HubCoordinator>(&self, project: &str) -> Option<Arc<C>> {
        let coordinator: Arc<dyn Any + Send + Sync> = self.coordinator(project)?;
        coordinator.downcast::<C>().ok()
    }

    /// The router's seams with the healer and the healing policy of this hub.
    pub fn router_seams(self: &Arc<Self>, base: RouterSeams) -> RouterSeams {
        RouterSeams {
            healing: self.clone(),
            healer: self.clone(),
            ..base
        }
    }

    /// `wiring` with the router's healer and healing policy replaced by this hub's.
    pub fn router_wiring(self: &Arc<Self>, wiring: RouterWiring) -> RouterWiring {
        RouterWiring {
            seams: self.router_seams(wiring.seams),
            ..wiring
        }
    }
}

impl HealAlertSink for HealHub {
    fn alert(&self, project: &str, row: &AlertRow) {
        let Some(coordinator) = self.coordinator(project) else {
            log::info!("supervision: no heal coordinator for {project}; alert not handled");
            return;
        };
        if let Err(error) = coordinator.on_alert(row) {
            log::error!("supervision: the heal coordinator of {project}: {error}");
        }
    }
}

impl HealingPolicy for HealHub {
    fn healing_on(&self, project: &str, run_id: &str) -> bool {
        self.coordinator(project)
            .is_some_and(|coordinator| coordinator.healing_on(run_id))
    }
}

/// The hub of this process.
#[derive(Clone)]
pub struct HealHubGlobal(pub Arc<HealHub>);

impl Global for HealHubGlobal {}

impl HealHubGlobal {
    /// The hub of this process, made on first use.
    pub fn get(cx: &mut App) -> Arc<HealHub> {
        cx.default_global::<Self>().0.clone()
    }
}

impl Default for HealHubGlobal {
    fn default() -> Self {
        Self(HealHub::new())
    }
}
