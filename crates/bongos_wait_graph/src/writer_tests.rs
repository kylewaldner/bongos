use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Result, anyhow};
use bongos_pools_model::{HostRef, OwnerKey, RequestId};
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target, WaitArrival};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};
use settings::SettingsStore;

use super::{Clock, EdgeSource, WaitGraph};

const PROJECT: &str = "demo";

/// A source that answers with the facts (or error) it is set to, optionally held until the test
/// opens its gate.
struct FakeSource {
    name: String,
    answer: RefCell<Result<Facts, String>>,
    gate: RefCell<Option<oneshot::Receiver<()>>>,
    collects: Cell<usize>,
}

impl FakeSource {
    fn new(name: &str, facts: Facts) -> Rc<Self> {
        Rc::new(FakeSource {
            name: name.to_string(),
            answer: RefCell::new(Ok(facts)),
            gate: RefCell::new(None),
            collects: Cell::new(0),
        })
    }

    fn answer(&self, answer: Result<Facts, String>) {
        *self.answer.borrow_mut() = answer;
    }

    /// Holds the next collect until the returned sender fires.
    fn hold(&self) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        *self.gate.borrow_mut() = Some(gate);
        open
    }
}

impl EdgeSource for FakeSource {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn collect(&self, _project: &str, cx: &mut App) -> Task<Result<Facts>> {
        self.collects.set(self.collects.get() + 1);
        let answer = self.answer.borrow().clone();
        let gate = self.gate.borrow_mut().take();
        cx.spawn(async move |_| {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            answer.map_err(|error| anyhow!(error))
        })
    }
}

/// A clock the test moves by hand.
fn test_clock(start: i64) -> (Arc<AtomicI64>, Clock) {
    let now = Arc::new(AtomicI64::new(start));
    let read = now.clone();
    (now, Arc::new(move || read.load(Ordering::SeqCst)))
}

fn setup(cx: &mut TestAppContext, enabled: bool) -> Arc<AtomicI64> {
    let (now, clock) = test_clock(10_000);
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        WaitGraph::init_with_clock(clock, cx);
    });
    set_enabled(cx, enabled);
    now
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.wait_graph.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
}

fn task(id: &str) -> ItemRef {
    ItemRef::Task(id.to_string())
}

fn edge(from: ItemRef, to: Target, kind: EdgeKind) -> Edge {
    Edge {
        from,
        to,
        kind,
        mode: Mode::All,
        why: String::new(),
    }
}

/// `id` waits on running work `what`.
fn running(id: &str, what: &str) -> Facts {
    Facts {
        items: vec![(task(id), format!("Task {id}"))],
        edges: vec![edge(
            task(id),
            Target::Running {
                what: what.to_string(),
            },
            EdgeKind::Dependency,
        )],
    }
}

/// `id` waits on something that never arrives.
fn never(id: &str, reason: &str) -> Facts {
    Facts {
        items: vec![(task(id), format!("Task {id}"))],
        edges: vec![edge(
            task(id),
            Target::Never {
                reason: reason.to_string(),
            },
            EdgeKind::Dependency,
        )],
    }
}

fn poke(cx: &mut TestAppContext) {
    cx.update(|cx| WaitGraph::poke(PROJECT, cx));
    cx.run_until_parked();
}

fn register(cx: &mut TestAppContext, source: &Rc<FakeSource>) {
    let source: Rc<dyn EdgeSource> = source.clone();
    cx.update(|cx| WaitGraph::register_source(source, cx));
}

fn cell_len(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| {
        WaitGraph::owner_edges_cell(cx)
            .expect("the wait graph is installed")
            .read()
            .expect("the cell is not poisoned")
            .len()
    })
}

#[gpui::test]
fn readers_are_none_with_the_setting_off(cx: &mut TestAppContext) {
    setup(cx, false);
    let source = FakeSource::new("fake", running("a", "build"));
    register(cx, &source);
    poke(cx);
    assert_eq!(source.collects.get(), 0);
    cx.update(|cx| {
        assert!(WaitGraph::snapshot(PROJECT, cx).is_none());
        assert!(WaitGraph::arrival(PROJECT, &task("a"), cx).is_none());
        assert!(WaitGraph::arrival_text(PROJECT, &task("a"), 10_000, cx).is_none());
        assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 0);
    });
    assert_eq!(cell_len(cx), 0);
}

#[gpui::test]
fn readers_are_none_with_no_source(cx: &mut TestAppContext) {
    setup(cx, true);
    poke(cx);
    cx.update(|cx| {
        assert!(WaitGraph::snapshot(PROJECT, cx).is_none());
        assert!(WaitGraph::arrival(PROJECT, &task("a"), cx).is_none());
        assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 0);
    });
    assert_eq!(cell_len(cx), 0);
}

