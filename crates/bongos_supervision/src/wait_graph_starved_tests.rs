//! The starved watcher on what the wait graph classifies: facts to verdicts to the watcher's
//! snapshot entries to alerts. Every time is an offset from one fixed start; nothing reads a clock.

use bongos_supervision_model::pass::{Inputs, Thresholds, WatcherState, finalize, pass};
use bongos_supervision_model::snapshot::Snapshot;
use bongos_supervision_model::watchers::Builtin;
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target, classify};

use crate::router::writer_wiring::wait_graph_entries;

const T0: i64 = 1_900_000_000_000;
const MIN: i64 = 60_000;

fn item(id: &str) -> ItemRef {
    ItemRef::Task(id.to_string())
}

fn edge(id: &str, to: Target) -> Edge {
    Edge {
        from: item(id),
        to,
        kind: EdgeKind::Prerequisite,
        mode: Mode::All,
        why: String::new(),
    }
}

/// `Dead end` can never run; `Fine` waits for running work.
fn facts() -> Facts {
    Facts {
        items: vec![
            (item("dead"), "Dead end".to_string()),
            (item("fine"), "Fine".to_string()),
        ],
        edges: vec![
            edge(
                "dead",
                Target::Never {
                    reason: "no dispatch rule or todo workflow".to_string(),
                },
            ),
            edge(
                "fine",
                Target::Running {
                    what: "its job".to_string(),
                },
            ),
        ],
    }
}

/// The watcher's snapshot of the graph classified `after` ms past the start, with `since`
/// carried from `previous`.
fn snapshot_at(
    after: i64,
    previous: Option<&bongos_wait_graph_model::GraphSnapshot>,
) -> (bongos_wait_graph_model::GraphSnapshot, Snapshot) {
    let graph = classify(&facts(), T0 + after, previous);
    let (arrivals, cycles) = wait_graph_entries(&graph);
    let snapshot = Snapshot {
        at: T0 + after,
        live: true,
        arrivals,
        cycles,
        ..Snapshot::default()
    };
    (graph, snapshot)
}

fn run_pass(
    snapshot: &Snapshot,
    state: &mut WatcherState,
) -> Vec<bongos_supervision_model::pass::Line> {
    pass(
        Builtin::Starved,
        snapshot,
        state,
        &Thresholds::default(),
        &Inputs::default(),
        snapshot.at,
    )
}

#[test]
fn an_item_that_cannot_arrive_for_over_an_hour_raises_one_alert_with_item_chain_and_age() {
    let mut state = WatcherState::default();
    let (first, snapshot) = snapshot_at(0, None);
    assert!(run_pass(&snapshot, &mut state).is_empty());
    let (second, snapshot) = snapshot_at(59 * MIN, Some(&first));
    assert!(run_pass(&snapshot, &mut state).is_empty());
    let (_, snapshot) = snapshot_at(61 * MIN, Some(&second));
    let lines = run_pass(&snapshot, &mut state);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].key, "starved:task:dead");
    for part in [
        "Dead end",
        "cannot arrive since 1 h 1 m ago",
        "no dispatch rule or todo workflow",
        "the chain: Dead end",
    ] {
        assert!(lines[0].text.contains(part), "{part}: {}", lines[0].text);
    }
}

#[test]
fn the_alert_repeats_after_the_repeat_window_and_a_return_inside_it_is_again() {
    let th = Thresholds::default();
    let mut state = WatcherState::default();
    let (mut graph, snapshot) = snapshot_at(0, None);
    drop(snapshot);
    let mut raise = |after: i64, state: &mut WatcherState| {
        let (next, snapshot) = snapshot_at(after, Some(&graph));
        graph = next;
        let lines = run_pass(&snapshot, state);
        finalize(lines, state, &th, snapshot.at)
    };
    let first = raise(61 * MIN, &mut state);
    assert_eq!(first.len(), 1);
    assert!(!first[0].again);
    assert!(!first[0].text.ends_with("(again)"));
    assert!(raise(70 * MIN, &mut state).is_empty());
    let repeat = raise(61 * MIN + 30 * MIN, &mut state);
    assert_eq!(repeat.len(), 1, "{repeat:?}");
    assert_eq!(repeat[0].key, first[0].key);
    assert!(!repeat[0].again, "delivered, not suppressed");
    assert!(repeat[0].text.ends_with(" (again)"), "{}", repeat[0].text);

    // The watcher forgets the item while it is gone, and sees it again inside the window.
    let gone = Snapshot {
        at: T0 + 100 * MIN,
        live: true,
        ..Snapshot::default()
    };
    assert!(run_pass(&gone, &mut state).is_empty());
    let (_, back) = snapshot_at(105 * MIN, Some(&graph));
    let back = finalize(run_pass(&back, &mut state), &mut state, &th, back.at);
    assert_eq!(back.len(), 1, "{back:?}");
    assert!(back[0].again);
    assert!(!back[0].text.ends_with("(again)"));
}

#[test]
fn a_will_arrive_item_never_raises_the_alert() {
    let mut state = WatcherState::default();
    let (graph, snapshot) = snapshot_at(0, None);
    let fine = graph
        .items
        .iter()
        .find(|(key, _)| key == &item("fine"))
        .unwrap();
    assert!(matches!(
        fine.1.arrival,
        bongos_wait_graph_model::WaitArrival::WillArrive { .. }
    ));
    drop(snapshot);
    let (_, snapshot) = snapshot_at(48 * 60 * MIN, Some(&graph));
    let lines = run_pass(&snapshot, &mut state);
    assert!(
        lines.iter().all(|line| line.key != "starved:task:fine"),
        "{lines:?}"
    );
}
