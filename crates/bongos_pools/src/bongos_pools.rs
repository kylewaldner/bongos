//! Pools, queues and triggers for bongos, on top of `bongos_pools_model`: the `pools`, `queues`,
//! `triggers` and `hooks` settings; the `pools`, `queues` and `triggers` definition folders and
//! their validators; the lane table keys this feature reads (`pulls`, and the binding's `pools`
//! and `hooks`); and the `pool-references` landing check, which also runs in `workflow: validate`.
//!
//! Nothing is registered while `pools.enabled` is false. The first time it is true everything is
//! registered; the registries keep no way to take a folder, a check or a hook back, so while it
//! is false again they report nothing, and the lane table refuses its keys again.
//!
//! The pool stores ([`ProjectStore`], [`MachineStore`], [`transact_mixed`]) keep the tables the
//! grant rule works on; under a remote authority the project pools' holds live on the remote
//! instead ([`RemotePoolStore`], which the broker then uses through [`ProjectPools`]), and so may
//! the queues' items ([`RemoteQueueStore`]) and the triggers' last-fired marks
//! ([`RemoteTriggerMarks`]), which nothing uses yet. The
//! [`PoolBroker`] of each project this process is the writer of drives them; it is opened, drained and restarted by the [`PoolsParticipant`] and served to the task
//! checks as [`PoolsForChecks`], both registered once `pools.enabled` is on. The same brokers
//! serve the workflow nodes' `needs` ([`PoolsNodes`], set as the engine's node admission, with the
//! validator of a node's `needs` and the status source of its waiting keys), and the lane jobs'
//! binding `pools` ([`JobPools`], a job hook, with the text of a lane waiting on a pool). The
//! binding's `hooks` run through [`hooks::Hooks`], plugged into the same job hook. Queue items are
//! pushed with [`Queues::push`] and claimed by lanes in their picks through [`QueuePulls`], a pick
//! extension; [`QueueClaims`] makes a claimed item's task started for the landings. The
//! project's triggers ([`Triggers`], kept in a [`TriggerBook`]) fire in the writer, a timer's
//! slots by one scheduler per project, and each firing's start is kept in the broker's
//! [`InFlightStarts`]. The Lanes view's Pools, Queues and Triggers sections and the `lanes: start`
//! summary's sections ([`lanes_sections`]) read the state store, the machine file and the verified
//! commit's definitions, so a client window shows them too. The actions (`pool: release`,
//! `queue: show`, `trigger: fire`, `hook: show` and the others, in [`actions`]) go through the
//! writer's host commands and are hidden from the palette while `pools.enabled` is false.

pub mod broker;
pub mod checks;
mod declare;
pub mod flaky_queue;
mod goals;
mod guards;
pub mod hooks;
mod hooks_system;
pub mod host_commands;
pub mod hosted_pass;
pub mod lanes;
pub mod lanes_sections;
mod machine_store;
mod mixed;
pub mod nodes;
mod participant;
mod project_pools;
mod project_store;
pub mod queue_links;
pub mod queues;
mod queues_exporter;
mod read_modes;
mod references;
mod remote_ledgers;
pub mod remote_pools;
pub mod remote_queues;
pub mod remote_triggers;
pub mod run_release;
pub mod scope_facts;
pub mod self_healing;
mod settings;
mod shows;
pub mod step_push;
mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod store_test_support;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod trigger_conditions;
pub mod trigger_items;
pub mod trigger_push;
pub mod trigger_scheduler;
pub mod trigger_stops;
pub mod triggers;
mod triggers_exporter;
pub mod wait_graph_source;

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ::settings::{Settings as _, SettingsStore};
use bongos_checks::CheckPoolsRegistry;
use bongos_checks::flaky_seams::FlakyQueueRegistry;
use bongos_engine_host::{HostBusySources, WriterParticipants};
use bongos_lanes::{PickExtensions, WaitTextFormatters};
use bongos_project_repo::{
    CheckInput, CheckOutcome, CheckPhase, CheckSettings, DefinitionFolders, DefinitionRuleSet,
    LandingCheck, LandingChecks, LiveSources, OwnedTreeFiles, TreeFiles, problems_of,
};
use bongos_project_repo_model::Problem as FolderProblem;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::{NodeNeeds, NodeStatusSources, RunStatus, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::{Definition, DefinitionSource, Diagnostic, Severity, hook_folder};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, Global};

