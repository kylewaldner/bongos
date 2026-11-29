//! The writer participant of the pools (48 D19): when this process becomes a project's writer it
//! opens the project's broker (the project store on the writer, the machine store, the pools of
//! the verified commit's `pools/pools.toml`, guard scripts from a pinned copy of it) and serves it
//! to the checks; in a handover it drains the broker, and on a take-back it undrains and starts it
//! again, asking what the drain gave up under new tickets. A start after a handover that finished
//! (the broker drained and was never undrained: the host wrote meanwhile) opens a fresh broker
//! over the store as the host left it. Each new verified commit declares its pools again, so a
//! pool that lands is known to the broker before a lane job of that commit asks for it.

use std::rc::{Rc, Weak};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_engine_host::WriterParticipant;
use bongos_pools_model::{PoolScope, parse_pools};
use bongos_project_repo::{ProjectRepo, RepoEvent};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work::OpenProjectRepos;
use futures::StreamExt as _;
use gpui::{App, Task};
use settings::Settings as _;

use crate::broker::{BrokerParts, BrokerTiming, MachineStores, PoolBroker};
use crate::checks::PoolsForChecks;
use crate::goals::TaskGoals;
use crate::guards::SystemGuardReaders;
use crate::{
    DeclDefaults, POOLS_FILE, PoolConfig, PoolsSettings, ProjectRef, ProjectStore, StoreContext,
};

/// Opens, drains and restarts the broker of each project this process holds the writer of.
pub struct PoolsParticipant {
    checks: Rc<PoolsForChecks>,
    goals: Option<TaskGoals>,
}

impl PoolsParticipant {
    pub fn new(checks: Rc<PoolsForChecks>) -> PoolsParticipant {
        PoolsParticipant {
            checks,
            goals: None,
        }
    }

    /// Starts `goals` watching the Work store when this process becomes a writer.
    pub fn with_goals(mut self, goals: TaskGoals) -> PoolsParticipant {
        self.goals = Some(goals);
        self
    }
}

/// Whether a start keeps `broker`: it was never drained, or a take-back undrained it. A broker
/// still draining at a start drained for a handover that finished; its in-memory waits and leases
/// date from before the host wrote, so the start opens a fresh one.
pub fn keeps_broker_on_start(broker: &PoolBroker) -> bool {
    !broker.is_draining()
}

