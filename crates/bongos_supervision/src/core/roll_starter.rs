//! Where the heal wiring meets the roll: the [`RollInputs`] the heal side reads of the app for a
//! roll coordinator, and the [`RollStarter`] the top-level wiring installs, through which the heal
//! wiring starts, stops and installs the roll without naming it.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::ProjectRepo;
use bongos_workflow::WorkflowEngine;
use gpui::{App, Global};

use crate::core::main_queue::MainQueue;
use crate::core::ports::{EnginePort, ProjectPort};
use crate::core::rerun::HealRerunEngine;
use crate::core::run_facts::RunFactsSource;
use crate::supervision_settings::RollSettings;

/// What a roll coordinator is built over, as the heal wiring last read it of the app.
#[derive(Clone)]
pub(crate) struct RollInputs {
    /// The repository of an open project whose writer this process holds.
    pub repo: Arc<dyn Fn(&str) -> Option<ProjectRepo> + Send + Sync>,
    /// `supervision.enabled`.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// `supervision.roll`, or its defaults.
    pub settings: Arc<dyn Fn() -> RollSettings + Send + Sync>,
    /// What the roll reads of the project's repository.
    pub project: Arc<dyn ProjectPort>,
    /// What the roll reads of the lanes and of the engine's run logs.
    pub engine_port: Arc<dyn EnginePort>,
    /// The app's workflow engine, when one runs.
    pub engine: Arc<dyn Fn() -> Option<WorkflowEngine> + Send + Sync>,
    /// The inbox's root while it is on.
    pub inbox_root: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    pub runs: Arc<dyn RunFactsSource>,
    /// Reruns of failed nodes, on the main thread.
    pub rerun: Arc<dyn HealRerunEngine>,
    /// The main thread's queue.
    pub queue: MainQueue,
}

/// Starts, stops and installs the roll for the heal wiring.
pub(crate) struct RollStarter {
    /// Makes and installs the roll coordinator of a project when it has none yet, and starts its
    /// rollout. Main thread; supervision on.
    pub start: Box<dyn Fn(&RollInputs, &str, &mut App)>,
    /// Drops the roll of a project (the writer moves away).
    pub stop: Box<dyn Fn(&str, &mut App)>,
    /// Installs once per process what every project's roll coordinator answers through.
    pub install_seams: Box<dyn Fn(&mut App)>,
}

struct RollStarterGlobal(Rc<RollStarter>);

impl Global for RollStarterGlobal {}

impl RollStarter {
    /// Makes this the starter of the process.
    pub fn install(self, cx: &mut App) {
        cx.set_global(RollStarterGlobal(Rc::new(self)));
    }

    /// The starter of the process, when one is installed.
    pub fn global(cx: &App) -> Option<Rc<RollStarter>> {
        cx.try_global::<RollStarterGlobal>()
            .map(|global| global.0.clone())
    }
}
