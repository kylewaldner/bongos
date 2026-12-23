//! `create_children` through `ToolHost::call` against a fake graph edit sink that keeps each
//! request and lands it at once; nothing waits on a timer.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use futures::channel::oneshot;

use bongos_graph_model::{GraphEditBatch, GraphOp, TaskRef};
use bongos_mcp_model::{Scope, SessionIdentity, SessionKind};
use bongos_work::group_settings::TaskGroupsSettings;
use bongos_workflow::{GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::{GraphEditsDecl, LandAt, Located, Scope as EditScope};
use gpui::{App, Entity, TestAppContext, UpdateGlobal as _};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};

use super::tasks_write_tests::{
    Harness, call, harness, project, result_of, start_call, task_toml, write,
};
use super::{ChildrenRun, ChildrenRunSource, ToolHost};

const RUN: &str = "run-1";
const NODE: &str = "plan#1";
const GROUP: &str = "t-9";

/// What the fake sink saw of one request.
#[derive(Clone, Debug)]
struct Seen {
    field: String,
    batch: Value,
    scope: EditScope,
    land_at: LandAt,
    run_task: String,
}

/// A sink that lands every request as its own change, the way the project's authority does for a
/// GitHub-backed project: a batch whose scope is `own-subtree` and whose creates all sit under
/// the run's task needs no person. The change ids count up, so the order of landings shows.
struct FakeGithubSink {
    seen: RefCell<Vec<Seen>>,
    /// How many landings waited for a person.
    person_approvals: RefCell<usize>,
}

impl FakeGithubSink {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            seen: RefCell::default(),
            person_approvals: RefCell::default(),
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.borrow().clone()
    }
}

impl GraphEditSink for FakeGithubSink {
    fn submit(&self, request: GraphEditRequest, _cx: &mut App) -> gpui::Task<GraphEditReceipt> {
        let scope = request.scope();
        let batch: GraphEditBatch = serde_json::from_value(request.batch.clone()).unwrap();
        let own_subtree = scope == EditScope::OwnSubtree
            && batch.ops.iter().all(|op| match op {
                GraphOp::Create { parent, .. } => *parent == TaskRef::Id(request.run_task.clone()),
                _ => true,
            });
        if !own_subtree {
            *self.person_approvals.borrow_mut() += 1;
        }
        let mut seen = self.seen.borrow_mut();
        seen.push(Seen {
            field: request.field.clone(),
            batch: request.batch.clone(),
            scope,
            land_at: request.land_at,
            run_task: request.run_task,
        });
        let number = seen.len();
        let created: BTreeMap<String, String> = batch
            .ops
            .iter()
            .filter_map(|op| match op {
                GraphOp::Create {
                    reference: Some(name),
                    ..
                } => Some((name.clone(), format!("{name}-id"))),
                _ => None,
            })
            .collect();
        gpui::Task::ready(GraphEditReceipt::Landed {
            project: "proj-a".into(),
            change_id: format!("change-{number}"),
            commit: format!("commit-{number}"),
            created,
        })
    }
}

/// A sink that keeps each request until the test answers it, to show which calls reached it.
#[derive(Default)]
struct HeldSink {
    held: RefCell<Vec<(Value, oneshot::Sender<GraphEditReceipt>)>>,
}

impl HeldSink {
    /// The batches that reached the sink, in order.
    fn batches(&self) -> Vec<Value> {
        self.held
            .borrow()
            .iter()
            .map(|(batch, _)| batch.clone())
            .collect()
    }

    /// Lands the request at `index` as `change-<index + 1>`.
    fn land(&self, index: usize) {
        let (_, sender) = self.held.borrow_mut().remove(index);
        let number = index + 1;
        sender
            .send(GraphEditReceipt::Landed {
                project: "proj-a".into(),
                change_id: format!("change-{number}"),
                commit: format!("commit-{number}"),
                created: BTreeMap::new(),
            })
            .ok();
    }
}

impl GraphEditSink for HeldSink {
    fn submit(&self, request: GraphEditRequest, cx: &mut App) -> gpui::Task<GraphEditReceipt> {
        let (sender, receiver) = oneshot::channel();
        self.held.borrow_mut().push((request.batch, sender));
        cx.foreground_executor().spawn(async move {
            receiver.await.unwrap_or(GraphEditReceipt::Refused {
                change: None,
                cause: "dropped".into(),
            })
        })
    }
}

/// The facts of the run of the calling step; the test may change them between calls.
struct FakeRun {
    running: Cell<bool>,
    landing: Cell<bool>,
    scope: EditScope,
}

impl ChildrenRunSource for FakeRun {
    fn run(&self, run: &str, key: &NodeKey) -> Option<ChildrenRun> {
        assert_eq!((run, key.to_string().as_str()), (RUN, NODE));
        Some(ChildrenRun {
            attempt: 1,
            workflow: "plan-group".into(),
            run_project: Some("proj-a".into()),
            run_task: GROUP.into(),
            decl: Some(GraphEditsDecl {
                line: 1,
                scope: Located {
                    value: self.scope,
                    line: 2,
                },
                projects: Vec::new(),
                land_at: LandAt::Step,
            }),
            definition_hash: "hash".into(),
            layer: "shipped".into(),
            running: self.running.get(),
            landing: self.landing.get(),
        })
    }
}