#[gpui::test]
fn a_rebuild_publishes_a_snapshot_and_notifies_observers(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", running("a", "build"));
    register(cx, &source);
    let notified = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let notified = notified.clone();
        WaitGraph::observe(cx, move |_| notified.set(notified.get() + 1))
    });
    poke(cx);
    assert_eq!(notified.get(), 1);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(snapshot.at, 10_000);
        assert!(snapshot.partial.is_empty());
        assert_eq!(
            WaitGraph::arrival(PROJECT, &task("a"), cx),
            Some(WaitArrival::WillArrive {
                next: "build".to_string()
            })
        );
    });
}

#[gpui::test]
fn pokes_in_one_turn_coalesce_into_one_rebuild(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", running("a", "build"));
    register(cx, &source);
    cx.update(|cx| {
        WaitGraph::poke(PROJECT, cx);
        WaitGraph::poke(PROJECT, cx);
        WaitGraph::poke(PROJECT, cx);
        // The rebuild waits for the next foreground turn.
        assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 0);
    });
    assert_eq!(source.collects.get(), 0);
    cx.run_until_parked();
    assert_eq!(source.collects.get(), 1);
    cx.update(|cx| assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 1));
}

#[gpui::test]
fn pokes_during_a_rebuild_cause_exactly_one_more(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", running("a", "build"));
    register(cx, &source);
    let open = source.hold();
    poke(cx);
    assert_eq!(source.collects.get(), 1);
    cx.update(|cx| {
        assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 0);
        WaitGraph::poke(PROJECT, cx);
        WaitGraph::poke(PROJECT, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        source.collects.get(),
        1,
        "the held rebuild is still running"
    );
    open.send(()).expect("the collect waits on its gate");
    cx.run_until_parked();
    assert_eq!(source.collects.get(), 2);
    cx.update(|cx| assert_eq!(WaitGraph::rebuilds(PROJECT, cx), 2));
    // The dirty flag cleared: a later poke rebuilds once more, not twice.
    poke(cx);
    assert_eq!(source.collects.get(), 3);
}

#[gpui::test]
fn since_is_carried_while_the_arrival_is_unchanged(cx: &mut TestAppContext) {
    let now = setup(cx, true);
    let source = FakeSource::new("fake", running("a", "build"));
    register(cx, &source);
    poke(cx);
    now.store(15_000, Ordering::SeqCst);
    source.answer(Ok(running("a", "test")));
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(snapshot.at, 15_000);
        assert_eq!(
            snapshot.get(&task("a")).expect("a is classified").since,
            10_000
        );
    });
    now.store(20_000, Ordering::SeqCst);
    source.answer(Ok(never("a", "the gate was removed")));
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(
            snapshot.get(&task("a")).expect("a is classified").since,
            20_000
        );
    });
}

#[gpui::test]
fn a_failing_source_keeps_its_last_facts_and_marks_the_snapshot_partial(cx: &mut TestAppContext) {
    setup(cx, true);
    let first = FakeSource::new("first", running("a", "build"));
    let second = FakeSource::new("second", running("b", "lint"));
    register(cx, &first);
    register(cx, &second);
    poke(cx);
    second.answer(Err("the board is unreadable".to_string()));
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(snapshot.partial, vec!["second".to_string()]);
        assert_eq!(
            WaitGraph::arrival(PROJECT, &task("b"), cx),
            Some(WaitArrival::WillArrive {
                next: "lint".to_string()
            })
        );
        assert!(WaitGraph::arrival(PROJECT, &task("a"), cx).is_some());
    });
    second.answer(Ok(running("b", "lint")));
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert!(snapshot.partial.is_empty());
    });
}

/// Runs `r1` and `r2` each wait in a pool, and `r1` waits for `r2` through a dependency.
fn owner_facts() -> Facts {
    let run = |id: &str| ItemRef::Run(id.to_string());
    let request = |id: u64| ItemRef::PoolRequest {
        host: HostRef { pid: 1, start: 2 },
        id: RequestId(id),
    };
    Facts {
        items: Vec::new(),
        edges: vec![
            edge(run("r1"), Target::Item(request(1)), EdgeKind::Pool),
            edge(run("r2"), Target::Item(request(2)), EdgeKind::Pool),
            edge(run("r1"), Target::Item(run("r2")), EdgeKind::Dependency),
        ],
    }
}

#[gpui::test]
fn the_owner_edge_cell_holds_the_latest_owner_edges(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", owner_facts());
    register(cx, &source);
    poke(cx);
    let edges = cx.update(|cx| {
        WaitGraph::owner_edges_cell(cx)
            .expect("the wait graph is installed")
            .read()
            .expect("the cell is not poisoned")
            .clone()
    });
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].from, OwnerKey("r1".to_string()));
    assert_eq!(edges[0].to, OwnerKey("r2".to_string()));
    assert_eq!(edges[0].project, PROJECT);

    source.answer(Ok(running("a", "build")));
    poke(cx);
    assert_eq!(cell_len(cx), 0);

    source.answer(Ok(owner_facts()));
    poke(cx);
    assert_eq!(cell_len(cx), 1);
    set_enabled(cx, false);
    assert_eq!(cell_len(cx), 0);
    cx.update(|cx| assert!(WaitGraph::snapshot(PROJECT, cx).is_none()));
    poke(cx);
    assert_eq!(cell_len(cx), 0);
}

