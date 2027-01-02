use bongos_wait_graph_model::{ChainEnd, EdgeKind, ItemRef, Target, WaitArrival, classify};
use bongos_workflow_model::CannotArrive;

use crate::wait_graph_runs::{PrereqInput, RunWaits, facts_of};

fn run_with(prereqs: Vec<PrereqInput>, gates: Vec<&str>) -> RunWaits {
    RunWaits {
        run: "r1".into(),
        label: "run r1".into(),
        gates: gates.into_iter().map(String::from).collect(),
        prereqs,
        ..RunWaits::default()
    }
}

fn prereq(target: &str, known: bool, cannot: Option<CannotArrive>) -> PrereqInput {
    PrereqInput {
        target: target.into(),
        known,
        cannot,
    }
}

#[test]
fn a_run_at_a_gate_is_a_person_terminal() {
    let facts = facts_of(&[run_with(Vec::new(), vec!["review"])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].kind, EdgeKind::Gate);
    assert_eq!(
        facts.edges[0].to,
        Target::Person {
            what: "waits at gate review".into()
        }
    );
    let snapshot = classify(&facts, 0, None);
    let verdict = snapshot.get(&ItemRef::Run("r1".into())).expect("verdict");
    assert!(matches!(
        &verdict.arrival,
        WaitArrival::NeedsYou { what, .. } if what == "waits at gate review"
    ));
    assert_eq!(verdict.chain.end, ChainEnd::Person);
}

#[test]
fn a_prerequisite_wait_points_at_its_target_task() {
    let facts = facts_of(&[run_with(vec![prereq("t9", true, None)], vec![])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].from, ItemRef::Run("r1".into()));
    assert_eq!(facts.edges[0].to, Target::Item(ItemRef::Task("t9".into())));
    assert_eq!(facts.edges[0].kind, EdgeKind::Prerequisite);
}

#[test]
fn an_unknown_target_is_never() {
    let facts = facts_of(&[run_with(vec![prereq("ghost", false, None)], vec![])]);
    assert!(matches!(facts.edges[0].to, Target::Never { .. }));
    assert_eq!(facts.edges[0].kind, EdgeKind::Prerequisite);
}

#[test]
fn a_latched_other_verdict_is_the_plain_prerequisite_edge() {
    let other = CannotArrive::Other {
        text: "the graph said so".into(),
    };
    let facts = facts_of(&[run_with(vec![prereq("t9", true, Some(other))], vec![])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].to, Target::Item(ItemRef::Task("t9".into())));
}

#[test]
fn a_closed_cannot_arrive_variant_is_never() {
    let facts = facts_of(&[run_with(
        vec![prereq("t9", true, Some(CannotArrive::OwnTask))],
        vec![],
    )]);
    assert!(matches!(facts.edges[0].to, Target::Never { .. }));
}

#[test]
fn a_run_with_a_pending_request_points_at_the_pool_request() {
    let host = bongos_pools_model::HostRef { pid: 7, start: 9 };
    let id = bongos_pools_model::RequestId(3);
    let mut waits = run_with(Vec::new(), Vec::new());
    waits.pool_requests = vec![(host, id)];
    let facts = facts_of(&[waits]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].kind, EdgeKind::Pool);
    assert_eq!(facts.edges[0].from, ItemRef::Run("r1".into()));
    assert_eq!(
        facts.edges[0].to,
        Target::Item(ItemRef::PoolRequest { host, id })
    );
}

