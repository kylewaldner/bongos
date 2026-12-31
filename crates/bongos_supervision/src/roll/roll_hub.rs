//! The roll coordinators of the projects this process holds the writer of. A project whose writer
//! is moving away (released in the process's [`HealHub`]) answers none.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use gpui::{App, Global};

use crate::core::heal_hub::{HealHub, HealHubGlobal};
use crate::roll::roll_coordinator::RollCoordinator;

/// The roll coordinators by project.
pub(crate) struct RollHub {
    hub: Arc<HealHub>,
    rolls: Mutex<BTreeMap<String, Arc<RollCoordinator>>>,
}

impl RollHub {
    /// The rolls of the projects `hub` holds the writer of.
    pub fn new(hub: Arc<HealHub>) -> Arc<Self> {
        Arc::new(Self {
            hub,
            rolls: Mutex::new(BTreeMap::new()),
        })
    }

    fn rolls(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<RollCoordinator>>> {
        self.rolls.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Uses `roll` as the roll coordinator of its project (the stop-first agreements of client
    /// windows are applied through it).
    pub fn attach(&self, roll: Arc<RollCoordinator>) {
        self.rolls().insert(roll.project().to_string(), roll);
    }

    /// The roll coordinator of `project`, when this process holds its writer and installed one.
    pub fn roll(&self, project: &str) -> Option<Arc<RollCoordinator>> {
        if self.hub.is_released(project) {
            return None;
        }
        self.rolls().get(project).cloned()
    }

    /// Drops the roll coordinator of `project` (its writer moves away).
    pub fn remove(&self, project: &str) {
        self.rolls().remove(project);
    }

    /// The rolls of this process, made on first use over its [`HealHub`].
    pub fn global(cx: &mut App) -> Arc<RollHub> {
        if let Some(global) = cx.try_global::<RollHubGlobal>() {
            return global.0.clone();
        }
        let rolls = RollHub::new(HealHubGlobal::get(cx));
        cx.set_global(RollHubGlobal(rolls.clone()));
        rolls
    }
}

struct RollHubGlobal(Arc<RollHub>);

impl Global for RollHubGlobal {}