pub use broker::{
    BrokerParts, BrokerTiming, GivenUp, HoldId, Lease, MachineStores, PoolBroker, PoolsEvent,
    Refused, ReleaseWhy, Request, StatusSource, StoreKind, WaitStatus51, Waiting,
};
pub use checks::PoolsForChecks;
pub use declare::{
    DeclDefaults, Declaration, DeclareOutcome, KindClash, PoolConfig, ProjectRef, SizeWarning,
};
pub use goals::TaskGoals;
pub use guards::{GuardReaders, ScriptOutput, ScriptRun, SystemGuardReaders};
pub use hooks::{HookPoints, Hooks, PoolsProfileSource, PoolsProfiles};
pub use lanes::{
    AfterGrant, ArrivedCheck, ArrivedFirst, JobEndStep, JobPools, LaneTableAt, TreeCreatedStep,
    arrived_first_reason, binding_needs, clock_text, pool_wait_text, repository_lane_table,
    wait_detail,
};
pub use lanes_sections::{
    DefinitionTexts, PoolsViewSource, Row, StoreViewSource, SummaryPart, Target, ViewFacts,
    duration_text, guard_text, on_facts_changed, register_summary_sections,
};
pub use machine_store::{
    LOCK_FILE, LOCK_RETRY, LockBusy, LockWait, MACHINE_FILE, MACHINE_SCHEMA, MachineFile,
    MachineStore, PoolMeta, machine_store_dir,
};
pub use mixed::{
    MachineHalfUnwritten, MixedTransacted, transact_mixed, transact_mixed_in_background,
    transact_mixed_remote,
};
pub use nodes::{
    PoolsNodeAdmission, PoolsNodes, node_needs, parse_node_needs, validate_node_needs, wait_line,
};
pub use participant::{
    Notices, PoolsParticipant, host_notice, keeps_broker_on_start, pool_configs,
};
pub use project_pools::ProjectPools;
pub use project_store::{
    POOL_KEY_PREFIX, POOLS_NAMESPACE, ProjectPoolsReader, ProjectStore, TABLE_KEY,
    read_project_table,
};
pub use queue_links::{LINKS_OFF, LinkRefusal, LinkTasks, Links, TasksSource};
pub use queues::{
    CLAIMS_SOURCE, Clock, EXHAUSTED_PREFIX, ExhaustedNotice, HealSeed, NEEDS_YOU_PREFIX,
    PushRefused, Pushed, QUEUE_WORK, QueueBook, QueueClaims, QueueClaimsSource, QueueEvent,
    QueueEvents, QueueLimits, QueuePulls, Queues, QueuesParts, RECONCILE_KEY, Reconciled,
    RemoteQueues, RepairRule, RunItemClaim, clear_refused, clear_refused_in, exhausted_action,
    exhausted_text, item_unattended, needs_you_text, owed_needs_you, read_all_items, read_items,
    repair_depth_of, system_clock, take_exhausted_notices, unattended_source,
};
pub use queues_exporter::{QUEUES_EXPORT_NAMESPACE, QueuesExporter};
pub use references::{
    HOSTED_FILE, HealingReference, LANE_TABLE, LANE_TABLE_KEYS, NameResolver, OtherWorkflows,
    POOLS_FILE, POOLS_FOLDER, QUEUES_FILE, QUEUES_FOLDER, ReferenceInputs, TRIGGERS_FILE,
    TRIGGERS_FOLDER, UNRESOLVED_WORKFLOW, WorkflowText, items_may_lack_task, read_inputs,
    reference_problems, unresolved_workflow,
};
pub use remote_pools::{
    DEFAULT_LOCK_EXPIRY_SECONDS, HoldView, PoolRecord, PoolView, RemoteHold, RemotePoolStore,
    RemotePoolsView,
};
pub use remote_queues::{
    ItemView, PlannedTake, QueueRecord, RemoteItem, RemoteQueueStore, RemoteQueueView,
    SecondsClock, queue_key,
};
pub use remote_triggers::{
    MarkOutcome, PendingTip, RemoteFire, RemoteTriggerMarks, TipOutcome, TriggerMark, trigger_key,
};
pub use run_release::{HoldLevel, ReleaseFilter, ReleasedHold, reacquire_run, release_run};
pub use scope_facts::{GraphScopeFacts, ScopeFacts};
pub use settings::{HooksSettings, PoolsSettings, QueuesSettings, TriggersSettings};
pub use shows::{
    EffectiveLines, HISTORY_SHOWN, HoldFacts, effective_lines, holds_of, hook_show_text,
    next_slots, pools_dump_text, release_question, trigger_show_text,
};
pub use store::{PoolStore, ProcessProbe, StoreContext, Transacted, system_now, this_host};
pub use trigger_scheduler::{TriggerBook, WAKE_AT_MOST, Zone, slot_after, slot_label};
pub use triggers::{
    AppTriggerHost, FIRING_IN_PROGRESS, FireOutcome, FiredItem, Firing, FiringKind, FiringMarker,
    FiringResult, HANDED_BACK_WHY, HOSTED_ROLE_VARIABLE, HistoryEntry, HostedRole, InFlightStart,
    InFlightStarts, LanesStarter, OUTSIDE_SLOT, PreflightCheck, RecordResult, SettledMarkers,
    TRIGGERS_COMMANDS, TRIGGERS_NAMESPACE, TriggerClock, TriggerEvent, TriggerEvents, TriggerHost,
    TriggerLimits, TriggerPreflight, TriggerQueues, TriggerRecord, Triggers, TriggersCommand,
    TriggersParts, consumer_unattended, preflight_refusal_text, preflight_timeout_text,
    push_fields, read_trigger, source_text, system_trigger_clock, trigger_overrides,
};
pub use triggers_exporter::{TRIGGERS_EXPORT_NAMESPACE, TRIGGERS_STATE_FILE, TriggersExporter};