fn poke_project(cx: &mut TestAppContext, project: &str) {
    cx.update(|cx| WaitGraph::poke(project, cx));
    cx.run_until_parked();
}

fn cell_projects(cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        WaitGraph::owner_edges_cell(cx)
            .expect("the wait graph is installed")
            .read()
            .expect("the cell is not poisoned")
            .iter()
            .map(|edge| edge.project.clone())
            .collect()
    })
}

#[gpui::test]
fn the_owner_edge_cell_holds_every_projects_edges(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", owner_facts());
    register(cx, &source);
    poke_project(cx, "beta");
    poke_project(cx, "alpha");
    assert_eq!(cell_projects(cx), vec!["alpha", "beta"]);
    source.answer(Ok(running("a", "build")));
    poke_project(cx, "alpha");
    assert_eq!(cell_projects(cx), vec!["beta"]);
    source.answer(Ok(owner_facts()));
    poke_project(cx, "alpha");
    assert_eq!(cell_projects(cx), vec!["alpha", "beta"]);
}

#[gpui::test]
fn sources_with_equal_names_keep_their_own_last_facts(cx: &mut TestAppContext) {
    setup(cx, true);
    let first = FakeSource::new("same", running("a", "build"));
    let second = FakeSource::new("same", running("b", "lint"));
    register(cx, &first);
    register(cx, &second);
    poke(cx);
    second.answer(Err("unreadable".to_string()));
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(snapshot.partial, vec!["same".to_string()]);
        assert!(WaitGraph::arrival(PROJECT, &task("a"), cx).is_some());
        assert!(WaitGraph::arrival(PROJECT, &task("b"), cx).is_some());
    });
}

#[gpui::test]
fn a_source_that_never_succeeded_adds_no_facts_and_is_named_partial(cx: &mut TestAppContext) {
    setup(cx, true);
    let good = FakeSource::new("good", running("a", "build"));
    let bad = FakeSource::new("bad", running("b", "lint"));
    bad.answer(Err("unreadable".to_string()));
    register(cx, &good);
    register(cx, &bad);
    poke(cx);
    cx.update(|cx| {
        let snapshot = WaitGraph::snapshot(PROJECT, cx).expect("a snapshot is published");
        assert_eq!(snapshot.partial, vec!["bad".to_string()]);
        assert!(WaitGraph::arrival(PROJECT, &task("a"), cx).is_some());
        assert!(WaitGraph::arrival(PROJECT, &task("b"), cx).is_none());
    });
}

#[gpui::test]
fn turning_the_setting_off_during_a_rebuild_leaves_nothing_published(cx: &mut TestAppContext) {
    setup(cx, true);
    let source = FakeSource::new("fake", owner_facts());
    register(cx, &source);
    poke(cx);
    assert_eq!(cell_len(cx), 1);
    let open = source.hold();
    poke(cx);
    set_enabled(cx, false);
    open.send(()).expect("the collect waits on its gate");
    cx.run_until_parked();
    assert_eq!(cell_len(cx), 0);
    cx.update(|cx| assert!(WaitGraph::snapshot(PROJECT, cx).is_none()));
    set_enabled(cx, true);
    cx.update(|cx| assert!(WaitGraph::snapshot(PROJECT, cx).is_none()));
    assert_eq!(cell_len(cx), 0);
}

#[gpui::test]
fn arrival_text_says_the_verdict_and_its_age(cx: &mut TestAppContext) {
    setup(cx, true);
    let mut facts = running("a", "build");
    facts.items.push((task("b"), "Task b".to_string()));
    facts.edges.push(edge(
        task("b"),
        Target::Person {
            what: "an answer at the gate".to_string(),
        },
        EdgeKind::Gate,
    ));
    let cannot = never("c", "its prerequisite was dropped");
    facts.items.extend(cannot.items);
    facts.edges.extend(cannot.edges);
    let source = FakeSource::new("fake", facts);
    register(cx, &source);
    poke(cx);
    cx.update(|cx| {
        assert_eq!(
            WaitGraph::arrival_text(PROJECT, &task("a"), 14_000, cx).as_deref(),
            Some("will arrive: next build (as of 4 s ago)")
        );
        assert_eq!(
            WaitGraph::arrival_text(PROJECT, &task("b"), 10_000, cx).as_deref(),
            Some("needs you: an answer at the gate for Task b (as of 0 s ago)")
        );
        assert_eq!(
            WaitGraph::arrival_text(PROJECT, &task("c"), 130_000, cx).as_deref(),
            Some("cannot arrive: its prerequisite was dropped (as of 2 min ago)")
        );
        assert!(WaitGraph::arrival_text(PROJECT, &task("z"), 10_000, cx).is_none());
    });
    source.answer(Err("unreadable".to_string()));
    poke(cx);
    cx.update(|cx| {
        assert_eq!(
            WaitGraph::arrival_text(PROJECT, &task("a"), 14_000, cx).as_deref(),
            Some("will arrive: next build (as of 4 s ago) (partial)")
        );
    });
}
