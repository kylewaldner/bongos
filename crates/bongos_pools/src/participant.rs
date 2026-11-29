//! The writer participant of the pools: when this process becomes a project's writer it
//! opens the project's broker (the project store on the writer, the machine store, the pools of
//! the verified commit's `pools/pools.toml`, guard scripts from a pinned copy of it) and serves it
//! to the checks; in a handover it drains the broker, and on a take-back it undrains and starts it
//! again, asking what the drain gave up under new tickets. A start after a handover that finished
//! (the broker drained and was never undrained: the host wrote meanwhile) opens a fresh broker
//! over the store as the host left it. Each new verified commit declares its pools again, so a
//! pool that lands is known to the broker before a lane job of that commit asks for it. With
//! hooks installed, the work directories of lanes that no longer exist are swept when the writer
//! starts and whenever a verified commit changes the lane table. With queues installed, each
//! verified commit's `queues/queues.toml` sets the project's queues, and the claimed items' tasks
//! are read again after every write of the `queues` namespace.

use std::rc::{Rc, Weak};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_engine_host::WriterParticipant;
use bongos_lanes::{LANES_FILE, LANES_FOLDER};
use bongos_pools_model::{PoolScope, QUEUES_NAMESPACE, parse_pools};
use bongos_project_repo::{ProjectRepo, RepoEvent, StateEvent, StateWriter};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work::OpenProjectRepos;
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, Stream, StreamExt as _};
use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use settings::Settings as _;

use crate::broker::{BrokerParts, BrokerTiming, MachineStores, PoolBroker};
use crate::checks::PoolsForChecks;
use crate::goals::TaskGoals;
use crate::guards::SystemGuardReaders;
use crate::hooks::Hooks;
use crate::queues::{QueueBook, QueueClaims};
use crate::{
    DeclDefaults, POOLS_FILE, PoolConfig, PoolsSettings, ProjectRef, ProjectStore, QUEUES_FILE,
    StoreContext,
};

/// Opens, drains and restarts the broker of each project this process holds the writer of.
pub struct PoolsParticipant {
    checks: Rc<PoolsForChecks>,
    goals: Option<TaskGoals>,
    hooks: Option<Hooks>,
    queues: Option<(QueueBook, QueueClaims)>,
}

impl PoolsParticipant {
    pub fn new(checks: Rc<PoolsForChecks>) -> PoolsParticipant {
        PoolsParticipant {
            checks,
            goals: None,
            hooks: None,
            queues: None,
        }
    }

    /// Keeps `book` set to the queues of each verified commit, and `claims` to the claimed items
    /// of the store, from each start on.
    pub fn with_queues(mut self, book: QueueBook, claims: QueueClaims) -> PoolsParticipant {
        self.queues = Some((book, claims));
        self
    }

