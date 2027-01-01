//! Every point another crate registers into the workflow engine, held by one global.

use std::sync::Arc;

use bongos_confine::protected::ProtectedLocations;
use bongos_project_repo::ProjectRepo;
use bongos_registry::{LocalRegistry, LocalSlot, Registry, Slot};
use bongos_workflow_model::PrereqReport;
use gpui::{App, Global, Task};

use crate::admission::NodeAdmission;
use crate::builtin_nodes::{BuiltinNode, DetachedBuiltin};
use crate::completion::CompletionHook;
use crate::deferred_approval::DeferredApprovalHook;
use crate::engine::UnattendedTextsSource;
use crate::env_waits::{EnvironmentProbe, NodeStartGate};
use crate::graph_edits::GraphEditSink;
use crate::lifecycle::{NewDecision, WorkflowEvent};
use crate::model_routing::LandedRouting;
use crate::node_status::NodeStatusSource;
use crate::remote::{JudgePass, WorkflowRemote};
use crate::repo_access::RepoAccessState;
use crate::run_end_checks::{RunEndCheck, RunJudge, RunRef};
use crate::run_sections::RunSectionSource;
use crate::start_preflight::StartPreflight;
use crate::start_refusal::RefusalChoice;
use crate::summary::{ChoiceReader, ChoiceWriter, SummaryLine};
use crate::tool_policy::{ExtraRuleSource, FinishedRefusals, TestModeRules};
use crate::view_hooks::ViewHooks;

/// The workflow engine's values read off the main thread, where no `App` is at hand: the engine
/// and its runners hold a clone of the `Arc` taken at construction.
#[derive(Default)]
pub struct EngineWiring {
    pub(crate) repo_access: RepoAccessState,
    pub(crate) landing: crate::landing::LandingState,
    pub(crate) consents: crate::consent::ConsentState,
    pub(crate) launch: crate::launch_state::LaunchState,
    pub(crate) group: crate::group_state::GroupState,
    protected: std::sync::Mutex<ProtectedLocations>,
}