/// The name of the landing check over the references between folders.
pub const POOL_REFERENCES: &str = "pool-references";

/// Whether `pools.enabled` is on now. The folder validators and the validation hook are plain
/// functions with no app, so they read it here.
static ENABLED: AtomicBool = AtomicBool::new(false);

fn enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// What this process registered.
#[derive(Default)]
struct Registration {
    /// Whether the folders, the landing check, the validation hook, the checks' pools and the
    /// writer participant were registered.
    registered: bool,
    /// The pools served to the checks, one broker per project this process is the writer of.
    checks: Option<Rc<PoolsForChecks>>,
    /// The workflow nodes' waits and leases over the same brokers.
    nodes: Option<Rc<PoolsNodes>>,
    /// The lane jobs' binding pools over the same brokers.
    jobs: Option<JobPools>,
    /// The lane jobs' maintenance hooks.
    hooks: Option<Hooks>,
    /// The queues of each project this process is the writer of.
    queues: Option<QueueBook>,
    /// The claimed items of each project, as last read.
    claims: Option<QueueClaims>,
    /// The triggers of each project this process is the writer of.
    triggers: Option<TriggerBook>,
    /// What the Lanes view's sections and the actions read.
    view_source: Option<Arc<dyn PoolsViewSource>>,
}

impl Global for Registration {}

/// Registers the settings and the `trigger-conditions` state apply hooks, and everything else
/// once `pools.enabled` is on.
pub fn init(cx: &mut App) {
    // Before any project opens: the first writer seals the registry. The hooks find nothing to do
    // until a writer's triggers declare a condition.
    trigger_conditions::register_hooks(cx);
    PoolsSettings::register(cx);
    QueuesSettings::register(cx);
    TriggersSettings::register(cx);
    HooksSettings::register(cx);
    cx.set_global(Registration::default());
    // The handlers refuse while `pools.enabled` is off, so they are served from the start.
    host_commands::register(cx);
    read_modes::register(cx);
    sync_registration(cx);
    cx.observe_global::<SettingsStore>(sync_registration)
        .detach();
    wait_graph_source::register(cx);
    hosted_pass::install(cx);
    // A trigger's lanes start works with no window; the views' half may install its own.
    LanesStarter::install_engine(cx);
}

/// Whether the folders, the landing check and the validation hook are registered in this app.
pub fn is_registered(cx: &App) -> bool {
    cx.try_global::<Registration>()
        .is_some_and(|registration| registration.registered)
}

