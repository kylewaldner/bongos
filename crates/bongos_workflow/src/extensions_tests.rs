//! The registration points held by [`EngineExtensions`]: every field is listed by `points()`, and
//! the points moved into it keep their order and replace rules. Each test builds its own app; no
//! clock, process or disk is read.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bongos_workflow_model::{
    EnvWait, Failure, NodeKey, RunState, VerifyPhase, WaitAction, WaitKey,
};
use gpui::{App, Task, TestAppContext};

use crate::admission::{NodeAdmission, register_admission};
use crate::builtin_nodes::{
    BuiltinNode, BuiltinNodes, BuiltinStart, DetachedBuiltin, DetachedBuiltinJob,
    DetachedBuiltinOutcome, DetachedBuiltins, NodeSubject,
};
use crate::completion::{CompletionHook, CompletionHooks};
use crate::deferred_approval::DeferredApprovalHook;
use crate::dispatch::UnattendedTexts;
use crate::engine::{UnattendedTextsSource, WorkflowEngine};
use crate::env_waits::{EnvironmentProbe, EnvironmentProbes, Recheck};
use crate::extensions::EngineExtensions;
use crate::lifecycle::RunId;
use crate::lifecycle::{RunStatus, WorkflowEvent};
use crate::model_routing::RoutingSeam;
use crate::node_status::{NodeStatus, NodeStatusSource, NodeStatusSources};
use crate::prereq_waits::PrereqGoals;
use crate::project_unattended::ProjectUnattended;
use crate::remote::{
    InstalledJudgePass, InstalledWorkflowRemote, JudgePass, WorkflowPayload, WorkflowRemote,
    WorkflowVerb,
};
use crate::run_end_checks::{JudgeStep, RunEndCheck, RunEndChecks, RunJudge, RunRef, VerifyStep};
use crate::run_sections::{RunSection, RunSectionSource, RunSections};
use crate::runtime::Finish;
use crate::start_preflight::{ProjectId, StartPreflight, StartPreflights};
use crate::start_refusal::{OnRefusal, StartRefusalPolicy};
use crate::tool_policy::{
    ExtraPolicyRules, ExtraRuleSource, FinishedRefusals, LedgerRefusals, PolicyRun, TestModeRules,
};
use crate::view_hooks::ViewHooks;

const POINTS: [&str; 31] = [
    "completion_hooks",
    "run_sections",
    "node_status_sources",
    "node_status_waiting",
    "node_status_graph_edits",
    "run_end_checks",
    "run_judge",
    "run_end_observers",
    "start_preflights",
    "environment_probes",
    "node_start_gates",
    "graph_edit_sinks",
    "summary_lines",
    "summary_choices",
    "builtin_nodes",
    "detached_builtins",
    "deferred_approval",
    "model_routing",
    "prereq_goals",
    "project_unattended",
    "start_refusal",
    "view_hooks",
    "unattended_texts",
    "observers",
    "decision_observers",
    "workflow_remote",
    "judge_pass",
    "pending_admission",
    "extra_policy_rules",
    "test_mode_rules",
    "ledger_refusals",
];

fn len_of(name: &str, cx: &App) -> usize {
    EngineExtensions::read(cx)
        .points()
        .into_iter()
        .find(|(point, _)| *point == name)
        .map(|(_, len)| len)
        .unwrap_or_else(|| panic!("no point {name}"))
}

/// The workflow crate's init over a test settings store, with workflows off.
fn init_workflows(cx: &mut App) {
    let store = settings::SettingsStore::test(cx);
    cx.set_global(store);
    crate::init(cx);
}

/// Whether `left` and `right` point at the same value, whatever their vtables.
fn same<T: ?Sized, U: ?Sized>(left: &Rc<T>, right: &Rc<U>) -> bool {
    std::ptr::addr_eq(Rc::as_ptr(left), Rc::as_ptr(right))
}

#[gpui::test]
fn points_names_every_field_in_order_and_a_fresh_one_is_empty(cx: &mut TestAppContext) {
    let fresh = EngineExtensions::new();
    let points = fresh.points();
    let names: Vec<&str> = points.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, POINTS);
    assert!(points.iter().all(|(_, len)| *len == 0), "{points:?}");

    cx.update(|cx| {
        init_workflows(cx);
        // Init registers the shipped built-in nodes; while the engine starts up the token
        // preflight registers its start check and the gates their observer of its events.
        let held: Vec<_> = EngineExtensions::read(cx)
            .points()
            .into_iter()
            .filter(|(_, len)| *len != 0)
            .collect();
        let names: Vec<_> = held.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            ["start_preflights", "builtin_nodes", "observers"],
            "{held:?}"
        );
        assert_eq!(held[0], ("start_preflights", 1));
        assert_eq!(held[2], ("observers", 1));
    });
}