impl EngineWiring {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the locations no job may write from `protected` (the project hooks' handle) from now
    /// on; empty until then.
    pub fn set_protected(&self, protected: ProtectedLocations) {
        *self
            .protected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = protected;
    }

    /// The handle a started job reads the protected locations from.
    pub fn protected(&self) -> ProtectedLocations {
        self.protected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Every registration point of the workflow engine, one typed field each, held by one global
/// that [`crate::init`] creates (a registration made before it creates the global itself).
///
/// Every point has its field already, whether or not its storage lives here yet. Later changes
/// move a point by replacing its old global with the field: the point's public register and read
/// functions stay, with the same names and signatures, as one-line wrappers over
/// [`EngineExtensions::update`] and [`EngineExtensions::try_read`], and its old global is
/// deleted. The struct itself is not edited, and [`EngineExtensions::points`] already lists the
/// field. A value read off the main thread moves into [`EngineWiring`] instead.
#[derive(Default)]
pub struct EngineExtensions {
    /// Called after a successful run completed its todo, in registration order.
    pub completion_hooks: LocalRegistry<dyn CompletionHook>,
    /// The extra sections of the run view, in registration order.
    pub run_sections: LocalRegistry<dyn RunSectionSource>,
    /// The status sources of program nodes, by the `use` name of their nodes.
    pub node_status_sources: LocalRegistry<dyn NodeStatusSource>,
    /// The status source of the keys waiting for their admission.
    pub node_status_waiting: LocalSlot<dyn NodeStatusSource>,
    /// The status source of the keys whose graph edits are landing.
    pub node_status_graph_edits: LocalSlot<dyn NodeStatusSource>,
    /// The checks of a run's success end, in registration order.
    pub run_end_checks: LocalRegistry<dyn RunEndCheck>,
    /// The judge of a run's success end.
    pub run_judge: LocalSlot<dyn RunJudge>,
    /// Told of each run whose success end passed every check, in registration order.
    pub run_end_observers: LocalRegistry<dyn Fn(&RunRef, &mut App)>,
    /// The checks a run's start waits for, in registration order.
    pub start_preflights: Registry<dyn StartPreflight>,
    pub environment_probes: LocalSlot<dyn EnvironmentProbe>,
    pub node_start_gates: LocalRegistry<dyn NodeStartGate>,
    pub graph_edit_sinks: LocalSlot<dyn GraphEditSink>,
    pub summary_lines: Registry<dyn SummaryLine>,
    pub summary_choices: Registry<(ChoiceReader, ChoiceWriter)>,
    /// Shared by `Arc`, as a built-in is looked up where no `App` is at hand.
    pub builtin_nodes: Arc<Registry<dyn BuiltinNode>>,
    pub detached_builtins: Arc<Registry<dyn DetachedBuiltin>>,
    pub deferred_approval: Slot<DeferredApprovalHook>,
    pub model_routing: LocalSlot<dyn Fn(&ProjectRepo, &App) -> Option<LandedRouting>>,
    pub prereq_goals: LocalSlot<dyn Fn(&str, &PrereqReport, &App) -> String>,
    pub project_unattended: LocalSlot<dyn Fn(&str, &App) -> bool>,
    pub start_refusal: Slot<RefusalChoice>,
    pub view_hooks: LocalSlot<ViewHooks>,
    pub unattended_texts: LocalSlot<UnattendedTextsSource>,
    pub observers: LocalRegistry<dyn Fn(&WorkflowEvent, &mut App)>,
    pub decision_observers: LocalRegistry<dyn Fn(&NewDecision, &mut App)>,
    pub workflow_remote: LocalSlot<dyn WorkflowRemote>,
    pub judge_pass: LocalSlot<dyn Fn(JudgePass, &mut App) -> Task<anyhow::Result<String>>>,
    /// An admission registered before the engine was made, taken when it is.
    pub pending_admission: Option<Box<dyn NodeAdmission>>,
    pub extra_policy_rules: LocalRegistry<dyn ExtraRuleSource>,
    pub test_mode_rules: Slot<TestModeRules>,
    pub ledger_refusals: LocalSlot<dyn Fn(&str, &App) -> FinishedRefusals>,
    pub wiring: Arc<EngineWiring>,
}

impl Global for EngineExtensions {}

fn slot_len<T: ?Sized>(slot: &Slot<T>) -> usize {
    usize::from(slot.get().is_some())
}

fn local_slot_len<T: ?Sized>(slot: &LocalSlot<T>) -> usize {
    usize::from(slot.get().is_some())
}

impl EngineExtensions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates the global unless a registration already did.
    pub fn init(cx: &mut App) {
        cx.default_global::<Self>();
    }

    /// Runs `update` on the global, creating it first when nothing did yet.
    pub fn update<R>(cx: &mut App, update: impl FnOnce(&mut Self) -> R) -> R {
        update(cx.default_global::<Self>())
    }

    /// The global. Panics when neither [`crate::init`] nor a registration created it.
    pub fn read(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// The global, when [`crate::init`] or a registration created it.
    pub fn try_read(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    /// Each point's name and how many entries it holds (0 or 1 for a slot), in field order.
    pub fn points(&self) -> Vec<(&'static str, usize)> {
        // Every field is named, so a field added to the struct fails to compile until it is
        // listed here.
        let Self {
            completion_hooks,
            run_sections,
            node_status_sources,
            node_status_waiting,
            node_status_graph_edits,
            run_end_checks,
            run_judge,
            run_end_observers,
            start_preflights,
            environment_probes,
            node_start_gates,
            graph_edit_sinks,
            summary_lines,
            summary_choices,
            builtin_nodes,
            detached_builtins,
            deferred_approval,
            model_routing,
            prereq_goals,
            project_unattended,
            start_refusal,
            view_hooks,
            unattended_texts,
            observers,
            decision_observers,
            workflow_remote,
            judge_pass,
            pending_admission,
            extra_policy_rules,
            test_mode_rules,
            ledger_refusals,
            wiring: _,
        } = self;
        vec![
            ("completion_hooks", completion_hooks.len()),
            ("run_sections", run_sections.len()),
            ("node_status_sources", node_status_sources.len()),
            ("node_status_waiting", local_slot_len(node_status_waiting)),
            (
                "node_status_graph_edits",
                local_slot_len(node_status_graph_edits),
            ),
            ("run_end_checks", run_end_checks.len()),
            ("run_judge", local_slot_len(run_judge)),
            ("run_end_observers", run_end_observers.len()),
            ("start_preflights", start_preflights.len()),
            ("environment_probes", local_slot_len(environment_probes)),
            ("node_start_gates", node_start_gates.len()),
            ("graph_edit_sinks", local_slot_len(graph_edit_sinks)),
            ("summary_lines", summary_lines.len()),
            ("summary_choices", summary_choices.len()),
            ("builtin_nodes", builtin_nodes.len()),
            ("detached_builtins", detached_builtins.len()),
            ("deferred_approval", slot_len(deferred_approval)),
            ("model_routing", local_slot_len(model_routing)),
            ("prereq_goals", local_slot_len(prereq_goals)),
            ("project_unattended", local_slot_len(project_unattended)),
            ("start_refusal", slot_len(start_refusal)),
            ("view_hooks", local_slot_len(view_hooks)),
            ("unattended_texts", local_slot_len(unattended_texts)),
            ("observers", observers.len()),
            ("decision_observers", decision_observers.len()),
            ("workflow_remote", local_slot_len(workflow_remote)),
            ("judge_pass", local_slot_len(judge_pass)),
            (
                "pending_admission",
                usize::from(pending_admission.is_some()),
            ),
            ("extra_policy_rules", extra_policy_rules.len()),
            ("test_mode_rules", slot_len(test_mode_rules)),
            ("ledger_refusals", local_slot_len(ledger_refusals)),
        ]
    }
}