fn sync_registration(cx: &mut App) {
    let enabled = PoolsSettings::get_global(cx).enabled;
    ENABLED.store(enabled, Ordering::SeqCst);
    // The reference check of `workflow: validate` follows the setting through the registry.
    if enabled {
        DefinitionFolders::register_hook(
            bongos_workflow_model::ValidationHook::new(workflow_reference_diagnostics),
            cx,
        );
    } else {
        DefinitionFolders::unregister_hook(
            &bongos_workflow_model::ValidationHook::new(workflow_reference_diagnostics),
            cx,
        );
    }
    lanes::sync_keys(enabled, cx);
    if enabled {
        step_push::follow_project_writes(cx);
    } else if bongos_workflow::project_writes::queue_push_sink(cx).is_some() {
        bongos_workflow::project_writes::clear_queue_push_sink(cx);
    }
    if !enabled || is_registered(cx) {
        return;
    }
    cx.default_global::<Registration>().registered = true;
    let mut rules = DefinitionRuleSet::new();
    contribute(
        &mut rules,
        &CheckSettings::empty().with(ENABLED_KEY, enabled.into()),
    );
    DefinitionFolders::register_all(&rules, cx);
    let wiring =
        bongos_workflow::EngineExtensions::update(cx, |extensions| extensions.wiring.clone());
    LandingChecks::register(Arc::new(PoolReferences::new(wiring)), cx);
    let goals = TaskGoals::default();
    let checks = PoolsForChecks::new();
    let check_goals = goals.clone();
    checks.set_task_goals(move |task| check_goals.goal(task));
    CheckPoolsRegistry::set(checks.clone(), cx);
    let flaky = flaky_queue::PoolsFlakyQueue::for_app(cx);
    flaky_queue::install(&flaky, cx);
    FlakyQueueRegistry::set(Rc::new(flaky), cx);
    let hooks = Hooks::new(hooks::HooksParts {
        host: Rc::new(hooks_system::SystemHookHost),
        runner: Rc::new(hooks_system::ProgramHookRunner::default()),
        brokers: checks.clone(),
        background: cx.background_executor().clone(),
    });
    let book = QueueBook::default();
    let claims = QueueClaims::default();
    let remote_queues = RemoteQueues::default();
    cx.set_global(remote_queues.clone());
    let pulls = Arc::new(
        QueuePulls::new(book.clone(), system_clock())
            .with_claims(claims.clone())
            .with_remotes(remote_queues),
    );
    let queue_events = QueueEvents::default();
    cx.set_global(queue_events.clone());
    let trigger_book = TriggerBook::default();
    let trigger_events = TriggerEvents::default();
    cx.set_global(trigger_events.clone());
    WriterParticipants::register(
        Rc::new(
            PoolsParticipant::new(checks.clone())
                .with_goals(goals.clone())
                .with_hooks(hooks.clone())
                .with_queues(book.clone(), claims.clone())
                .with_queue_pulls(pulls.clone(), queue_events)
                .with_triggers(trigger_book.clone(), trigger_events),
        ),
        cx,
    );
    let project_hooks = bongos_project_repo::project_hooks_or_install(cx);
    QueuesExporter::register(&project_hooks);
    TriggersExporter::register(&project_hooks);
    sync_queue_limits(&pulls, cx);
    let limits = pulls.clone();
    let following = pulls.links_flag();
    let linked = book.clone();
    cx.observe_global::<SettingsStore>(move |cx| {
        // A change of `queues.links` changes what free lanes take and which tasks are held, so
        // each project's lanes look for work again, once this update ends.
        if sync_queue_limits(&limits, cx) {
            let projects = linked.projects();
            cx.defer(move |cx| {
                for project in projects {
                    bongos_lanes::pick_now_in(&project, cx);
                }
            });
        }
    })
    .detach();
    PickExtensions::register(pulls, cx);
    clear_refused_on_run_ends(cx);
    LiveSources::register(Arc::new(claims.source()), cx);
    {
        let wiring =
            bongos_workflow::extensions::EngineExtensions::update(cx, |e| e.wiring.clone());
        NodeNeeds::set(&wiring, validate_node_needs);
    }
    let nodes = register_nodes(checks.clone(), cx);
    let jobs = JobPools::new(
        checks.clone(),
        repository_lane_table(),
        cx.foreground_executor().clone(),
    );
    jobs.set_task_goals(goals);
    jobs.set_arrived_first(queues::arrivals_following(book.clone(), following));
    hooks.plug_into(&jobs);
    jobs.install(cx);
    WaitTextFormatters::register(pool_wait_text, cx);
    let view_source: Arc<dyn PoolsViewSource> = Arc::new(StoreViewSource::default());
    register_summary_sections(view_source.clone(), cx);
    let registration = cx.default_global::<Registration>();
    registration.queues = Some(book);
    registration.claims = Some(claims);
    registration.checks = Some(checks);
    registration.nodes = Some(nodes);
    registration.jobs = Some(jobs);
    registration.hooks = Some(hooks);
    registration.triggers = Some(trigger_book.clone());
    registration.view_source = Some(view_source);
    register_host_busy(trigger_book, cx);
    for hook in cx.default_global::<RegisteredHooks>().0.clone() {
        hook(cx);
    }
}

