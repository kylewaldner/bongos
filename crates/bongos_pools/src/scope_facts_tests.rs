//! The scope the system filers give a stop: from the task graph by default, from replaced facts
//! when set, and nothing while `queues.fix_scope` is off. Each test has its own store; nothing
//! reads a clock.

use std::sync::Arc;

use bongos_hosted_model::healing::{StopFacts, StopSink, StopSource};
use bongos_lanes_model::{PickGraph, PickTask};
use bongos_pools_model::Item;
use bongos_pools_model::scope::{CheckScope, ScopeSource, TaskScope};
use bongos_project_repo::StateWriter;
use gpui::TestAppContext;

use crate::queue_links::TasksSource;
use crate::queue_links_tests::bench;
use crate::queues::Queues;
use crate::queues_tests::items;
use crate::scope_facts::{ScopeFacts, stop_scope};
use crate::self_healing::PoolsStopSink;
use crate::self_healing_tests::{FIXES, local_queues};
use crate::trigger_stops::{FailedRun, StopGate, file_failed_run};

const UNKNOWN_BY_FILER: &str = "the filer did not know them";
const UNKNOWN_GRAPH: &str = "the task graph could not be read";

/// `g` (area `zeta`) holding `t1` (areas `beta`, `alpha`, `beta`), and `t2` with no areas.
fn area_source() -> TasksSource {
    let mut group = PickTask::group("g", &["t1"]);
    group.areas = vec!["zeta".to_string()];
    let mut leaf = PickTask::leaf("t1");
    leaf.name = "Build".to_string();
    leaf.areas = ["beta", "alpha", "beta"].map(str::to_string).to_vec();
    let tasks = vec![group, leaf, PickTask::leaf("t2")];
    let graph = Arc::new(PickGraph::new(
        vec![bongos_lanes_model::TaskId::new("g")],
        tasks,
    ));
    Arc::new(move || Some(graph.clone()))
}

fn stop(task: Option<&str>) -> StopFacts {
    StopFacts {
        run: Some("run-1".to_string()),
        workflow: Some("ship".to_string()),
        task: task.map(str::to_string),
        reason: "build failed".to_string(),
        class: "task".to_string(),
        source: StopSource::Halt,
        evidence: None,
        extra: Default::default(),
    }
}

fn queues(writer: &Arc<StateWriter>, scope_on: bool, tasks: Option<TasksSource>) -> Queues {
    local_queues(writer, FIXES)
        .with_tasks(tasks)
        .with_fix_scope(scope_on)
}

fn filed_item(writer: &StateWriter, queues: Queues, task: Option<&str>) -> Item {
    let mut sink = PoolsStopSink::new(queues, "fixes", 20);
    sink.file(&stop(task)).expect("the stop is filed");
    let mut stored = items(writer);
    assert_eq!(stored.len(), 1);
    stored.remove(0)
}

fn unknown(why: &str) -> Option<ScopeSource> {
    Some(ScopeSource::Unknown {
        why: why.to_string(),
    })
}

struct FakeFacts;

impl ScopeFacts for FakeFacts {
    fn task(&self, id: &str) -> Option<TaskScope> {
        Some(TaskScope {
            id: id.to_string(),
            name: "Faked".to_string(),
            areas: vec!["net".to_string()],
        })
    }

    fn check(&self, _name: &str) -> Option<CheckScope> {
        None
    }
}

#[gpui::test]
async fn a_stop_naming_a_task_carries_its_areas_and_a_derived_note(_cx: &mut TestAppContext) {
    let bench = bench();
    let item = filed_item(
        &bench.writer,
        queues(&bench.writer, true, Some(area_source())),
        Some("t1"),
    );
    assert_eq!(item.areas, ["alpha", "beta", "zeta"]);
    assert!(item.paths.is_empty());
    assert_eq!(
        item.scope,
        Some(ScopeSource::Derived {
            task: Some("t1".to_string()),
            areas_from: Some("Build".to_string()),
            paths_from: None,
        })
    );
}