#[gpui::test]
fn a_registration_before_init_is_kept_by_init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(EngineExtensions::try_read(cx).is_none());
        RunSections::register(Rc::new(Section("early")), cx);
        EngineExtensions::init(cx);
        assert_eq!(len_of("run_sections", cx), 1);
    });
}

/// A completion hook that writes its name to a shared log.
struct LoggingHook {
    name: &'static str,
    log: Rc<RefCell<Vec<&'static str>>>,
}

impl CompletionHook for LoggingHook {
    fn after_complete(
        &self,
        _task_id: &str,
        _run_id: &RunId,
        _worktree: &Path,
        _cx: &mut App,
    ) -> Task<()> {
        self.log.borrow_mut().push(self.name);
        Task::ready(())
    }
}

#[gpui::test]
async fn completion_hooks_run_in_registration_order_and_a_hook_registered_twice_runs_twice(
    cx: &mut TestAppContext,
) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let first: Rc<dyn CompletionHook> = Rc::new(LoggingHook {
        name: "first",
        log: log.clone(),
    });
    let second: Rc<dyn CompletionHook> = Rc::new(LoggingHook {
        name: "second",
        log: log.clone(),
    });
    let task = cx.update(|cx| {
        CompletionHooks::register(first.clone(), cx);
        CompletionHooks::register(second, cx);
        CompletionHooks::register(first, cx);
        assert_eq!(len_of("completion_hooks", cx), 3);
        CompletionHooks::after_complete("task", &"run".to_string(), Path::new("tree"), cx)
    });
    task.await;
    assert_eq!(*log.borrow(), ["first", "second", "first"]);
}

#[gpui::test]
async fn completion_with_no_hook_resolves_at_once(cx: &mut TestAppContext) {
    let task = cx.update(|cx| {
        init_workflows(cx);
        CompletionHooks::after_complete("task", &"run".to_string(), Path::new("tree"), cx)
    });
    task.await;
}

struct Section(&'static str);

impl RunSectionSource for Section {
    fn section(&self, _run: &RunId, _cx: &App) -> Option<RunSection> {
        Some(RunSection {
            title: self.0.to_string(),
            lines: Vec::new(),
        })
    }
}

#[gpui::test]
fn run_sections_keep_registration_order_and_duplicates(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(RunSections::all(&"run".to_string(), cx).is_empty());
        let first: Rc<dyn RunSectionSource> = Rc::new(Section("first"));
        RunSections::register(first.clone(), cx);
        RunSections::register(Rc::new(Section("second")), cx);
        RunSections::register(first, cx);
        let titles: Vec<String> = RunSections::all(&"run".to_string(), cx)
            .into_iter()
            .map(|section| section.title)
            .collect();
        assert_eq!(titles, ["first", "second", "first"]);
        assert_eq!(len_of("run_sections", cx), 3);
    });
}