/// What the views' half of the app wants done once `pools.enabled` has registered everything.
#[derive(Default)]
struct RegisteredHooks(Vec<Rc<dyn Fn(&mut App)>>);

impl Global for RegisteredHooks {}

/// Runs `hook` once `pools.enabled` has registered the pools (at once when it has already), for
/// what reads [`view_source`] and the other registered state.
pub fn on_registered(hook: impl Fn(&mut App) + 'static, cx: &mut App) {
    let hook: Rc<dyn Fn(&mut App)> = Rc::new(hook);
    cx.default_global::<RegisteredHooks>().0.push(hook.clone());
    if is_registered(cx) {
        hook(cx);
    }
}

/// Asks an engine host to stay while a firing of `book`'s triggers is in progress (until its run
/// has started or the firing has failed, at the latest at the preflight's timeout) and, with
/// `triggers.keep_host_alive` on, while a project it writes has a timer trigger.
pub fn register_host_busy(book: TriggerBook, cx: &mut App) {
    let firings = book.clone();
    HostBusySources::register(Rc::new(move |_| firings.firing_in_progress()), cx);
    HostBusySources::register_keep_alive(
        Rc::new(move |cx| {
            TriggersSettings::try_get(cx).is_some_and(|settings| settings.keep_host_alive)
                && book.has_scheduled_timer(cx)
        }),
        cx,
    );
}

/// The triggers of each project this process is the writer of, once `pools.enabled` registered
/// them: [`Triggers::fire`] of a project's entry fires one.
pub fn trigger_book(cx: &App) -> Option<TriggerBook> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.triggers.clone())
}

/// Answers whether `queues.links` changed.
fn sync_queue_limits(pulls: &QueuePulls, cx: &App) -> bool {
    let settings = QueuesSettings::get_global(cx);
    pulls.set_limits(QueueLimits {
        max_attempts: settings.max_attempts,
        failures_kept: settings.failures_kept,
    });
    pulls.set_fix_scope(settings.fix_scope);
    pulls.set_links(settings.links)
}

/// Clears the refused starts of a workflow's items whenever one of its runs succeeds or is
/// cancelled (any run, a lane's or a person's): an instance it held is free again. A failed run
/// can still be retried, so it holds its instance until it is closed.
fn clear_refused_on_run_ends(cx: &mut App) {
    WorkflowEngine::observe(cx, |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if !matches!(state, RunStatus::Succeeded | RunStatus::Cancelled) {
            return;
        }
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return;
        };
        let Some(project) = engine.run_project_id(run) else {
            return;
        };
        let Some(workflow) = engine
            .lifecycle()
            .record(run)
            .map(|record| record.workflow.clone())
        else {
            return;
        };
        let writer = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
            .and_then(|repo| repo.state().and_then(|state| state.writer()).cloned());
        if let Some(writer) = writer
            && let Err(error) = clear_refused(&writer, Some(&workflow))
        {
            log::error!("queues: clearing the refused starts of {workflow}: {error:#}");
        }
    });
}

/// What the Lanes view's sections and the actions read, once `pools.enabled` registered it.
pub fn view_source(cx: &App) -> Option<Arc<dyn PoolsViewSource>> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.view_source.clone())
}

