//! The heal coordinators of the projects this process holds the writer of, behind the two seams
//! the alert router asks (step 10's hand-off): [`HealAlertSink`], whose alerts go to the
//! project's [`Coordinator`], and [`HealingPolicy`], answered from the coordinator's rows.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use gpui::{App, Global};

use crate::heal::hand_off::HandOffRun;
use crate::heal::heal_coordinator::Coordinator;
use crate::roll::roll_coordinator::RollCoordinator;
use crate::router::alert_router::RouterSeams;
use crate::router::router_seams::{HealAlertSink, HealingPolicy};
use crate::watch::supervision_participant::RouterWiring;

/// Makes the coordinator of a project; `None` when this process does not hold its writer.
pub type CoordinatorFactory = Arc<dyn Fn(&str) -> Option<Arc<Coordinator>> + Send + Sync>;

#[derive(Default)]
struct Inner {
    factory: Option<CoordinatorFactory>,
    coordinators: BTreeMap<String, Arc<Coordinator>>,
    hand_off: Option<Arc<dyn HandOffRun>>,
    rolls: BTreeMap<String, Arc<RollCoordinator>>,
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

    /// Uses `roll` as the roll coordinator of its project (the stop-first agreements of client
    /// windows are applied through it).
    pub fn attach_roll(&self, roll: Arc<RollCoordinator>) {
        self.inner().rolls.insert(roll.project().to_string(), roll);
    }

    /// The roll coordinator of `project`, when this process holds its writer and installed one.
    pub fn roll(&self, project: &str) -> Option<Arc<RollCoordinator>> {
        let inner = self.inner();
        if inner.released.contains(project) {
            return None;
        }
        inner.rolls.get(project).cloned()
    }

    /// The writer of `project` moves to another process: its heal and roll coordinators are
    /// dropped and none is made or answered until [`Self::resume`], so only the next writer's
    /// coordinator acts (stops a try, starts a heal, answers a lane).
    pub fn release(&self, project: &str) {
        let mut inner = self.inner();
        inner.released.insert(project.to_string());
        inner.coordinators.remove(project);
        inner.rolls.remove(project);
    }

    /// This process holds the writer of `project` (again): its coordinators may be made.
    pub fn resume(&self, project: &str) {
        self.inner().released.remove(project);
    }

    /// Uses `coordinator` for its project.
    pub fn attach(&self, coordinator: Arc<Coordinator>) {
        self.inner()
            .coordinators
            .insert(coordinator.project().to_string(), coordinator);
    }

    /// The coordinator of `project`, made on first use.
    pub fn coordinator(&self, project: &str) -> Option<Arc<Coordinator>> {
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
    fn alert(&self, project: &str, row: &bongos_supervision_model::router::AlertRow) {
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