struct Status(&'static str);

impl NodeStatusSource for Status {
    fn status(&self, _run_id: &str, _key: &NodeKey, _cx: &App) -> Option<NodeStatus> {
        Some(NodeStatus {
            line: self.0.to_string(),
            detail: None,
        })
    }
}

fn checks_definition() -> bongos_workflow_model::Definition {
    bongos_workflow_model::parse(
        "schema = 1\nname = \"verify\"\nstart = \"suite\"\n\n[nodes.suite]\nkind = \"program\"\nuse = \"checks\"\nroutes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n",
    )
    .expect("the definition parses")
}

#[gpui::test]
fn a_node_status_source_registered_again_for_a_use_name_replaces_the_first(
    cx: &mut TestAppContext,
) {
    let definition = checks_definition();
    let key = NodeKey::new("suite", 1);
    cx.update(|cx| {
        assert_eq!(
            NodeStatusSources::status(&definition, "run", &key, cx),
            None
        );
        NodeStatusSources::register("checks", Rc::new(Status("old")), cx);
        NodeStatusSources::register("slack-read", Rc::new(Status("slack")), cx);
        NodeStatusSources::register("checks", Rc::new(Status("new")), cx);
        let status = NodeStatusSources::status(&definition, "run", &key, cx);
        assert_eq!(status.map(|status| status.line).as_deref(), Some("new"));
        assert_eq!(len_of("node_status_sources", cx), 2);
        let running = NodeStatusSources::running(&definition, "run", [&key], cx);
        assert_eq!(running.len(), 1);
    });
}

#[gpui::test]
fn the_waiting_and_graph_edits_sources_are_replaced_by_a_later_one(cx: &mut TestAppContext) {
    let key = NodeKey::new("suite", 1);
    cx.update(|cx| {
        assert!(NodeStatusSources::waiting("run", [&key], cx).is_empty());
        let landing = NodeStatusSources::landing("run", [&key], cx);
        assert_eq!(
            landing.get(&key).map(|status| status.line.as_str()),
            Some(crate::graph_edits::LANDING_GRAPH_EDITS)
        );

        NodeStatusSources::register_waiting(Rc::new(Status("waiting: old")), cx);
        NodeStatusSources::register_waiting(Rc::new(Status("waiting: new")), cx);
        NodeStatusSources::register_graph_edits(Rc::new(Status("landing: old")), cx);
        NodeStatusSources::register_graph_edits(Rc::new(Status("landing: new")), cx);

        let waiting = NodeStatusSources::waiting("run", [&key], cx);
        assert_eq!(
            waiting.get(&key).map(|status| status.line.as_str()),
            Some("waiting: new")
        );
        let landing = NodeStatusSources::landing("run", [&key], cx);
        assert_eq!(
            landing.get(&key).map(|status| status.line.as_str()),
            Some("landing: new")
        );
        assert_eq!(len_of("node_status_waiting", cx), 1);
        assert_eq!(len_of("node_status_graph_edits", cx), 1);
    });
}

struct Check(VerifyPhase);

impl RunEndCheck for Check {
    fn phase(&self) -> VerifyPhase {
        self.0
    }

    fn check(&self, _run: &RunRef, _state: &RunState, _cx: &mut App) -> Task<VerifyStep> {
        Task::ready(VerifyStep::Pass)
    }
}

struct Judge;

impl RunJudge for Judge {
    fn judge(&self, _run: &RunRef, _state: &RunState, _cx: &mut App) -> Option<Task<JudgeStep>> {
        None
    }
}

#[gpui::test]
fn run_end_checks_keep_order_and_duplicates_and_the_judge_is_replaced(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(!RunEndChecks::any(cx));
        let pre: Rc<dyn RunEndCheck> = Rc::new(Check(VerifyPhase::Pre));
        let post: Rc<dyn RunEndCheck> = Rc::new(Check(VerifyPhase::Post));
        let later_pre: Rc<dyn RunEndCheck> = Rc::new(Check(VerifyPhase::Pre));
        for check in [&pre, &post, &later_pre, &pre] {
            RunEndChecks::register(check.clone(), cx);
        }
        assert!(RunEndChecks::any(cx));
        let all = RunEndChecks::all(cx);
        assert_eq!(all.len(), 4);
        for (registered, expected) in all.iter().zip([&pre, &post, &later_pre, &pre]) {
            assert!(same(registered, expected));
        }
        let pres = RunEndChecks::of_phase(VerifyPhase::Pre, cx);
        assert_eq!(pres.len(), 3);
        assert!(same(&pres[0], &pre) && same(&pres[1], &later_pre) && same(&pres[2], &pre));

        assert!(RunEndChecks::judge(cx).is_none());
        let first: Rc<dyn RunJudge> = Rc::new(Judge);
        let second: Rc<dyn RunJudge> = Rc::new(Judge);
        RunEndChecks::set_judge(first, cx);
        RunEndChecks::set_judge(second.clone(), cx);
        assert!(RunEndChecks::judge(cx).is_some_and(|judge| same(&judge, &second)));
        assert_eq!(len_of("run_end_checks", cx), 4);
        assert_eq!(len_of("run_judge", cx), 1);
    });
}

#[gpui::test]
fn a_judge_alone_counts_as_a_run_end_check(cx: &mut TestAppContext) {
    cx.update(|cx| {
        RunEndChecks::set_judge(Rc::new(Judge), cx);
        assert!(RunEndChecks::any(cx));
        assert!(RunEndChecks::all(cx).is_empty());
    });
}

#[gpui::test]
fn pass_observers_keep_registration_order(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let first: Rc<dyn Fn(&RunRef, &mut App)> = Rc::new(|_, _| {});
        let second: Rc<dyn Fn(&RunRef, &mut App)> = Rc::new(|_, _| {});
        RunEndChecks::observe_passed(first.clone(), cx);
        RunEndChecks::observe_passed(second.clone(), cx);
        RunEndChecks::observe_passed(first.clone(), cx);
        let observers = EngineExtensions::read(cx).run_end_observers.snapshot();
        assert_eq!(observers.len(), 3);
        assert!(same(&observers[0], &first));
        assert!(same(&observers[1], &second));
        assert!(same(&observers[2], &first));
    });
}