/// Sets the pools served to the checks as `checks` and nothing else registered, for the views'
/// tests.
#[cfg(any(test, feature = "test-support"))]
pub fn set_pools_for_checks_for_test(checks: Rc<PoolsForChecks>, cx: &mut App) {
    cx.set_global(Registration {
        checks: Some(checks),
        ..Default::default()
    });
}

/// The effective values of the only open project, for the settings page: nothing while pools are
/// off or no single project is open.
pub fn effective_settings(cx: &App) -> Option<EffectiveLines> {
    let source = view_source(cx)?;
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        return None;
    };
    let facts = source.facts(cx).ok()?;
    Some(effective_lines(
        &loaded.repo().location().id,
        &facts,
        QueuesSettings::get_global(cx).max_attempts,
    ))
}

/// The lane jobs' hooks, once `pools.enabled` registered them.
pub fn hooks(cx: &App) -> Option<Hooks> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.hooks.clone())
}

/// The queues of each project this process is the writer of, once `pools.enabled` registered
/// them.
pub fn queue_book(cx: &App) -> Option<QueueBook> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.queues.clone())
}

/// The claimed queue items of each project, once `pools.enabled` registered them.
pub fn queue_claims(cx: &App) -> Option<QueueClaims> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.claims.clone())
}

/// The lane jobs' side of the pools, once `pools.enabled` registered it.
pub fn job_pools(cx: &App) -> Option<JobPools> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.jobs.clone())
}

/// Serves the workflow nodes' `needs` from `brokers`: the engine's node admission (a grant wakes
/// the engine), and the status line of a key waiting for its pools.
fn register_nodes(brokers: Rc<PoolsForChecks>, cx: &mut App) -> Rc<PoolsNodes> {
    let projects = cx.to_async();
    let project_of = Box::new(move |run: &str| {
        projects.update(|cx| {
            cx.try_global::<WorkflowEngine>()
                .and_then(|engine| engine.run_project_id(run))
        })
    });
    let (nodes, admission) = PoolsNodes::new(brokers, project_of, cx.foreground_executor().clone());
    let engine = cx.to_async();
    nodes.set_wake(move || {
        engine.update(|cx| {
            if let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() {
                engine.wake(cx);
            }
            NodeStatusSources::changed(cx);
        });
    });
    bongos_workflow::register_admission(Box::new(admission), cx);
    NodeStatusSources::register_waiting(nodes.clone(), cx);
    nodes
}

/// The workflow nodes' side of the pools, once `pools.enabled` registered it.
pub fn pools_nodes(cx: &App) -> Option<Rc<PoolsNodes>> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.nodes.clone())
}

/// The pools served to the checks, once `pools.enabled` registered them.
pub fn pools_for_checks(cx: &App) -> Option<Rc<PoolsForChecks>> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.checks.clone())
}

/// The problems of the declaration file `file` when `path` (relative to `definitions/`) is it.
fn validate_declarations(
    path: &Path,
    text: &str,
    file: &str,
    validate: fn(&str, &str) -> Vec<bongos_pools_model::Problem>,
) -> Vec<FolderProblem> {
    if !enabled() {
        return Vec::new();
    }
    declaration_problems(path, text, file, validate)
}

/// [`validate_declarations`] with no look at whether pools are on: the folders contributed to a
/// rule set are there only while `pools.enabled` is on in the settings that built it.
fn declaration_problems(
    path: &Path,
    text: &str,
    file: &str,
    validate: fn(&str, &str) -> Vec<bongos_pools_model::Problem>,
) -> Vec<FolderProblem> {
    if path != Path::new(file) {
        return Vec::new();
    }
    validate(file, text)
        .into_iter()
        .map(|problem| FolderProblem {
            path: problem.file,
            reason: format!("line {}: {}", problem.line, problem.message),
        })
        .collect()
}

/// The validator of the `pools` folder: `pools/pools.toml`; guard scripts are not judged here.
pub fn validate_pools_folder(path: &Path, text: &str) -> Vec<FolderProblem> {
    validate_declarations(path, text, POOLS_FILE, bongos_pools_model::validate_pools)
}