// The graph as 53's arrival classifier: over a published snapshot the test holds, the prerequisite
// waits of the fake runtime of `prereq_waits_tests`. No process starts and nothing sleeps.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::LanesState;
use bongos_unattended_model::prereq::{Arrival, PrereqWaitInfo};
use bongos_unattended_model::waiting::{WaitingKind, WaitingRow, run_rows};
use bongos_wait_graph_model::{Edge, GraphSnapshot, Mode};
use bongos_work_model::store::WorkTree;
use bongos_workflow_model::NodeKey;
use gpui::{App, BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::env_tests::{PROJECT, run_id};
use crate::prereq_waits::{
    ArrivalClassifier as _, ArrivalClassifiers, PrereqSources, PrereqWaits, RunFacts, WaitInfo,
};
use crate::prereq_waits_tests::{Fake, LEAF_A, NOBODY, OWN, TARGET, work, world};
use crate::wait_graph_runs::{EdgeVerdict, GraphClassifier, edge_verdict};

const MID: &str = "00000000-0000-7000-8000-0000000000aa";

type Published = Rc<RefCell<Option<Arc<GraphSnapshot>>>>;

fn task(id: &str) -> ItemRef {
    ItemRef::Task(id.to_string())
}

fn dependency(from: ItemRef, to: ItemRef) -> Edge {
    Edge {
        from,
        to: Target::Item(to),
        kind: EdgeKind::Dependency,
        mode: Mode::All,
        why: String::new(),
    }
}

/// The graph of run 1 waiting on `TARGET`, which waits on `MID`; with `cycle`, `MID` waits on
/// run 1 again: three hops around.
fn snapshot(cycle: bool) -> Arc<GraphSnapshot> {
    let mut facts = facts_of(&[RunWaits {
        run: run_id(1),
        label: "run one".into(),
        prereqs: vec![prereq(TARGET, true, None)],
        ..RunWaits::default()
    }]);
    facts.items.push((task(TARGET), "the parser".into()));
    facts.items.push((task(MID), "the grammar".into()));
    facts.edges.push(dependency(task(TARGET), task(MID)));
    if cycle {
        facts
            .edges
            .push(dependency(task(MID), ItemRef::Run(run_id(1))));
    }
    Arc::new(classify(&facts, 0, None))
}

fn classifier(published: &Published) -> GraphClassifier {
    let published = published.clone();
    GraphClassifier::new(Rc::new(move |_, _| published.borrow().clone()))
}

/// Registers the graph classifier over `published` as the process's one.
fn install(published: &Published, cx: &mut TestAppContext) {
    let classifier = classifier(published);
    cx.update(|cx| ArrivalClassifiers::register(Rc::new(classifier), cx));
}

fn publish(snapshot: Option<Arc<GraphSnapshot>>) -> Published {
    Rc::new(RefCell::new(snapshot))
}

fn enable_graph(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.wait_graph.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    cx.run_until_parked();
}

fn reevaluate_published(waits: &PrereqWaits, cx: &mut TestAppContext) {
    let task = cx.update(|cx| waits.reevaluate_published(PROJECT, cx));
    cx.run_until_parked();
    drop(task);
}

fn info(n: u32, target: &str) -> PrereqWaitInfo {
    let wait = prereq_wait(target);
    PrereqWaitInfo::new(&run_id(n), OWN, &work(), &wait, Arrival::WillWait)
}

fn prereq_wait(target: &str) -> bongos_workflow_model::PrereqWait {
    bongos_workflow_model::PrereqWait {
        target: target.to_string(),
        todo: None,
        point: bongos_workflow_model::PrereqPoint::Task(bongos_work_model::UnblockPoint::Merged),
        needs: "the parser module".to_string(),
        why: "the step calls it".to_string(),
        since: "2026-12-01T11:00:00Z".to_string(),
        goal: String::new(),
    }
}

fn cycle_text() -> String {
    let verdict = edge_verdict(&snapshot(true), TARGET).expect("an entry");
    assert!(matches!(verdict.arrival, WaitArrival::CannotArrive { .. }));
    verdict.chain
}

// A three-hop cycle (run, target, task, run) makes 53's wait cannot arrive, with the chain as
// the text of an `Other` and nothing else (no time).
#[gpui::test]
fn a_three_hop_cycle_makes_the_wait_cannot_arrive(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    install(&publish(Some(snapshot(true))), cx);
    world.reevaluate(cx);
    let text = cycle_text();
    assert!(
        text.contains("the parser") && text.contains("the grammar"),
        "{text}"
    );
    assert_eq!(world.cannot_arrive(1), vec![CannotArrive::Other { text }]);
    assert!(world.parked(1), "the step stays parked");
    let waiting = world.waiting(1, cx).expect("waiting");
    assert!(matches!(
        waiting,
        WaitInfo::Prerequisite {
            arrival: Arrival::CannotArrive(CannotArrive::Other { .. }),
            ..
        }
    ));
}

// Of two waits only the one in the cycle cannot arrive: the other has no entry and `resolve`
// decides, as it does with the graph off.
#[gpui::test]
fn of_two_waits_only_the_one_in_a_cycle_cannot_arrive(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    world.park(2, LEAF_A);
    install(&publish(Some(snapshot(true))), cx);
    world.reevaluate(cx);
    assert_eq!(world.cannot_arrive(1).len(), 1);
    assert_eq!(world.cannot_arrive(2), Vec::<CannotArrive>::new());
    assert!(world.parked(2));
    assert!(matches!(
        world.waiting(2, cx),
        Some(WaitInfo::Prerequisite {
            arrival: Arrival::WillWait,
            ..
        })
    ));
}

// With the graph off (no snapshot) or no entry for the target the classifier says nothing, and
// 53's own `resolve` decides.
#[gpui::test]
fn with_no_entry_the_classifier_says_nothing_and_resolve_decides(cx: &mut TestAppContext) {
    let world = world(cx);
    let off = classifier(&publish(None));
    let empty = classifier(&publish(Some(Arc::new(GraphSnapshot::default()))));
    cx.update(|cx| {
        assert_eq!(off.classify(&info(1, TARGET), cx), None);
        assert_eq!(empty.classify(&info(1, TARGET), cx), None);
    });

    world.park(1, NOBODY);
    install(&publish(Some(Arc::new(GraphSnapshot::default()))), cx);
    world.reevaluate(cx);
    assert_eq!(
        world.cannot_arrive(1),
        vec![CannotArrive::Unknown {
            target: NOBODY.to_string()
        }]
    );
}

// Once the cycle breaks the run source ignores the latched `Other`, the classifier says will
// arrive, and the Waits row reads will arrive; the latch itself stays in the log until a wait
// clear and is never read as truth, also after a restart.
#[gpui::test]
fn after_the_cycle_breaks_the_latch_is_ignored_and_the_row_reads_will_arrive(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    enable_graph(cx);
    world.park(1, TARGET);
    let published = publish(Some(snapshot(true)));
    install(&published, cx);
    world.reevaluate(cx);
    let latched = CannotArrive::Other { text: cycle_text() };
    assert_eq!(world.cannot_arrive(1), vec![latched.clone()]);

    // A restart before any re-evaluation: with the graph on, the latch is not read.
    let replayed = world.state(1);
    assert_eq!(replayed.prereq_cannot_arrive.get(&work()), Some(&latched));
    let restarted = PrereqWaits::new(world.fake.clone());
    cx.update(|cx| {
        assert_eq!(
            restarted.arrival(&run_id(1), &work(), &replayed, cx),
            Arrival::CannotArrive(latched.clone()),
            "the graph still says cycle"
        );
    });

    *published.borrow_mut() = Some(snapshot(false));
    reevaluate_published(&world.waits, cx);
    cx.update(|cx| {
        assert_eq!(
            restarted.arrival(&run_id(1), &work(), &replayed, cx),
            Arrival::WillWait,
            "a broken cycle reads will arrive after a restart"
        );
    });
    let state = world.state(1);
    assert_eq!(
        state.prereq_cannot_arrive.get(&work()),
        Some(&latched),
        "only a wait clear removes the latch"
    );

    // The run source takes it for the plain prerequisite edge.
    let facts = facts_of(&[run_with(
        vec![prereq(
            TARGET,
            true,
            state.prereq_cannot_arrive.get(&work()).cloned(),
        )],
        vec![],
    )]);
    assert_eq!(facts.edges[0].to, Target::Item(task(TARGET)));

    // The Waits row reads will arrive.
    let run: RunFacts = cx.update(|cx| world.fake.run(&run_id(1), cx)).expect("run");
    let infos = cx.update(|cx| world.waits.infos(&run, cx));
    assert_eq!(infos[0].arrival, Arrival::WillWait);
    let rows = run_rows(&run.run, &run.state, &infos, None);
    assert_eq!(rows[0].arrival.as_deref(), Some("will wait"));
    assert!(
        rows[0].text.starts_with("Waiting on work"),
        "{}",
        rows[0].text
    );
    assert_eq!(world.cannot_arrive(1), vec![latched], "no second record");
}

// Two publishes of an unchanged cycle write one record (and send one notice): the text is the
// chain of labels and link kinds, with no time.
#[gpui::test]
fn two_publishes_of_an_unchanged_cycle_write_one_record(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    install(&publish(Some(snapshot(true))), cx);
    reevaluate_published(&world.waits, cx);
    reevaluate_published(&world.waits, cx);
    world.reevaluate(cx);
    assert_eq!(world.cannot_arrive(1).len(), 1);
    assert_eq!(world.notices().len(), 1);
}

/// The fake sources, with the write of a record that can be made to fail.
struct Flaky {
    inner: Rc<Fake>,
    fail: Cell<bool>,
}

impl PrereqSources for Flaky {
    fn tree(&self, cx: &App) -> Option<Arc<WorkTree>> {
        self.inner.tree(cx)
    }
    fn runs(&self, project: &str, cx: &App) -> Vec<RunFacts> {
        self.inner.runs(project, cx)
    }
    fn lanes(&self, project: &str, cx: &App) -> Option<LanesState> {
        self.inner.lanes(project, cx)
    }
    fn max_reports(&self, cx: &App) -> u32 {
        self.inner.max_reports(cx)
    }
    fn clear(&self, run: &str, key: &NodeKey, text: &str, cx: &mut App) -> Result<(), String> {
        self.inner.clear(run, key, text, cx)
    }
    fn cannot_arrive(
        &self,
        run: &str,
        key: &NodeKey,
        why: &CannotArrive,
        cx: &mut App,
    ) -> Result<bool, String> {
        if self.fail.get() {
            return Err("the log is not writable".to_string());
        }
        self.inner.cannot_arrive(run, key, why, cx)
    }
    fn run(&self, run: &str, cx: &App) -> Option<RunFacts> {
        self.inner.run(run, cx)
    }
}

// A write that fails leaves the wait and the record to the next publish: nothing is lost, and
// the next publish writes it.
#[gpui::test]
fn a_failed_write_waits_for_the_next_publish(cx: &mut TestAppContext) {
    let world = world(cx);
    world.park(1, TARGET);
    install(&publish(Some(snapshot(true))), cx);
    let flaky = Rc::new(Flaky {
        inner: world.fake.clone(),
        fail: Cell::new(true),
    });
    let waits = PrereqWaits::new(flaky.clone());
    reevaluate_published(&waits, cx);
    assert_eq!(world.cannot_arrive(1), Vec::<CannotArrive>::new());
    assert!(world.parked(1));
    assert_eq!(world.notices().len(), 0);
    flaky.fail.set(false);
    reevaluate_published(&waits, cx);
    assert_eq!(world.cannot_arrive(1).len(), 1);
}

#[test]
fn the_edge_verdict_of_a_cycle_is_cannot_arrive_and_of_a_break_will_wait() {
    let verdict: EdgeVerdict = edge_verdict(&snapshot(true), TARGET).unwrap();
    assert!(matches!(
        verdict.arrival(),
        Arrival::CannotArrive(CannotArrive::Other { .. })
    ));
    let broken = edge_verdict(&snapshot(false), TARGET).unwrap();
    assert_eq!(broken.arrival(), Arrival::WillWait);
    assert_eq!(edge_verdict(&snapshot(true), "unknown"), None);
}

// A run at a gate or at a held question: its attention row reads the run's verdict, and an
// environment row, which the graph has no item for, keeps what it says.
#[test]
fn a_gate_row_reads_needs_you_from_the_graph() {
    let facts = facts_of(&[run_with(Vec::new(), vec!["review"])]);
    let snapshot = classify(&facts, 0, None);
    let mut rows = vec![
        WaitingRow::for_you("r1", "attention", WaitingKind::Attention, "gate".into(), ""),
        WaitingRow::environment(
            "r1",
            "run",
            WaitingKind::Environment,
            "disk".into(),
            "",
            None,
            false,
        ),
    ];
    crate::waiting::apply_graph(&snapshot, &[], &mut rows);
    assert_eq!(
        rows[0].arrival.as_deref(),
        Some("needs you: waits at gate review for run r1")
    );
    assert!(rows[0].chain.is_some());
    assert_eq!(rows[1].arrival, None);
    assert_eq!(rows[1].chain, None);
}

#[test]
fn a_question_row_reads_needs_you_from_the_graph_and_an_unknown_run_keeps_its_row() {
    let facts = facts_of(&[RunWaits {
        run: "r1".into(),
        label: "run r1".into(),
        questions: vec!["ask#1".into()],
        ..RunWaits::default()
    }]);
    let snapshot = classify(&facts, 0, None);
    let mut rows = vec![
        WaitingRow::for_you("r1", "attention", WaitingKind::Attention, "q".into(), ""),
        WaitingRow::for_you("r2", "attention", WaitingKind::Attention, "q".into(), ""),
    ];
    crate::waiting::apply_graph(&snapshot, &[], &mut rows);
    assert_eq!(
        rows[0].arrival.as_deref(),
        Some("needs you: answer the question at ask#1 for run r1")
    );
    assert_eq!(rows[1].arrival, None);
}

#[test]
fn the_wait_lists_match_the_frozen_copy_over_every_state() {
    use bongos_workflow_model::hold_reference::{fixture_states, states, wait_lists as frozen};

    let mut seen = 0;
    for state in states().chain(fixture_states()) {
        let lists = crate::wait_graph_runs::wait_lists(&state);
        let reference = frozen(&state);
        assert_eq!(lists.gates, reference.gates);
        assert_eq!(lists.questions, reference.questions);
        assert_eq!(lists.stops, reference.stops);
        assert_eq!(lists.judge_halt, reference.judge_halt);
        assert_eq!(lists.halted, reference.halted);
        let prereqs: Vec<_> = lists
            .prereqs
            .iter()
            .map(|wait| (wait.target.clone(), wait.cannot.clone()))
            .collect();
        let expected: Vec<_> = reference
            .prereqs
            .iter()
            .map(|wait| (wait.target.clone(), wait.cannot.clone()))
            .collect();
        assert_eq!(prereqs, expected);
        seen += 1;
    }
    assert!(seen > 0);
}
