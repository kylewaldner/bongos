//! Tests of the wait graph's arrival text in the Runs panel and the run view. A child of the
//! lifecycle tests, so it shares their world and scripted runner. Time is a fixed `NOW`; no test
//! reads a clock or sleeps.

use bongos_wait_graph::{GraphSnapshot, ItemRef, WaitGraph};
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, Mode, Target, classify};

use super::*;
use crate::present::run_view::{Mode as ViewMode, RunData, Snapshot};
use crate::present::runs_panel::RunRow;
use crate::test_world::run_view::{engine_of, start, world};
use crate::wait_arrival::{RunArrival, run_arrival, with_arrival};

/// The graph was published at `AT`, and the views read it at `NOW`: 4 s later.
const AT: i64 = 1_000_000;
const NOW: i64 = AT + 4_000;

fn edge(run: &str, to: Target, kind: EdgeKind, why: &str) -> Edge {
    Edge {
        from: ItemRef::Run(run.to_string()),
        to,
        kind,
        mode: Mode::All,
        why: why.to_string(),
    }
}

fn snapshot_of(run: &str, to: Target, kind: EdgeKind, why: &str) -> GraphSnapshot {
    let facts = Facts {
        items: vec![(ItemRef::Run(run.to_string()), "the run".to_string())],
        edges: vec![edge(run, to, kind, why)],
    };
    classify(&facts, AT, None)
}

fn gate_snapshot(run: &str) -> GraphSnapshot {
    snapshot_of(
        run,
        Target::Person {
            what: "waits at gate work".to_string(),
        },
        EdgeKind::Gate,
        "waits at gate work",
    )
}

fn view_text(engine: &WorkflowEngine, run: &str, arrival: Option<&RunArrival>) -> String {
    let data = RunData::of(engine, run, 6).unwrap();
    Snapshot::build_with(&data, None, arrival).text(ViewMode::List)
}

#[gpui::test]
fn an_open_gate_shows_needs_you_beside_its_attention_in_the_row_and_the_view(
    cx: &mut TestAppContext,
) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);
    let arrival = run_arrival(&gate_snapshot(&run), &run, NOW).expect("the run is in the graph");
    assert_eq!(
        arrival.arrival,
        "needs you: waits at gate work for the run (as of 4 s ago)"
    );
    assert_eq!(arrival.chain, None);

    let plain_row = engine.read(|view| RunRow::of(view, &run)).unwrap();
    let plain_wait = plain_row.env_wait.expect("a gate is a wait");
    let row = engine
        .read(|view| RunRow::of_with(view, &run, Some(&arrival)))
        .unwrap();
    let wait = row.env_wait.clone().unwrap();
    assert_eq!(
        wait,
        format!("{plain_wait} - needs you: waits at gate work for the run (as of 4 s ago)")
    );
    assert!(row.status_text().contains("needs you:"), "{wait}");
    assert!(row.text().contains("needs you:"), "{}", row.text());

    let plain_view = view_text(&engine, &run, None);
    let view = view_text(&engine, &run, Some(&arrival));
    assert!(plain_view.contains(&plain_wait), "{plain_view}");
    assert!(
        view.contains(&format!("{wait}\n")),
        "the wait line carries the arrival: {view}"
    );
    assert_ne!(view, plain_view);
}

#[gpui::test]
fn with_no_verdict_the_row_and_the_view_are_unchanged(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);

    let rows = engine.read(RunRow::all);
    assert_eq!(
        engine.read(|view| RunRow::all_with(view, &|_| None)),
        rows,
        "a source with no verdict leaves every row as it was"
    );
    assert_eq!(
        engine
            .read(|view| RunRow::of_with(view, &run, None))
            .unwrap(),
        rows[0]
    );
    assert_eq!(
        view_text(&engine, &run, None),
        Snapshot::build(&RunData::of(&engine, &run, 6).unwrap(), None).text(ViewMode::List)
    );
}

#[gpui::test]
fn with_the_setting_off_the_graph_is_not_consulted_and_nothing_changes(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let run = start(&engine, &world, "gated", cx);
    // The graph is installed and the setting `wait_graph.enabled` is set off (it defaults to on).
    cx.update(|cx| {
        gpui::BorrowAppContext::update_global::<settings::SettingsStore, _>(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.wait_graph.get_or_insert_default().enabled = Some(false);
            });
        });
        WaitGraph::init(cx);
    });
    assert_eq!(
        cx.update(|cx| crate::wait_arrival::read(&engine, &run, cx)),
        None
    );

    let plain = engine.read(RunRow::all);
    let with_graph = cx.update(|cx| {
        engine
            .read(|view| RunRow::all_with(view, &|run| crate::wait_arrival::read(&engine, run, cx)))
    });
    assert_eq!(with_graph, plain);
}

#[test]
fn a_run_that_cannot_arrive_adds_the_chain_as_a_second_line() {
    let run = "run-one";
    let snapshot = snapshot_of(
        run,
        Target::Never {
            reason: "the parser is not in the work tree".to_string(),
        },
        EdgeKind::Prerequisite,
        "waits on the prerequisite parser",
    );
    let arrival = run_arrival(&snapshot, run, NOW).unwrap();
    let chain = arrival.chain.clone().expect("a chain for cannot arrive");
    assert!(!chain.is_empty());
    assert_eq!(
        chain,
        snapshot
            .get(&ItemRef::Run(run.to_string()))
            .unwrap()
            .chain
            .text()
    );
    let text = with_arrival(Some("waiting".to_string()), Some(&arrival)).unwrap();
    let mut lines = text.lines();
    let first = lines.next().unwrap();
    assert!(
        first.starts_with("waiting - cannot arrive: the parser is not in the work tree"),
        "{first}"
    );
    assert!(first.ends_with("(as of 4 s ago)"), "{first}");
    assert_eq!(lines.collect::<Vec<_>>().join("\n"), chain);
}

#[test]
fn a_run_without_a_wait_text_or_a_verdict_stays_as_it_is() {
    let arrival = RunArrival {
        arrival: "will arrive: next x".to_string(),
        chain: None,
    };
    assert_eq!(with_arrival(None, Some(&arrival)), None);
    assert_eq!(
        with_arrival(Some("waiting".to_string()), None),
        Some("waiting".to_string())
    );
    let snapshot = gate_snapshot("run-one");
    assert_eq!(run_arrival(&snapshot, "another-run", NOW), None);
}
