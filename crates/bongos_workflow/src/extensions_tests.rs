//! The registration points held by [`EngineExtensions`]: every field is listed by `points()`, and
//! the points moved into it keep their order and replace rules. Each test builds its own app; no
//! clock, process or disk is read.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bongos_workflow_model::{NodeKey, RunState, VerifyPhase};
use gpui::{App, Task, TestAppContext};

use crate::completion::{CompletionHook, CompletionHooks};
use crate::extensions::EngineExtensions;
use crate::lifecycle::RunId;
use crate::node_status::{NodeStatus, NodeStatusSource, NodeStatusSources};
use crate::run_end_checks::{JudgeStep, RunEndCheck, RunEndChecks, RunJudge, RunRef, VerifyStep};
use crate::run_sections::{RunSection, RunSectionSource, RunSections};
use crate::start_preflight::{ProjectId, StartPreflight, StartPreflights};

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
        assert!(
            EngineExtensions::read(cx)
                .points()
                .iter()
                .all(|(_, len)| *len == 0)
        );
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
