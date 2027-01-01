//! Unattended runs for bongos: runs that wait out usage limits and environment problems and carry
//! on without a person.

#[cfg(test)]
mod decision_engine_tests;
#[cfg(any(test, feature = "test-support"))]
mod decisions_tests;
#[cfg(test)]
mod deferred_approvals_tests;
#[cfg(any(test, feature = "test-support"))]
mod env_tests;
#[cfg(test)]
mod inbox_bridge_tests;
#[cfg(test)]
mod judge_tests;
#[cfg(test)]
mod lane_waits_tests;
#[cfg(any(test, feature = "test-support"))]
mod ledger_tests;
#[cfg(test)]
mod policy_tests;
#[cfg(any(test, feature = "test-support"))]
mod prereq_waits_tests;
#[cfg(test)]
mod routing_tests;
#[cfg(test)]
mod run_checks_project_tests;
#[cfg(test)]
mod run_checks_tests;
#[cfg(test)]
mod samples_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod start_refusal_tests;
#[cfg(test)]
mod summary_choice_tests;
#[cfg(test)]
mod texts_tests;
#[cfg(test)]
mod trigger_waits_tests;
#[cfg(test)]
mod usage_waits_tests;
#[cfg(test)]
mod wait_engine_tests;
#[cfg(test)]
mod wait_graph_runs_tests;
#[cfg(any(test, feature = "test-support"))]
mod wait_keeping_tests;
#[cfg(test)]
mod wait_participant_tests;
#[cfg(test)]
mod waiting_tests;
#[cfg(test)]
mod wiring_tests;

use std::collections::BTreeSet;
use std::rc::Rc;

use bongos_workflow::start_preflight::{ProjectId, StartPreflight, StartPreflights};
use bongos_workflow::{EngineRoots, OnRefusal, StartRefusalPolicy, WorkflowsSettings};
use bongos_workflow_model::Failure;
use bongos_workflow_model::record::RunToml;

use bongos_engine_host::{WriterParticipant as _, WriterParticipants};
use bongos_work_engine::project_repos::OpenProjectRepos;
use gpui::{App, Global};
use settings::{Settings as _, SettingsStore};

pub mod decision_engine;
pub mod decisions;
pub mod deferred_approvals;
pub mod engine_waits;
pub mod env;
pub mod inbox_bridge;
pub mod judge;
pub mod lane_waits;
pub mod ledger;
pub mod ledger_modes;
pub mod mounts;
pub mod participant;
pub mod policy;
pub mod prereq_waits;
pub mod progress_engine;
pub mod project_default;
pub mod routing;
pub mod run_checks;
pub mod samples;
pub mod summary_choice;
pub mod texts;
pub mod trigger_waits;
pub mod unattended_settings;
pub mod usage_waits;
pub mod wait_engine;
pub mod wait_graph_runs;
pub mod wait_keeping;
pub mod waiting;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use decision_engine::{DECISION_NAMESPACE, DecisionCommand};
pub use decisions::{
    DecisionStore, DecisionsExporter, OverturnChange, OverturnedDecisionHook, Overturner,
    land_overturn, overturn,
};
pub use engine_waits::EngineWaits;
pub use env::{AlertTarget, EnvAlert, EnvironmentHandler};
pub use lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE, lane_wait_key};
pub use ledger::{
    Ledger, LedgerExporter, LedgerParticipant, Rebuild, ledger_for_repo, open_jobs, open_waits,
};
pub use participant::{Asked, ProbeTarget, RECHECK_INTERVAL, UnattendedParticipant, WaitProbes};
pub use prereq_waits::{
    ArrivalClassifier, ArrivalClassifiers, PrereqSources, PrereqWaits, RunFacts, UnattendedRuns,
    WaitInfo,
};
pub use progress_engine::{ProgressInput, ProgressInputs};
pub use routing::{RoutingSource, RoutingSources, RoutingTables};
pub use run_checks::{CheckSources, VerificationEvent, VerificationEvents};
pub use trigger_waits::{DispatcherWaitRow, TriggerWaitRow, TriggerWaits};
pub use unattended_settings::{RoutingSettings, SamplerSetting, UnattendedRunsSettings};
pub use usage_waits::{
    CliProber, LimitFiles, ProbeResult, UsageCoordinator, UsageGate, UsageProber, UsageWaits,
};
pub use wait_engine::{WAIT_NAMESPACE, WaitCommand};
pub use wait_keeping::{LongRow, NoticeRow, ReleasedRow, WaitKeeper};
pub use waiting::{DecisionFilter, open_waiting, sync_environment_waits};