struct Preflight;

impl StartPreflight for Preflight {
    fn check(
        &self,
        _project: &ProjectId,
        _run: &bongos_workflow_model::RunToml,
        _cx: &mut App,
    ) -> Task<Result<(), String>> {
        Task::ready(Ok(()))
    }
}

#[gpui::test]
fn start_preflights_keep_registration_order_and_duplicates(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(!StartPreflights::any(cx));
        let first: Arc<dyn StartPreflight> = Arc::new(Preflight);
        let second: Arc<dyn StartPreflight> = Arc::new(Preflight);
        StartPreflights::register(first.clone(), cx);
        StartPreflights::register(second.clone(), cx);
        StartPreflights::register(first.clone(), cx);
        assert!(StartPreflights::any(cx));
        let checks = EngineExtensions::read(cx).start_preflights.snapshot();
        let order: Vec<bool> = checks
            .iter()
            .map(|check| std::ptr::addr_eq(Arc::as_ptr(check), Arc::as_ptr(&first)))
            .collect();
        assert_eq!(order, [true, false, true]);
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&checks[1]),
            Arc::as_ptr(&second)
        ));
        assert_eq!(len_of("start_preflights", cx), 3);
    });
}

fn refuse_with_a(_run: &str, _dir: &Path, _cx: &App) -> Option<String> {
    Some("a".to_string())
}

fn refuse_with_b(_run: &str, _dir: &Path, _cx: &App) -> Option<String> {
    Some("b".to_string())
}

fn release_none(
    _run: &RunId,
    _person: bongos_work_model::PersonAtKeyboard,
    _cx: &mut App,
) -> Option<Task<anyhow::Result<()>>> {
    None
}

#[gpui::test]
fn the_deferred_approval_hook_is_unset_then_set_then_replaced(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let dir = Path::new("run-dir");
        assert!(DeferredApprovalHook::refuse("r", Some(dir), cx).is_ok());
        DeferredApprovalHook::set(refuse_with_a, release_none, cx);
        assert_eq!(len_of("deferred_approval", cx), 1);
        let refused = DeferredApprovalHook::refuse("r", Some(dir), cx).unwrap_err();
        assert!(format!("{refused:?}").contains('a'));
        assert!(DeferredApprovalHook::refuse("r", None, cx).is_ok());
        DeferredApprovalHook::set(refuse_with_b, release_none, cx);
        assert_eq!(len_of("deferred_approval", cx), 1);
        let refused = DeferredApprovalHook::refuse("r", Some(dir), cx).unwrap_err();
        assert!(format!("{refused:?}").contains('b'));
    });
}

#[gpui::test]
fn the_routing_seam_is_set_replaced_and_cleared(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(!RoutingSeam::is_set(cx));
        RoutingSeam::set(|_, _| None, cx);
        assert!(RoutingSeam::is_set(cx));
        assert_eq!(len_of("model_routing", cx), 1);
        RoutingSeam::set(|_, _| Some(Default::default()), cx);
        assert_eq!(len_of("model_routing", cx), 1);
        RoutingSeam::clear(cx);
        assert!(!RoutingSeam::is_set(cx));
        assert_eq!(len_of("model_routing", cx), 0);
    });
}

#[gpui::test]
fn the_prereq_goals_are_unset_then_set_then_replaced(cx: &mut TestAppContext) {
    let report = bongos_workflow_model::PrereqReport {
        target: "t".to_string(),
        todo: None,
        point: bongos_workflow_model::PrereqPoint::TodoDone,
        needs: String::new(),
        why: String::new(),
    };
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(PrereqGoals::get(cx).is_none());
        assert_eq!(len_of("prereq_goals", cx), 0);
        PrereqGoals::set(|_, _, _| "one".to_string(), cx);
        assert_eq!(len_of("prereq_goals", cx), 1);
        assert_eq!(PrereqGoals::get(cx).unwrap()("t", &report, cx), "one");
        PrereqGoals::set(|_, _, _| "two".to_string(), cx);
        assert_eq!(len_of("prereq_goals", cx), 1);
        assert_eq!(PrereqGoals::get(cx).unwrap()("t", &report, cx), "two");
    });
}