/// The project and machine pools declared by `pools/pools.toml` text `text`.
pub fn pool_configs(text: &str, defaults: DeclDefaults) -> (Vec<PoolConfig>, Vec<PoolConfig>) {
    let decls = parse_pools(text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    (
        PoolConfig::of_scope(&decls, PoolScope::Project, |_| None, defaults),
        PoolConfig::of_scope(&decls, PoolScope::Machine, |_| None, defaults),
    )
}

impl WriterParticipant for PoolsParticipant {
    fn started(&self, project: &str, cx: &mut App) {
        if let Some(goals) = &self.goals {
            goals.watch(cx);
        }
        if let Some(broker) = self.checks.broker(project) {
            if keeps_broker_on_start(&broker) {
                broker.started();
                return;
            }
            log::info!("pools: {project} is written here again after a handover; fresh broker");
            drop(self.checks.remove(project));
        }
        let Some(repo) = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
        else {
            log::info!("pools: no open repository for project {project}; no broker");
            return;
        };
        let settings = PoolsSettings::get_global(cx).clone();
        let checks = self.checks.clone();
        let foreground = cx.foreground_executor().clone();
        let background = cx.background_executor().clone();
        let project = project.to_string();
        cx.foreground_executor()
            .spawn(async move {
                match open_broker(repo.clone(), settings.clone(), foreground, background).await {
                    Ok(broker) => {
                        redeclare_on_new_commits(&broker, repo, settings);
                        checks.insert(broker);
                    }
                    Err(error) => log::error!("pools: opening the pools of {project}: {error:#}"),
                }
            })
            .detach();
    }

    fn drain(&self, project: &str, _cx: &mut App) -> Task<()> {
        match self.checks.broker(project) {
            Some(broker) => broker.drain(),
            None => Task::ready(()),
        }
    }

    fn undrain(&self, project: &str, _cx: &mut App) -> Result<()> {
        if let Some(broker) = self.checks.broker(project) {
            broker.undrain();
        }
        Ok(())
    }
}

/// The project's title as its `project.toml` gives it.
fn title(definitions: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(definitions.join(PROJECT_FILE)).ok()?;
    let table: toml::Table = text.parse().ok()?;
    table.get("title")?.as_str().map(str::to_string)
}

async fn open_broker(
    repo: ProjectRepo,
    settings: PoolsSettings,
    foreground: gpui::ForegroundExecutor,
    background: gpui::BackgroundExecutor,
) -> Result<Rc<PoolBroker>> {
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .cloned()
        .context("this process does not hold the project's writer")?;
    let context = StoreContext::this_process().context("this process's start time is unknown")?;
    let verified = repo.verified_commit()?;
    let pin = match &verified {
        Some(commit) => Some(repo.materialize(&commit.0).await?),
        None => None,
    };
    let definitions = pin.as_ref().map(|pin| pin.path().join(DEFINITIONS_DIR));
    let text = definitions
        .as_ref()
        .and_then(|dir| std::fs::read_to_string(dir.join(POOLS_FILE)).ok())
        .unwrap_or_default();
    let location = repo.location().clone();
    let project = ProjectRef {
        id: location.id.clone(),
        name: definitions
            .as_deref()
            .and_then(title)
            .unwrap_or_else(|| location.id.clone()),
    };
    let store_context = context.clone();
    let (project_store, pruned) = background
        .spawn(async move { ProjectStore::open(writer, store_context) })
        .await?;
    for (pool, hold) in &pruned.holds {
        log::info!(
            "pools: released {pool}: holder {} exited",
            hold.holder.label.0
        );
    }
    let machine = MachineStores::from_settings(&settings, context, &location.id)?;
    let (project_configs, machine_configs) =
        pool_configs(&text, DeclDefaults::from_settings(&settings));
    let broker = Rc::new(PoolBroker::new(BrokerParts {
        project,
        project_store: Arc::new(project_store),
        machine: Some(machine),
        readers: Arc::new(SystemGuardReaders),
        definitions,
        disk_root: location.folder.clone(),
        timing: BrokerTiming::from_settings(&settings),
        foreground,
        background,
        keep: pin.map(|pin| Box::new(pin) as Box<dyn std::any::Any>),
    }));
    broker.declare(project_configs, machine_configs).await?;
    Ok(broker)
}

/// Declares the pools of every new verified commit of `repo` with `broker`, while it lives.
fn redeclare_on_new_commits(broker: &Rc<PoolBroker>, repo: ProjectRepo, settings: PoolsSettings) {
    let weak: Weak<PoolBroker> = Rc::downgrade(broker);
    let mut events = repo.repo_events();
    broker
        .foreground()
        .spawn(async move {
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if weak.upgrade().is_none() {
                    return;
                }
                let text = match repo.materialize(&commit).await {
                    Ok(pin) => {
                        std::fs::read_to_string(pin.path().join(DEFINITIONS_DIR).join(POOLS_FILE))
                            .unwrap_or_default()
                    }
                    Err(error) => {
                        log::warn!("pools: reading the pools of commit {commit}: {error:#}");
                        continue;
                    }
                };
                let Some(broker) = weak.upgrade() else {
                    return;
                };
                let (project, machine) =
                    pool_configs(&text, DeclDefaults::from_settings(&settings));
                let declared = broker.declare(project, machine);
                drop(broker);
                if let Err(error) = declared.await {
                    log::warn!("pools: declaring the pools of commit {commit}: {error:#}");
                }
            }
        })
        .detach();
}