/// A registration made once per process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OneShot {
    /// The waits of runs are followed as they start.
    Observing,
    /// The decisions store, its exporter and its approval hook.
    Decisions,
    /// The checks of a success end and its judge.
    Checks,
    /// The ledger's feed, exporter and writer participant.
    Ledger,
    /// The wait graph's source of run facts.
    WaitGraph,
    /// The start check of the refused projects (only once one is refused, so a process with the
    /// setting off gates no start).
    Refusing,
}

/// What this process registered.
#[derive(Default)]
pub(crate) struct RegisteredParts {
    /// The one-shot registrations made so far.
    done: BTreeSet<OneShot>,
    /// The projects whose runs fail at start because `approvals.unattended` meets an `ask`
    /// policy ([`ApprovalsSwitch::Refused`]).
    refused: BTreeSet<String>,
}

impl RegisteredParts {
    /// Whether `part` was registered.
    pub(crate) fn has(&self, part: OneShot) -> bool {
        self.done.contains(&part)
    }

    /// Marks `part` registered; whether this was the first time.
    pub(crate) fn first(&mut self, part: OneShot) -> bool {
        self.done.insert(part)
    }
}

/// Everything unattended runs keep in this process: the services, the writer participant and
/// what was registered. One global, so the process has one place to look.
#[derive(Default)]
pub(crate) struct Unattended {
    /// The writer participant, once `unattended_runs.enabled` turned on.
    pub(crate) participant: Option<UnattendedParticipant>,
    pub(crate) env: Option<EnvironmentHandler>,
    pub(crate) prereq: Option<PrereqWaits>,
    pub(crate) triggers: Option<TriggerWaits>,
    pub(crate) usage: Option<UsageCoordinator>,
    pub(crate) keeper: Option<WaitKeeper>,
    /// The sources of samples, when a test replaced them.
    pub(crate) samples: Option<Rc<dyn samples::SampleSources>>,
    pub(crate) registered: RegisteredParts,
}

impl Global for Unattended {}

impl Unattended {
    /// The global, created empty on first use.
    pub(crate) fn get_mut(cx: &mut App) -> &mut Unattended {
        cx.default_global::<Unattended>()
    }
}

/// The folders unattended runs own as an installable contributor.
pub const RULES: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "unattended",
    contribute,
};

/// Adds the folders unattended runs own to `set`: `routing`, then `policy` while
/// `unattended_runs.enabled` is on in the context's settings.
pub fn contribute(
    set: &mut bongos_project_repo::DefinitionRuleSet,
    context: &bongos_project_repo::RuleContext,
) {
    routing::contribute(set, context);
    policy::contribute(set, context);
}