    /// Sweeps the hooks' work directories of lanes that are gone, at each start and each change of
    /// the lane table.
    pub fn with_hooks(mut self, hooks: Hooks) -> PoolsParticipant {
        self.hooks = Some(hooks);
        self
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
        let hooks = self.hooks.clone();
        let foreground = cx.foreground_executor().clone();
        let background = cx.background_executor().clone();
        let async_cx = cx.to_async();
        // Subscribed before the broker opens, so a commit that lands meanwhile is not missed.
        let events = repo.repo_events();
        let project = project.to_string();
        let writer = repo.state().and_then(|state| state.writer()).cloned();
        if let (Some((book, claims)), Some(writer)) = (&self.queues, &writer) {
            watch_claims(&project, writer, book.clone(), claims.clone(), cx);
        }
        let queues = self.queues.clone().zip(writer);
        cx.foreground_executor()
            .spawn(async move {
                let read = read_commit(repo.clone(), background.clone());
                let changed = sweep_on_change(project.clone(), hooks, async_cx);
                let changed = keep_queues(project.clone(), queues, changed);
                match open_broker(repo.clone(), settings.clone(), foreground, background).await {
                    Ok(broker) => {
                        redeclare_on_new_commits(
                            &broker,
                            events,
                            settings,
                            read.clone(),
                            changed.clone(),
                        );
                        checks.insert(broker);
                        if let Ok(Some(verified)) = repo.verified_commit()
                            && let Ok(texts) = read(verified.0).await
                        {
                            changed(&texts);
                        }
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

/// The texts of a commit's definitions that this feature reads.
#[derive(Debug, Clone, PartialEq)]
pub struct CommitTexts {
    /// `pools/pools.toml`; empty when the commit has none.
    pub pools: String,
    /// `lanes/lanes.toml`; `None` when the commit has none.
    pub lanes: Option<String>,
    /// `queues/queues.toml`; empty when the commit has none.
    pub queues: String,
}

/// Reads [`CommitTexts`] of a commit.
pub type ReadCommit = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<CommitTexts, String>>>;

/// Tells what a commit changed in the definitions: called with each commit's texts.
pub type OnCommit = Rc<dyn Fn(&CommitTexts)>;

/// Reads the texts of a commit of `repo` from its master copy, the files off the main thread.
fn read_commit(repo: ProjectRepo, background: BackgroundExecutor) -> ReadCommit {
    Rc::new(move |commit| {
        let repo = repo.clone();
        let background = background.clone();
        async move {
            let pin = repo
                .materialize(&commit)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let definitions = pin.path().join(DEFINITIONS_DIR);
            let texts = background
                .spawn(async move {
                    CommitTexts {
                        pools: std::fs::read_to_string(definitions.join(POOLS_FILE))
                            .unwrap_or_default(),
                        lanes: std::fs::read_to_string(
                            definitions.join(LANES_FOLDER).join(LANES_FILE),
                        )
                        .ok(),
                        queues: std::fs::read_to_string(definitions.join(QUEUES_FILE))
                            .unwrap_or_default(),
                    }
                })
                .await;
            drop(pin);
            Ok(texts)
        }
        .boxed_local()
    })
}

/// Sweeps `hooks`' work directories when a commit's lane table differs from the last one seen
/// (the first one always counts).
fn sweep_on_change(project: String, hooks: Option<Hooks>, cx: AsyncApp) -> OnCommit {
    let seen: Rc<std::cell::RefCell<Option<Option<String>>>> = Rc::default();
    Rc::new(move |texts| {
        let Some(hooks) = &hooks else {
            return;
        };
        if seen.borrow().as_ref() == Some(&texts.lanes) {
            return;
        }
        *seen.borrow_mut() = Some(texts.lanes.clone());
        let sweeping = cx.update(|cx| hooks.sweep(&project, texts.lanes.as_deref(), cx));
        sweeping.detach();
    })
}

/// `changed`, after setting the queues of `project` in the book to each commit's, and reading the
/// claims again with them.
fn keep_queues(
    project: String,
    queues: Option<((QueueBook, QueueClaims), Arc<StateWriter>)>,
    changed: OnCommit,
) -> OnCommit {
    let Some(((book, claims), writer)) = queues else {
        return changed;
    };
    Rc::new(move |texts| {
        book.set_text(&project, &texts.queues);
        refresh_claims(&project, &writer, &book, &claims);
        changed(texts);
    })
}

fn refresh_claims(project: &str, writer: &StateWriter, book: &QueueBook, claims: &QueueClaims) {
    if let Err(error) = writer.read(|read| claims.refresh(project, read, book)) {
        log::error!("queues: reading the claims of {project}: {error:#}");
    }
}

/// Reads the claims of `project` now and after every write of the `queues` namespace, while the
/// writer lives.
fn watch_claims(
    project: &str,
    writer: &Arc<StateWriter>,
    book: QueueBook,
    claims: QueueClaims,
    cx: &mut App,
) {
    refresh_claims(project, writer, &book, &claims);
    let mut events = writer.subscribe();
    let weak = Arc::downgrade(writer);
    let project = project.to_string();
    cx.foreground_executor()
        .spawn(async move {
            while let Some(event) = events.next().await {
                let StateEvent::Changed { namespaces, .. } = event;
                if !namespaces
                    .iter()
                    .any(|namespace| namespace == QUEUES_NAMESPACE)
                {
                    continue;
                }
                let Some(writer) = weak.upgrade() else {
                    break;
                };
                refresh_claims(&project, &writer, &book, &claims);
            }
            claims.forget(&project);
        })
        .detach();
}

/// Declares the pools of every new verified commit of `events` with `broker`, while it lives.
pub(crate) fn redeclare_on_new_commits(
    broker: &Rc<PoolBroker>,
    mut events: impl Stream<Item = RepoEvent> + Unpin + 'static,
    settings: PoolsSettings,
    read: ReadCommit,
    changed: OnCommit,
) {
    let weak: Weak<PoolBroker> = Rc::downgrade(broker);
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
                let texts = match read(commit.clone()).await {
                    Ok(texts) => texts,
                    Err(error) => {
                        log::warn!("pools: reading the pools of commit {commit}: {error}");
                        continue;
                    }
                };
                changed(&texts);
                let Some(broker) = weak.upgrade() else {
                    return;
                };
                let (project, machine) =
                    pool_configs(&texts.pools, DeclDefaults::from_settings(&settings));
                let declared = broker.declare(project, machine);
                drop(broker);
                if let Err(error) = declared.await {
                    log::warn!("pools: declaring the pools of commit {commit}: {error:#}");
                }
            }
        })
        .detach();
}