#[gpui::test]
fn the_project_unattended_reader_defaults_on_then_is_set_then_replaced(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert_eq!(
            ProjectUnattended::choice("p", cx),
            ProjectUnattended::FALLBACK
        );
        ProjectUnattended::set(|_, _| false, cx);
        assert_eq!(len_of("project_unattended", cx), 1);
        assert!(!ProjectUnattended::choice("p", cx).value);
        ProjectUnattended::set(|project, _| project == "p", cx);
        assert_eq!(len_of("project_unattended", cx), 1);
        assert!(ProjectUnattended::choice("p", cx).value);
        assert!(!ProjectUnattended::choice("q", cx).value);
    });
}

#[gpui::test]
fn the_start_refusal_policy_ends_when_unset_and_is_replaced_by_a_later_one(
    cx: &mut TestAppContext,
) {
    fn wait(
        _: &bongos_workflow_model::RunToml,
        _: &bongos_workflow_model::Failure,
        _: &App,
    ) -> OnRefusal {
        OnRefusal::Wait
    }
    fn end(
        _: &bongos_workflow_model::RunToml,
        _: &bongos_workflow_model::Failure,
        _: &App,
    ) -> OnRefusal {
        OnRefusal::End
    }
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert_eq!(len_of("start_refusal", cx), 0);
        StartRefusalPolicy::set(wait, cx);
        assert_eq!(len_of("start_refusal", cx), 1);
        let held = *EngineExtensions::read(cx).start_refusal.get().unwrap();
        assert_eq!(held as *const (), wait as *const ());
        StartRefusalPolicy::set(end, cx);
        assert_eq!(len_of("start_refusal", cx), 1);
        let held = *EngineExtensions::read(cx).start_refusal.get().unwrap();
        assert_eq!(held as *const (), end as *const ());
    });
}

const ONE_RULE: &str = r#"
[[rules]]
id = "only-rule"
match = { command = ["git"], args_regex = "push" }
action = "refuse"
message = "no"
"#;

const TWO_RULES: &str = r#"
[[rules]]
id = "first-rule"
match = { command = ["git"], args_regex = "push" }
action = "refuse"
message = "no"

[[rules]]
id = "second-rule"
match = { command = ["gh"], args_regex = "pr" }
action = "refuse"
message = "no"
"#;

#[gpui::test]
fn the_test_mode_rules_are_set_replaced_and_registered_as_a_source_once(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(TestModeRules::rules(cx).is_empty());
        assert_eq!(len_of("test_mode_rules", cx), 0);
        assert_eq!(len_of("extra_policy_rules", cx), 0);
        TestModeRules::set(ONE_RULE, cx).unwrap();
        assert_eq!(len_of("test_mode_rules", cx), 1);
        assert_eq!(len_of("extra_policy_rules", cx), 1);
        assert_eq!(TestModeRules::rules(cx).len(), 1);
        TestModeRules::set(TWO_RULES, cx).unwrap();
        assert_eq!(len_of("test_mode_rules", cx), 1);
        assert_eq!(len_of("extra_policy_rules", cx), 1);
        let ids: Vec<String> = TestModeRules::rules(cx)
            .into_iter()
            .map(|rule| rule.id)
            .collect();
        assert_eq!(ids, ["first-rule", "second-rule"]);
        assert!(TestModeRules::set("not [ toml", cx).is_err());
        assert_eq!(TestModeRules::rules(cx).len(), 2);
        TestModeRules::set("", cx).unwrap();
        assert!(TestModeRules::rules(cx).is_empty());
        assert_eq!(len_of("test_mode_rules", cx), 1);
    });
}

#[gpui::test]
fn the_ledger_refusals_read_empty_when_unset_and_the_latest_reader_wins(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(LedgerRefusals::read("r", cx).is_empty());
        assert_eq!(len_of("ledger_refusals", cx), 0);
        LedgerRefusals::set(
            |run, _| FinishedRefusals::from([(run.to_string(), Vec::new())]),
            cx,
        );
        assert_eq!(len_of("ledger_refusals", cx), 1);
        assert!(LedgerRefusals::read("r", cx).contains_key("r"));
        LedgerRefusals::set(|_, _| FinishedRefusals::new(), cx);
        assert_eq!(len_of("ledger_refusals", cx), 1);
        assert!(LedgerRefusals::read("r", cx).is_empty());
    });
}

struct AddsRule {
    id: &'static str,
    node: &'static str,
}

impl ExtraRuleSource for AddsRule {
    fn rules(
        &self,
        _run: &PolicyRun,
        node: &str,
        _cx: &App,
    ) -> Vec<bongos_unattended_model::policy::Rule> {
        if node != self.node {
            return Vec::new();
        }
        let mut rules = TestModeRules::parse(ONE_RULE).unwrap();
        rules[0].id = self.id.to_string();
        rules
    }