/// Whether `unattended_runs.enabled` is on.
pub fn is_enabled(cx: &App) -> bool {
    UnattendedRunsSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// The writer participant of this process, once `unattended_runs.enabled` turned on.
pub fn participant(cx: &App) -> Option<UnattendedParticipant> {
    cx.try_global::<Unattended>()
        .and_then(|unattended| unattended.participant.clone())
}

/// Registers the unattended runs settings, the choice of what a refused start becomes, the
/// handler of lane waits, the `cleanup` hook point and the `wait` host command (which refuses
/// while the setting is off), and the environment handler and the writer participant once
/// `unattended_runs.enabled` is on.
pub fn init(cx: &mut App) {
    debug_assert!(
        bongos_workflow::WorkflowsSettings::try_get(cx).is_some(),
        "bongos_workflow::init must run before bongos_unattended::init"
    );
    UnattendedRunsSettings::register(cx);
    bongos_project_repo::install_contributor(RULES, cx);
    StartRefusalPolicy::set(start_refusal, cx);
    deferred_approvals::register(cx);
    project_default::register(cx);
    routing::register(cx);
    summary_choice::register(cx);
    ledger_modes::register(cx);
    lane_waits::register(cx);
    prereq_waits::register(cx);
    bongos_pools::HookPoints::register(env::CLEANUP_POINT, cx);
    wait_engine::register_host_command(cx);
    decision_engine::register_host_command(cx);
    sync_registration(cx);
    cx.observe_global::<SettingsStore>(sync_registration)
        .detach();
    sync_wait_graph(cx);
    cx.observe_global::<SettingsStore>(sync_wait_graph).detach();
}

fn sync_wait_graph(cx: &mut App) {
    let mut registered = Unattended::get_mut(cx).registered.has(OneShot::WaitGraph);
    wait_graph_runs::sync(&mut registered, cx);
    let parts = &mut Unattended::get_mut(cx).registered;
    if registered {
        parts.first(OneShot::WaitGraph);
    } else {
        parts.done.remove(&OneShot::WaitGraph);
    }
}

fn sync_registration(cx: &mut App) {
    if !is_enabled(cx) {
        return;
    }
    let settings = UnattendedRunsSettings::get_global(cx).clone();
    if Unattended::get_mut(cx).registered.first(OneShot::Decisions) {
        decisions::register(cx);
    }
    if Unattended::get_mut(cx).registered.first(OneShot::Checks) {
        run_checks::register(CheckSources::system(), cx);
        judge::register(cx);
    }
    if Unattended::get_mut(cx).registered.first(OneShot::Ledger) {
        ledger::register(cx);
    }
    let schedule = settings.usage;
    match usage_waits::coordinator(cx) {
        Some(coordinator) => coordinator.set_schedule(schedule),
        None => {
            let files = LimitFiles::new(unattended_dir(cx));
            let prober = Rc::new(CliProber {
                dir: files.dir().to_path_buf(),
            });
            let coordinator = UsageCoordinator::new(files, prober, usage_waits::system_clock());
            coordinator.set_schedule(schedule);
            usage_waits::install(coordinator, cx);
        }
    }
    match env::handler(cx) {
        Some(handler) => handler.refresh(cx),
        None => env::install(EnvironmentHandler::system(), cx),
    }
    if wait_keeping::keeper(cx).is_none() {
        wait_keeping::install(WaitKeeper::system(), cx);
    }
    if trigger_waits::trigger_waits(cx).is_none() {
        trigger_waits::install(TriggerWaits::system(), cx);
    }
    if prereq_waits::prereq_waits(cx).is_none() {
        prereq_waits::install(PrereqWaits::system(), cx);
    }
    observe_run_waits(cx);
    if let Some(participant) = participant(cx) {
        participant.set_interval(settings.recheck);
        return;
    }
    register_participant(
        UnattendedParticipant::new(Rc::new(EngineWaits), settings.recheck),
        cx,
    );
}

/// Keeps each run's environment and prerequisite waits as they start (their releasable pools go
/// at once and the first notice is sent) and resolves its prerequisite waits again, once per
/// process.
fn observe_run_waits(cx: &mut App) {
    if !Unattended::get_mut(cx).registered.first(OneShot::Observing) {
        return;
    }
    bongos_workflow::WorkflowEngine::observe(cx, |event, cx| {
        let bongos_workflow::WorkflowEvent::Changed { run, .. } = event;
        let run = run.clone();
        // After the engine's publish: the pools see the finished node's holds first.
        cx.defer(move |cx| {
            if wait_graph_runs::enabled(cx)
                && let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>().cloned()
                && let Some(project) = engine.run_project_id(&run)
            {
                wait_graph_runs::poke(&project, cx);
            }
            if is_enabled(cx) {
                ledger::run_changed(&run, cx);
                engine_waits::keep_run(&run, cx);
                prereq_waits::run_changed(&run, cx);
                deferred_approvals::run_changed(&run, cx);
            }
        });
    });
}

/// Registers `participant` as this process's writer participant of unattended runs, and starts
/// it for every project this process already holds the writer of.
pub fn register_participant(participant: UnattendedParticipant, cx: &mut App) {
    Unattended::get_mut(cx).participant = Some(participant.clone());
    WriterParticipants::register(Rc::new(participant.clone()), cx);
    let writers: Vec<String> = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some())
        .map(|repo| repo.location().id.clone())
        .collect();
    for project in writers {
        participant.started(&project, cx);
    }
}

/// `<data dir>/unattended`: the directory of the machine-wide usage-limit records. The data
/// directory is the engine's ([`EngineRoots`] when set, as tests do).
pub fn unattended_dir(cx: &App) -> std::path::PathBuf {
    let data_dir = cx
        .try_global::<EngineRoots>()
        .map(|roots| roots.data_dir.clone())
        .unwrap_or_else(|| paths::data_dir().clone());
    data_dir.join("unattended")
}

/// A run the start preflight refused waits on the environment while unattended runs are on, so
/// it goes on by itself once the environment is fixed; off, it ends as before.
fn start_refusal(_run: &RunToml, failure: &Failure, cx: &App) -> OnRefusal {
    // Nothing fixes this by waiting: a person changes a setting.
    if failure.detail == ASK_CONFLICT {
        return OnRefusal::End;
    }
    if UnattendedRunsSettings::get_global(cx).enabled {
        OnRefusal::Wait
    } else {
        OnRefusal::End
    }
}