#[gpui::test]
async fn a_stop_with_no_task_is_unknown(_cx: &mut TestAppContext) {
    let bench = bench();
    let item = filed_item(
        &bench.writer,
        queues(&bench.writer, true, Some(area_source())),
        None,
    );
    assert!(item.areas.is_empty() && item.paths.is_empty());
    assert_eq!(item.scope, unknown(UNKNOWN_BY_FILER));
}

// A push that links a task the graph lacks (or with no graph) is refused before the scope is
// used, so these two read the scope the sink would have set.
fn scope_of(queues: &Queues, task: &str) -> Option<ScopeSource> {
    let scope = stop_scope(
        queues.scope_facts().as_ref(),
        Some(task),
        queues.task_graph().is_some(),
    );
    assert!(scope.areas.is_empty() && scope.paths.is_empty());
    Some(scope.source)
}

#[gpui::test]
async fn a_task_missing_from_a_readable_graph_is_unknown_to_the_filer(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = queues(&bench.writer, true, Some(area_source()));
    assert_eq!(scope_of(&queues, "nope"), unknown(UNKNOWN_BY_FILER));
}

#[gpui::test]
async fn no_task_graph_is_unknown_with_that_reason(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = queues(&bench.writer, true, None);
    assert_eq!(scope_of(&queues, "t1"), unknown(UNKNOWN_GRAPH));
}

#[gpui::test]
async fn a_failed_trigger_run_naming_no_task_is_unplaced(_cx: &mut TestAppContext) {
    let bench = bench();
    let sink = PoolsStopSink::new(
        queues(&bench.writer, true, Some(area_source())),
        "fixes",
        20,
    );
    let gate = StopGate {
        sink: Some(Box::new(sink)),
        project_writes: true,
        time_limits: false,
    };
    let failed = FailedRun {
        run: "run-9".to_string(),
        workflow: Some("check".to_string()),
        task: None,
        failure: Some("failed: boom".to_string()),
        trigger: "nightly".to_string(),
        lane_claimed: false,
        hosted_run: None,
        time_limits: false,
        usage_cut: false,
        tests: Vec::new(),
    };
    assert!(file_failed_run(gate, &failed).is_some());
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert!(stored[0].areas.is_empty() && stored[0].paths.is_empty());
    assert_eq!(stored[0].scope, unknown(UNKNOWN_BY_FILER));
}

#[gpui::test]
async fn with_the_setting_off_a_stop_has_no_scope(_cx: &mut TestAppContext) {
    let bench = bench();
    let item = filed_item(
        &bench.writer,
        queues(&bench.writer, false, Some(area_source())),
        Some("t1"),
    );
    assert!(item.areas.is_empty() && item.paths.is_empty());
    assert_eq!(item.scope, None);
}

#[gpui::test]
async fn replaced_facts_are_used_until_none_restores_the_default(_cx: &mut TestAppContext) {
    let bench = bench();
    let mut replaced = queues(&bench.writer, true, Some(area_source()));
    replaced.set_scope_facts(Some(Arc::new(FakeFacts)));
    assert_eq!(replaced.scope_facts().task("t1").unwrap().name, "Faked");
    let item = filed_item(&bench.writer, replaced, Some("t1"));
    assert_eq!(item.areas, ["net"]);

    let mut restored = queues(&bench.writer, true, Some(area_source()));
    restored.set_scope_facts(Some(Arc::new(FakeFacts)));
    restored.set_scope_facts(None);
    let task = restored.scope_facts().task("t1").unwrap();
    assert_eq!(task.name, "Build");
    assert_eq!(task.areas, ["alpha", "beta", "zeta"]);
    assert_eq!(restored.scope_facts().task("nope"), None);
    assert_eq!(restored.scope_facts().check("any"), None);
}