    fn forced_mode(
        &self,
        _run: &PolicyRun,
        _cx: &App,
    ) -> Option<bongos_unattended_model::policy::Mode> {
        None
    }
}

#[gpui::test]
fn the_extra_policy_rules_of_every_source_apply_in_registration_order(cx: &mut TestAppContext) {
    let run = PolicyRun {
        id: "r".to_string(),
        started_by: None,
        working_copy: None,
        test_mode: false,
    };
    let nodes = ["work".to_string()];
    cx.update(|cx| {
        assert!(!ExtraPolicyRules::any(cx));
        assert!(ExtraPolicyRules::of_run(&run, &nodes, cx).nodes.is_empty());
        for id in ["one", "two", "three"] {
            ExtraPolicyRules::register(Rc::new(AddsRule { id, node: "work" }), cx);
        }
        ExtraPolicyRules::register(
            Rc::new(AddsRule {
                id: "other",
                node: "check",
            }),
            cx,
        );
        assert!(ExtraPolicyRules::any(cx));
        assert_eq!(len_of("extra_policy_rules", cx), 4);
        let extra = ExtraPolicyRules::of_run(&run, &nodes, cx);
        let ids: Vec<&str> = extra.nodes["work"]
            .iter()
            .map(|rule| rule.id.as_str())
            .collect();
        assert_eq!(ids, ["one", "two", "three"]);
        assert_eq!(extra.nodes.len(), 1);
    });
}

#[gpui::test]
fn the_view_hooks_are_unset_then_installed_then_replaced(cx: &mut TestAppContext) {
    let calls = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(!ViewHooks::is_installed(cx));
        assert_eq!(len_of("view_hooks", cx), 0);
        ViewHooks::call_changed(cx);
        for name in ["first", "second"] {
            let calls = calls.clone();
            ViewHooks::install(
                ViewHooks {
                    changed: Some(Rc::new(move |_| calls.borrow_mut().push(name))),
                    ..Default::default()
                },
                cx,
            );
            assert!(ViewHooks::is_installed(cx));
            assert_eq!(len_of("view_hooks", cx), 1);
            ViewHooks::call_changed(cx);
        }
        assert_eq!(*calls.borrow(), ["first", "second"]);
    });
}

fn texts(unattended: &str) -> UnattendedTexts {
    UnattendedTexts {
        unattended: unattended.to_string(),
        ..Default::default()
    }
}

#[gpui::test]
fn the_unattended_texts_are_set_replaced_and_keep_their_project_reader(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        UnattendedTextsSource::set_for_project(|_, _| None, cx);
        assert_eq!(len_of("unattended_texts", cx), 0);
        UnattendedTextsSource::set(|_| texts("one"), cx);
        assert_eq!(len_of("unattended_texts", cx), 1);
        let held = EngineExtensions::read(cx).unattended_texts.get().unwrap();
        assert!(held.project.is_none());
        UnattendedTextsSource::set_for_project(|_, _| None, cx);
        let held = EngineExtensions::read(cx).unattended_texts.get().unwrap();
        assert!(held.project.is_some());
        assert_eq!((held.shipped)(cx).unattended, "one");
        UnattendedTextsSource::set(|_| texts("two"), cx);
        assert_eq!(len_of("unattended_texts", cx), 1);
        let held = EngineExtensions::read(cx).unattended_texts.get().unwrap();
        assert!(held.project.is_some());
        assert_eq!((held.shipped)(cx).unattended, "two");
    });
}

#[gpui::test]
fn the_observers_keep_registration_order_and_duplicates(cx: &mut TestAppContext) {
    let seen = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    cx.update(|cx| {
        assert_eq!(
            EngineExtensions::try_read(cx).map(|e| e.observers.len()),
            None
        );
        for name in ["one", "two", "three", "one"] {
            let seen = seen.clone();
            WorkflowEngine::observe(cx, move |_, _| seen.borrow_mut().push(name));
        }
        assert_eq!(len_of("observers", cx), 4);
        let event = WorkflowEvent::Changed {
            run: "r".to_string(),
            task_id: "t".to_string(),
            state: RunStatus::Succeeded,
        };
        let observers = EngineExtensions::read(cx).observers.snapshot().to_vec();
        for observer in observers {
            observer(&event, cx);
        }
        assert_eq!(*seen.borrow(), ["one", "two", "three", "one"]);
    });
}