/// Why a run of a project fails at start while its hosted setting `approvals.unattended` is on and
/// the effective `unattended.policy` is `"ask"`: the policy holds every question for a person,
/// which the setting would leave to no one.
pub const ASK_CONFLICT: &str = "approvals.unattended is on but unattended.policy is \"ask\", \
    which holds every question for a person: turn one of the two off";

/// What one project's unattended approvals are in the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalsSwitch {
    /// On, at this master commit.
    On(String),
    /// Off: the engine asks as before.
    Off,
    /// Off, and the project's runs fail at start ([`ASK_CONFLICT`]).
    Refused,
}

/// The switch of a project: on only while its authority defers approvals (`deferred`), its hosted
/// setting is on (`hosted_on`) and a master commit is verified (`commit`); refused when the
/// setting would be on and the effective `unattended.policy` is `"ask"` (`ask`), a setting hosted
/// validation cannot see.
pub fn approvals_switch(
    deferred: bool,
    hosted_on: bool,
    ask: bool,
    commit: Option<String>,
) -> ApprovalsSwitch {
    if !deferred || !hosted_on {
        return ApprovalsSwitch::Off;
    }
    if ask {
        return ApprovalsSwitch::Refused;
    }
    commit.map_or(ApprovalsSwitch::Off, ApprovalsSwitch::On)
}

/// Sets `switch` for `project` in `engine`, and in the projects whose runs fail at start.
pub fn apply_approvals_switch(
    engine: &bongos_workflow::WorkflowEngine,
    project: &str,
    switch: &ApprovalsSwitch,
    cx: &mut App,
) {
    let commit = match switch {
        ApprovalsSwitch::On(commit) => Some(commit.clone()),
        ApprovalsSwitch::Off | ApprovalsSwitch::Refused => None,
    };
    engine.set_unattended_approvals(project, commit);
    // Every start source is refused, not only the ones the start check gates.
    engine.refuse_starts(
        project,
        matches!(switch, ApprovalsSwitch::Refused).then(|| ASK_CONFLICT.to_string()),
    );
    let refused = matches!(switch, ApprovalsSwitch::Refused);
    let parts = &mut Unattended::get_mut(cx).registered;
    if refused {
        parts.refused.insert(project.to_string());
    } else {
        parts.refused.remove(project);
    }
    if refused && parts.first(OneShot::Refusing) {
        StartPreflights::register(std::sync::Arc::new(AskConflictCheck), cx);
    }
}

/// Refuses the start of a run of a project whose switch is [`ApprovalsSwitch::Refused`].
struct AskConflictCheck;

impl StartPreflight for AskConflictCheck {
    fn check(
        &self,
        project: &ProjectId,
        _run: &RunToml,
        cx: &mut App,
    ) -> gpui::Task<Result<(), String>> {
        let refused = cx
            .try_global::<Unattended>()
            .is_some_and(|unattended| unattended.registered.refused.contains(project));
        gpui::Task::ready(if refused {
            Err(ASK_CONFLICT.to_string())
        } else {
            Ok(())
        })
    }
}

/// Clears the unattended approvals of `project` and its refused starts (its writer drained, or
/// unattended runs are off).
pub fn clear_unattended_approvals(project: &str, cx: &mut App) {
    if let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>().cloned() {
        apply_approvals_switch(&engine, project, &ApprovalsSwitch::Off, cx);
    }
}

/// Whether the effective `unattended.policy` is `"ask"`.
pub fn policy_asks(cx: &App) -> bool {
    WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.unattended_rules.ask)
}

/// Sets the engine's unattended approvals of `project` from its hosted setting `approvals.unattended`
/// as last read, its authority (deferred approvals only) and the `ask` policy; run at each tick of
/// the project's writer and as it starts, so a setting turned off or an authority changed clears it.
pub fn sync_unattended_approvals(project: &str, cx: &mut App) {
    let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>().cloned() else {
        return;
    };
    let Some(repo) = engine_waits::repo_of(project, cx) else {
        apply_approvals_switch(&engine, project, &ApprovalsSwitch::Off, cx);
        return;
    };
    let deferred = deferred_approvals::system_or_log(&repo, cx)
        .is_some_and(|system| deferred_approvals::deferred(system.as_ref()));
    let hosted_on = bongos_lanes::github_host::last_hosted_settings(project, cx)
        .is_some_and(|settings| settings.approvals.unattended);
    let commit = repo.verified_commit().ok().flatten().map(|commit| commit.0);
    let switch = approvals_switch(deferred, hosted_on, policy_asks(cx), commit);
    apply_approvals_switch(&engine, project, &switch, cx);
}