/// The validator of the `queues` folder: `queues/queues.toml`.
pub fn validate_queues_folder(path: &Path, text: &str) -> Vec<FolderProblem> {
    validate_declarations(path, text, QUEUES_FILE, bongos_pools_model::validate_queues)
}

/// The validator of the `triggers` folder: `triggers/triggers.toml`.
pub fn validate_triggers_folder(path: &Path, text: &str) -> Vec<FolderProblem> {
    validate_declarations(
        path,
        text,
        TRIGGERS_FILE,
        bongos_pools_model::validate_triggers,
    )
}

/// The setting that turns pools, and with them their folders, on.
const ENABLED_KEY: &str = "pools.enabled";

/// Adds the `pools`, `queues` and `triggers` folders, the name of the `pool-references` check and
/// that check over the files of a tree (with the workflow resolver of the rule set it runs in) to
/// `set` while `pools.enabled` is on in `settings`. The tree check reads no process state; a
/// workflow name that rule set's resolver does not resolve may be in this machine's profile or
/// user layer, so its problem is machine dependent.
pub fn contribute(set: &mut DefinitionRuleSet, settings: &CheckSettings) {
    if !settings.bool_at(ENABLED_KEY, false) {
        return;
    }
    set.add_check_name(POOL_REFERENCES);
    set.add_hook(bongos_workflow_model::ValidationHook::new(
        workflow_reference_diagnostics,
    ));
    // What the app registers while pools are on, for a check that has no app.
    for key in LANE_TABLE_KEYS {
        set.add_lane_table_key(key);
    }
    set.set_needs(parse_node_needs);
    set.add_tree_check(POOL_REFERENCES, |files, rules| {
        let rules = rules.clone();
        let unresolved = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let asked = unresolved.clone();
        let other = OtherWorkflows::Resolver(NameResolver::new(move |name| {
            let found = rules.workflow_resolves(name);
            if !found {
                asked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(name.to_string());
            }
            found
        }));
        let outcome = reference_outcome(files, other);
        let unresolved = unresolved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let machine_dependent =
            |line: &str| unresolved_workflow(line).is_some_and(|name| unresolved.contains(name));
        problems_of(POOL_REFERENCES, &outcome, &machine_dependent)
    });
    set.add_folder(POOLS_FOLDER, |path, text| {
        declaration_problems(path, text, POOLS_FILE, bongos_pools_model::validate_pools)
    });
    set.add_folder(QUEUES_FOLDER, |path, text| {
        declaration_problems(path, text, QUEUES_FILE, bongos_pools_model::validate_queues)
    });
    set.add_folder(TRIGGERS_FOLDER, |path, text| {
        declaration_problems(
            path,
            text,
            TRIGGERS_FILE,
            bongos_pools_model::validate_triggers,
        )
    });
}

/// The `pool-references` landing check (`InQueue`): [`reference_problems`] over the change's
/// definitions, each problem one line naming its file and line.
pub struct PoolReferences {
    wiring: Arc<bongos_workflow::EngineWiring>,
}

impl PoolReferences {
    /// The check reading the workflow folders of the engine of `wiring`.
    pub fn new(wiring: Arc<bongos_workflow::EngineWiring>) -> Self {
        Self { wiring }
    }
}

impl LandingCheck for PoolReferences {
    fn name(&self) -> &str {
        POOL_REFERENCES
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let definitions = input.root.join(DEFINITIONS_DIR);
        let other_layers = self.wiring.resolver_dirs();
        async move {
            if !enabled() {
                return CheckOutcome::Pass;
            }
            let files = OwnedTreeFiles::read(&definitions);
            let other = other_layers.map_or(OtherWorkflows::Unknown, OtherWorkflows::Layers);
            reference_outcome(&files.view(), other)
        }
        .boxed()
    }
}

/// The outcome of `pool-references` over the files of a tree: a failure with one line per
/// problem, naming its file and line, or a pass. The landing check and the tree check run this.
pub fn reference_outcome(files: &TreeFiles, other: OtherWorkflows) -> CheckOutcome {
    let inputs = read_inputs(files, other);
    CheckOutcome::from_refusals(
        reference_problems(&inputs)
            .iter()
            .map(ToString::to_string)
            .collect(),
    )
}