#[gpui::test]
fn the_decision_observers_keep_registration_order_and_duplicates(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert_eq!(len_of("decision_observers", cx), 0);
        for _ in 0..3 {
            WorkflowEngine::observe_decisions(cx, |_, _| {});
            assert_eq!(len_of("observers", cx), 0);
        }
        assert_eq!(len_of("decision_observers", cx), 3);
    });
}

struct NoRemote(&'static str);

impl WorkflowRemote for NoRemote {
    fn is_remote(&self, _task_id: Option<&str>, _cx: &App) -> bool {
        self.0 == "b"
    }

    fn send(
        &self,
        _verb: WorkflowVerb,
        _payload: WorkflowPayload,
        _cx: &mut App,
    ) -> Task<anyhow::Result<String>> {
        Task::ready(Ok(self.0.to_string()))
    }
}

#[gpui::test]
fn the_workflow_remote_is_unset_then_installed_then_replaced(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(InstalledWorkflowRemote::get(cx).is_none());
        assert_eq!(len_of("workflow_remote", cx), 0);
        InstalledWorkflowRemote::install(Rc::new(NoRemote("a")), cx);
        assert_eq!(len_of("workflow_remote", cx), 1);
        assert!(
            !InstalledWorkflowRemote::get(cx)
                .unwrap()
                .is_remote(None, cx)
        );
        InstalledWorkflowRemote::install(Rc::new(NoRemote("b")), cx);
        assert_eq!(len_of("workflow_remote", cx), 1);
        assert!(
            InstalledWorkflowRemote::get(cx)
                .unwrap()
                .is_remote(None, cx)
        );
    });
}

#[gpui::test]
fn the_judge_pass_is_unset_then_installed_then_replaced(cx: &mut TestAppContext) {
    let pass = JudgePass {
        run: "r".to_string(),
        task_id: None,
        person: "p".to_string(),
    };
    let called = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert!(InstalledJudgePass::get(cx).is_none());
        assert_eq!(len_of("judge_pass", cx), 0);
        for name in ["one", "two"] {
            let called = called.clone();
            InstalledJudgePass::install(
                Rc::new(move |_, _| {
                    called.borrow_mut().push(name);
                    Task::ready(Ok(name.to_string()))
                }),
                cx,
            );
            assert_eq!(len_of("judge_pass", cx), 1);
            let send = InstalledJudgePass::get(cx).unwrap();
            drop(send(pass.clone(), cx));
        }
        assert_eq!(*called.borrow(), ["one", "two"]);
    });
}

struct Named;

impl NodeAdmission for Named {
    fn admit(
        &mut self,
        _run: &str,
        _definition: &bongos_workflow_model::Definition,
        _key: &NodeKey,
    ) -> crate::admission::Admission {
        unreachable!()
    }
    fn started(&mut self, _run: &str, _key: &NodeKey, _process: crate::process::ProcessRecord) {}
    fn finished(&mut self, _run: &str, _key: &NodeKey) {}
    fn run_waiting(&mut self, _run: &str) {}
    fn run_ended(&mut self, _run: &str) {}
}

#[gpui::test]
fn a_pending_admission_waits_for_the_engine_and_a_later_one_replaces_it(cx: &mut TestAppContext) {
    cx.update(|cx| {
        EngineExtensions::init(cx);
        assert_eq!(len_of("pending_admission", cx), 0);
        register_admission(Box::new(Named), cx);
        assert_eq!(len_of("pending_admission", cx), 1);
        register_admission(Box::new(Named), cx);
        assert_eq!(len_of("pending_admission", cx), 1);
    });
}

/// A built-in that starts nothing; the field tells two of them apart.
struct Builtin(#[allow(dead_code)] &'static str);

impl BuiltinNode for Builtin {
    fn start(&self, _start: BuiltinStart<'_>) -> Result<(), Failure> {
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        Vec::new()
    }

    fn stop(&self, _tries: &[(String, NodeKey)]) {}
}

/// Whether `left` and `right` are the same allocation, whatever their vtables.
fn same_arc<T: ?Sized, U: ?Sized>(left: &Arc<T>, right: &Arc<U>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(left), Arc::as_ptr(right))
}