fn step(task: &str, own_subtree_edits: bool) -> SessionIdentity {
    SessionIdentity {
        id: format!("{RUN}/{NODE}"),
        kind: SessionKind::Step {
            run: RUN.into(),
            node: NODE.into(),
            workflow: "plan-group".into(),
            scope: Scope::Task,
            own_subtree_edits,
        },
        project: Some("proj-a".into()),
        task: Some(task.into()),
        label: "plan-group plan#1".into(),
    }
}

/// The project with a branch group `t-9` and a plain group `t-5`.
fn seed(root: &std::path::Path) {
    project(root);
    let top = bongos_work_model::layout::project_dir(root, "alpha");
    let group = bongos_work_model::layout::child_dir(&top, "feature");
    write(
        &bongos_work_model::layout::task_file(&group),
        &task_toml(
            GROUP,
            "Feature",
            "",
            "\n[group_branch]\nname = \"feature\"\n",
        ),
    );
}

struct World {
    h: Harness,
    sink: Rc<FakeGithubSink>,
    run: Rc<FakeRun>,
}

async fn world(cx: &mut TestAppContext, branches: bool, running: bool) -> World {
    let sink = FakeGithubSink::new();
    let mut world = world_with(cx, branches, running, sink.clone()).await;
    world.sink = sink;
    world
}

/// A world whose graph edit sink is `sink` (the returned `sink` field is then unused).
async fn world_with(
    cx: &mut TestAppContext,
    branches: bool,
    running: bool,
    sink: Rc<dyn GraphEditSink>,
) -> World {
    let h = harness(cx, seed).await;
    let run = Rc::new(FakeRun {
        running: Cell::new(running),
        landing: Cell::new(false),
        scope: EditScope::OwnSubtree,
    });
    let source: Rc<dyn ChildrenRunSource> = run.clone();
    let fake = FakeGithubSink::new();
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_groups.get_or_insert_default().branches = Some(branches);
            });
        });
        assert_eq!(TaskGroupsSettings::get_global(cx).branches, branches);
        GraphEditSinks::set(sink, cx);
    });
    h.host
        .update(cx, |host, _| host.set_children_run_source(Some(source)));
    World { h, sink: fake, run }
}

async fn create(
    cx: &mut TestAppContext,
    host: &Entity<ToolHost>,
    who: &SessionIdentity,
    arguments: Value,
) -> Result<Value, String> {
    call(cx, host, who, "create_children", arguments).await.0
}

fn eight() -> Value {
    let children: Vec<Value> = (1..=8)
        .map(|n| json!({ "ref": format!("c{n}"), "goal": format!("Child {n}") }))
        .collect();
    let edges: Vec<Value> = (2..=8)
        .map(|n| json!({ "from": format!("c{n}"), "to": format!("c{}", n - 1) }))
        .collect();
    json!({ "children": children, "edges": edges })
}

#[gpui::test]
async fn eight_children_with_edges_land_as_one_change(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let reply = create(cx, &w.h.host, &step(GROUP, true), eight())
        .await
        .unwrap();
    let created = reply["created"].as_object().unwrap();
    assert_eq!(created.len(), 8);
    assert_eq!(created["c1"], "c1-id");
    assert_eq!(reply["change"], "change-1");

    // One submission holds the eight creates and the seven edges: all land or none does.
    let seen = w.sink.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].land_at, LandAt::Step);
    let ops = seen[0].batch["ops"].as_array().unwrap();
    assert_eq!(ops.len(), 15);
    assert!(ops[..8].iter().all(|op| op["op"] == "create"));
    assert!(ops[8..].iter().all(|op| op["op"] == "add_edge"));
    assert!(ops[..8].iter().all(|op| op["parent"] == json!(GROUP)));
}

#[gpui::test]
async fn two_calls_land_as_two_changes_in_order(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let who = step(GROUP, true);
    let first = json!({ "children": [{ "ref": "a", "goal": "A" }] });
    let second = json!({ "children": [{ "ref": "b", "goal": "B" }] });
    let one = create(cx, &w.h.host, &who, first).await.unwrap();
    let two = create(cx, &w.h.host, &who, second).await.unwrap();
    assert_eq!(
        (one["change"].as_str(), two["change"].as_str()),
        (Some("change-1"), Some("change-2"))
    );
    let seen = w.sink.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].batch["ops"][0]["ref"], "a");
    assert_eq!(seen[1].batch["ops"][0]["ref"], "b");
    // Each call is its own submission: the sink never takes one for a re-submission of the other.
    assert!(
        seen.iter()
            .all(|seen| seen.field.starts_with("create_children#"))
    );
    assert_ne!(seen[0].field, seen[1].field);
}