/// The validation hook of `workflow: validate`: the reference problems found in this workflow's
/// own file (an undeclared pool in a node's `needs`, a task input or a merge node of a workflow
/// that a `pulls` entry or a trigger runs with no task), as errors on their lines. It is added to
/// a rule set only while `pools.enabled` is on ([`contribute`]), and reads the project's
/// definitions through `source`; a source with no `project.toml` is not a project's, so a user's
/// or shipped workflow reports nothing. It reads no other layers (the folders the engine set are
/// [`bongos_workflow::EngineWiring::resolver_dirs`]); see
/// [`workflow_reference_diagnostics_over`] to give them.
pub fn workflow_reference_diagnostics(
    definition: &Definition,
    source: &dyn DefinitionSource,
) -> Vec<Diagnostic> {
    if source.read(PROJECT_FILE).is_err() {
        return Vec::new();
    }
    // A hook is a plain function with no engine in hand, so it reads no other layers.
    workflow_reference_diagnostics_over(definition, source, OtherWorkflows::Unknown)
}

/// [`workflow_reference_diagnostics`] with the workflows outside the project given as `other`,
/// so it reads no process state and, with no [`OtherWorkflows::Layers`], nothing but `source`.
pub fn workflow_reference_diagnostics_over(
    definition: &Definition,
    source: &dyn DefinitionSource,
    other: OtherWorkflows,
) -> Vec<Diagnostic> {
    if source.read(PROJECT_FILE).is_err() {
        return Vec::new();
    }
    let label = hook_folder(definition);
    let files = OwnedTreeFiles::from_source(source);
    let inputs = read_inputs(&files.view(), other);
    reference_problems(&inputs)
        .into_iter()
        .filter(|problem| problem.file == label)
        .map(|problem| Diagnostic {
            node: None,
            line: problem.line,
            severity: Severity::Error,
            message: problem.message,
        })
        .collect()
}

#[cfg(test)]
mod broker_tests;
#[cfg(test)]
mod checks_tests;
#[cfg(test)]
mod flaky_queue_tests;
#[cfg(test)]
mod guard_tests;
#[cfg(test)]
mod handover_tests;
#[cfg(test)]
mod hooks_tests;
#[cfg(test)]
mod host_commands_tests;
#[cfg(test)]
mod host_notice_tests;
#[cfg(test)]
mod hosted_holds_tests;
#[cfg(test)]
mod hosted_pass_tests;
#[cfg(test)]
mod item_scrub_tests;
#[cfg(test)]
mod lanes_tests;
#[cfg(test)]
mod machine_store_tests;
#[cfg(test)]
mod mixed_tests;
#[cfg(test)]
mod nodes_tests;
#[cfg(test)]
mod pools_tests;
#[cfg(test)]
mod project_store_tests;
#[cfg(test)]
mod queue_ends_tests;
#[cfg(test)]
mod queue_links_tests;
#[cfg(test)]
mod queue_recovery_tests;
#[cfg(test)]
mod queues_tests;
#[cfg(test)]
mod references_tests;
#[cfg(test)]
mod remote_authority_tests;
#[cfg(test)]
mod remote_broker_tests;
#[cfg(test)]
mod remote_pools_tests;
#[cfg(test)]
mod remote_queues_tests;
#[cfg(test)]
mod remote_test_support;
#[cfg(test)]
mod remote_triggers_tests;
#[cfg(test)]
mod scope_facts_tests;
#[cfg(test)]
mod self_healing_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod step_push_tests;
#[cfg(test)]
mod trigger_actions_tests;
#[cfg(test)]
mod trigger_conditions_tests;
#[cfg(test)]
mod trigger_drain_tests;
#[cfg(test)]
mod trigger_items_tests;
#[cfg(test)]
mod trigger_preflight_tests;
#[cfg(test)]
mod trigger_prop_tests;
#[cfg(test)]
mod trigger_push_tests;
#[cfg(test)]
mod trigger_scheduler_tests;
#[cfg(test)]
mod trigger_settle_tests;
#[cfg(test)]
mod trigger_stops_tests;
#[cfg(test)]
mod triggers_tests;
#[cfg(test)]
mod wait_graph_scenarios_tests;
#[cfg(test)]
mod wait_graph_source_tests;