#[gpui::test]
fn a_builtin_registered_twice_for_a_program_is_replaced_in_place(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let builtins = BuiltinNodes::global(cx);
        let first: Arc<dyn BuiltinNode> = Arc::new(Builtin("first"));
        let other: Arc<dyn BuiltinNode> = Arc::new(Builtin("other"));
        let second: Arc<dyn BuiltinNode> = Arc::new(Builtin("second"));
        BuiltinNodes::register("alpha", first.clone(), cx);
        BuiltinNodes::register("beta", other.clone(), cx);
        assert_eq!(len_of("builtin_nodes", cx), 2);
        assert!(
            builtins
                .get("alpha")
                .is_some_and(|got| same_arc(&got, &first))
        );

        BuiltinNodes::register("alpha", second.clone(), cx);
        assert_eq!(len_of("builtin_nodes", cx), 2);
        // The handle taken before the registrations sees the replacement, and no other entry.
        assert!(
            builtins
                .get("alpha")
                .is_some_and(|got| same_arc(&got, &second))
        );
        assert!(
            builtins
                .get("beta")
                .is_some_and(|got| same_arc(&got, &other))
        );
        assert!(builtins.get("gamma").is_none());
        let names: Vec<String> = EngineExtensions::read(cx)
            .builtin_nodes
            .names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        assert_eq!(names, ["alpha", "beta"]);
        let all = builtins.all();
        assert_eq!(all.len(), 2);
        assert!(same_arc(&all[0], &second) && same_arc(&all[1], &other));
    });
}

/// A detached built-in that runs nothing.
struct Detached(#[allow(dead_code)] &'static str);

impl DetachedBuiltin for Detached {
    fn run(&self, _job: DetachedBuiltinJob, _cx: &mut App) -> Task<DetachedBuiltinOutcome> {
        Task::ready(DetachedBuiltinOutcome::default())
    }

    fn freeze(
        &self,
        _subject: &NodeSubject,
        _node: &str,
        _with: &toml::Table,
        _cx: &mut App,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn adopt(
        &self,
        _key: &NodeKey,
        _subject: &NodeSubject,
        _bundle: &str,
        _cx: &mut App,
    ) -> Task<Result<serde_json::Value, String>> {
        Task::ready(Ok(serde_json::Value::Null))
    }
}

#[gpui::test]
fn detached_builtins_are_looked_up_by_program_name(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let builtins = DetachedBuiltins::global(cx);
        assert!(builtins.get("shard").is_none());
        assert!(builtins.names().is_empty());

        let shard: Arc<dyn DetachedBuiltin> = Arc::new(Detached("shard"));
        let merge: Arc<dyn DetachedBuiltin> = Arc::new(Detached("merge"));
        BuiltinNodes::register_detached("shard", shard.clone(), cx);
        BuiltinNodes::register_detached("merge", merge.clone(), cx);
        assert_eq!(len_of("detached_builtins", cx), 2);

        // A handle taken before the registrations sees them, as the engine's runners do.
        assert!(
            builtins
                .get("shard")
                .is_some_and(|got| same_arc(&got, &shard))
        );
        assert!(
            builtins
                .get("merge")
                .is_some_and(|got| same_arc(&got, &merge))
        );
        assert!(builtins.get("missing").is_none());
        assert_eq!(
            builtins.names().into_iter().collect::<Vec<_>>(),
            ["merge", "shard"]
        );
        assert!(DetachedBuiltins::global(cx).get("shard").is_some());

        let replacement: Arc<dyn DetachedBuiltin> = Arc::new(Detached("replacement"));
        BuiltinNodes::register_detached("shard", replacement.clone(), cx);
        assert_eq!(len_of("detached_builtins", cx), 2);
        assert!(
            builtins
                .get("shard")
                .is_some_and(|got| same_arc(&got, &replacement))
        );
    });
}

/// A probe that answers one fixed action.
struct Probe(WaitAction);

impl EnvironmentProbe for Probe {
    fn action_for(&self, _failure: &Failure) -> WaitAction {
        self.0
    }

    fn recheck(&self, _run: &str, _key: &WaitKey, _wait: &EnvWait, _cx: &mut App) -> Task<Recheck> {
        Task::ready(Recheck::Clear)
    }
}

#[gpui::test]
fn a_second_environment_probe_replaces_the_first(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(EnvironmentProbes::get(cx).is_none());
        let first: Rc<dyn EnvironmentProbe> = Rc::new(Probe(WaitAction::Wait));
        let second: Rc<dyn EnvironmentProbe> = Rc::new(Probe(WaitAction::Ask));
        EnvironmentProbes::set(first.clone(), cx);
        assert_eq!(len_of("environment_probes", cx), 1);
        assert!(EnvironmentProbes::get(cx).is_some_and(|probe| same(&probe, &first)));

        EnvironmentProbes::set(second.clone(), cx);
        assert_eq!(len_of("environment_probes", cx), 1);
        assert!(EnvironmentProbes::get(cx).is_some_and(|probe| same(&probe, &second)));
        assert!(!EnvironmentProbes::get(cx).is_some_and(|probe| same(&probe, &first)));
    });
}