#[gpui::test]
async fn a_steps_calls_reach_the_sink_one_at_a_time_in_order(cx: &mut TestAppContext) {
    let sink = Rc::new(HeldSink::default());
    let w = world_with(cx, true, true, sink.clone()).await;
    let who = step(GROUP, true);
    let first = json!({ "children": [{ "ref": "a", "goal": "A" }] });
    let second = json!({ "children": [{ "ref": "b", "goal": "B" }] });
    let one = start_call(cx, &w.h.host, &who, "create_children", first);
    let two = start_call(cx, &w.h.host, &who, "create_children", second);
    cx.run_until_parked();
    // The second waits while the first lands.
    let batches = sink.batches();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0]["ops"][0]["ref"], "a");

    sink.land(0);
    let one = result_of(&one.await).unwrap();
    assert_eq!(one["change"], "change-1");
    cx.run_until_parked();
    let batches = sink.batches();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0]["ops"][0]["ref"], "b");
    sink.land(0);
    assert_eq!(result_of(&two.await).unwrap()["change"], "change-1");
}

#[gpui::test]
async fn a_call_waiting_on_an_earlier_one_is_refused_once_the_step_finished(
    cx: &mut TestAppContext,
) {
    let sink = Rc::new(HeldSink::default());
    let w = world_with(cx, true, true, sink.clone()).await;
    let who = step(GROUP, true);
    let one = start_call(cx, &w.h.host, &who, "create_children", eight());
    let two = start_call(cx, &w.h.host, &who, "create_children", eight());
    cx.run_until_parked();
    // The try finishes while the first call lands: its fields are landing now.
    w.run.landing.set(true);
    sink.land(0);
    result_of(&one.await).unwrap();
    let error = result_of(&two.await).unwrap_err();
    assert!(error.contains("graph edits are landing"), "{error}");
    assert!(sink.batches().is_empty());
}

#[gpui::test]
async fn a_step_whose_graph_edits_are_landing_is_refused(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    w.run.landing.set(true);
    let error = create(cx, &w.h.host, &step(GROUP, true), eight())
        .await
        .unwrap_err();
    assert!(error.contains("graph edits are landing"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn a_cycle_is_refused_and_nothing_lands(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let input = json!({
        "children": [{ "ref": "a", "goal": "A" }, { "ref": "b", "goal": "B" }],
        "edges": [{ "from": "a", "to": "b" }, { "from": "b", "to": "a" }],
    });
    let error = create(cx, &w.h.host, &step(GROUP, true), input)
        .await
        .unwrap_err();
    assert!(error.contains("cycle: a -> b -> a"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn an_edge_outside_the_children_is_refused(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let input = json!({
        "children": [{ "ref": "a", "goal": "A" }],
        "edges": [{ "from": "a", "to": "t-1" }],
    });
    let error = create(cx, &w.h.host, &step(GROUP, true), input)
        .await
        .unwrap_err();
    assert!(error.contains("not a child of the group"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn a_call_naming_another_group_is_refused_before_submit(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let mut input = eight();
    input["group"] = json!("t-5");
    let error = create(cx, &w.h.host, &step(GROUP, true), input)
        .await
        .unwrap_err();
    assert!(error.contains("own group"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn a_node_without_an_own_subtree_declaration_is_refused(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let error = create(cx, &w.h.host, &step(GROUP, false), eight())
        .await
        .unwrap_err();
    assert!(error.contains("own-subtree"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn a_run_on_a_task_that_is_not_a_branch_group_is_refused(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let error = create(cx, &w.h.host, &step("t-5", true), eight())
        .await
        .unwrap_err();
    assert!(error.contains("not a branch group"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn group_branches_off_refuses_the_call(cx: &mut TestAppContext) {
    let w = world(cx, false, true).await;
    let error = create(cx, &w.h.host, &step(GROUP, true), eight())
        .await
        .unwrap_err();
    assert!(error.contains("task_groups.branches"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn a_step_that_finished_is_refused(cx: &mut TestAppContext) {
    let w = world(cx, true, false).await;
    let error = create(cx, &w.h.host, &step(GROUP, true), eight())
        .await
        .unwrap_err();
    assert!(error.contains("finished"), "{error}");
    assert!(w.sink.seen().is_empty());
}

#[gpui::test]
async fn under_a_github_authority_the_change_lands_without_a_person(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    create(cx, &w.h.host, &step(GROUP, true), eight())
        .await
        .unwrap();
    let seen = w.sink.seen();
    assert_eq!(seen[0].scope, EditScope::OwnSubtree);
    assert_eq!(seen[0].run_task, GROUP);
    assert_eq!(*w.sink.person_approvals.borrow(), 0);
}

#[gpui::test]
async fn empty_children_are_refused_as_nothing_to_create(cx: &mut TestAppContext) {
    let w = world(cx, true, true).await;
    let error = create(cx, &w.h.host, &step(GROUP, true), json!({ "children": [] }))
        .await
        .unwrap_err();
    assert_eq!(error, "nothing to create");
    assert!(w.sink.seen().is_empty());
}
