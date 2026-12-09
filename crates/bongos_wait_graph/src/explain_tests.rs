use bongos_wait_graph_model::{
    Chain, ChainEnd, Classified, Cycle, EdgeKind, GraphSnapshot, ItemRef, Link, WaitArrival,
};

use super::*;

const NOW: i64 = 1_000_000;

fn link(item: &ItemRef, label: &str, kind: EdgeKind, why: &str) -> Link {
    Link {
        item: item.clone(),
        kind,
        why: why.to_string(),
        label: label.to_string(),
    }
}

fn snapshot(items: Vec<(ItemRef, Classified)>, cycles: Vec<Cycle>) -> GraphSnapshot {
    let mut items = items;
    items.sort_by(|a, b| a.0.cmp(&b.0));
    GraphSnapshot {
        at: NOW - 90_000,
        items,
        cycles,
        ..GraphSnapshot::default()
    }
}

fn ending(end: ChainEnd, arrival: WaitArrival) -> (ItemRef, Classified) {
    let item = ItemRef::Task("t1".to_string());
    let chain = Chain {
        links: vec![link(&item, "Task one", EdgeKind::Dependency, "")],
        end,
        more: 0,
    };
    (
        item,
        Classified {
            arrival,
            chain,
            since: NOW - 5_000,
        },
    )
}

#[test]
fn a_cycle_lists_its_breakers() {
    let a = ItemRef::Task("a".to_string());
    let b = ItemRef::Task("b".to_string());
    let links = vec![
        link(&a, "Task A", EdgeKind::Area, "editor"),
        link(&b, "Task B", EdgeKind::Dependency, ""),
    ];
    let classified = Classified {
        arrival: WaitArrival::CannotArrive {
            reason: "a cycle".to_string(),
        },
        chain: Chain {
            links: links.clone(),
            end: ChainEnd::Cycle { back_to: a.clone() },
            more: 0,
        },
        since: NOW - 1_000,
    };
    let cycle = Cycle {
        key: "task:a>task:b".to_string(),
        links,
        more: 0,
        breakers: vec![
            "task: drop on Task B".to_string(),
            "add an exempt".to_string(),
        ],
    };
    let graph = snapshot(
        vec![(a.clone(), classified.clone()), (b, classified)],
        vec![cycle],
    );
    let explained = explain(Some(&graph), "task:a", NOW);
    assert_eq!(
        explained.text,
        "Task A\n\nArrival: cannot arrive: a cycle (as of 1 min ago)\nSnapshot: as of 1 min ago\n\nChain:\n  1. Task A waits for area `editor`, held by Task B\n  2. Task B waits for Task A\nEnds at: a cycle back to task:a\n\nWays to break the cycle:\n  - task: drop on Task B\n  - add an exempt\n"
    );
    assert_eq!(
        explained.json["cycle_breakers"],
        serde_json::json!(["task: drop on Task B", "add an exempt"])
    );
    // The label and the bare id name the same item.
    assert_eq!(explain(Some(&graph), "Task A", NOW), explained);
    assert_eq!(explain(Some(&graph), "a", NOW), explained);
}

#[test]
fn an_item_not_waiting_says_so() {
    let (item, classified) = ending(
        ChainEnd::Running,
        WaitArrival::WillArrive { next: "x".into() },
    );
    let graph = snapshot(vec![(item, classified)], Vec::new());
    let explained = explain(Some(&graph), "task:zzz", NOW);
    assert_eq!(explained.text, "task:zzz is not waiting");
    assert_eq!(explained.json["waiting"], false);
}

#[test]
fn the_graph_off_says_so() {
    let explained = explain(None, "task:t1", NOW);
    assert_eq!(explained.text, OFF_TEXT);
    assert_eq!(explained.json["off"], true);
}

#[test]
fn every_end_kind_reads_on_its_last_line() {
    let cases = [
        (
            ChainEnd::Running,
            "waits for running work (dependency)",
            "running work",
        ),
        (ChainEnd::Timer, "waits for a timer (dependency)", "a timer"),
        (ChainEnd::Person, "needs you (dependency)", "a person"),
        (
            ChainEnd::Never,
            "cannot arrive (dependency)",
            "something that cannot arrive",
        ),
        (
            ChainEnd::OtherProject,
            "waits on another project (dependency)",
            "another project",
        ),
    ];
    for (end, line, noun) in cases {
        let (item, classified) = ending(
            end,
            WaitArrival::WillArrive {
                next: "later".to_string(),
            },
        );
        let graph = snapshot(vec![(item, classified)], Vec::new());
        let text = explain(Some(&graph), "task:t1", NOW).text;
        assert!(text.contains(&format!("  1. Task one {line}\n")), "{text}");
        assert!(text.contains(&format!("Ends at: {noun}\n")), "{text}");
        assert!(!text.contains("break the cycle"), "{text}");
    }
}

#[test]
fn a_long_chain_says_how_many_links_it_cut() {
    let (item, mut classified) = ending(
        ChainEnd::Timer,
        WaitArrival::WillArrive {
            next: "n".to_string(),
        },
    );
    classified.chain.more = 7;
    let graph = snapshot(vec![(item, classified)], Vec::new());
    let text = explain(Some(&graph), "task:t1", NOW).text;
    assert!(
        text.contains("  2. ... 7 more links to a timer\n"),
        "{text}"
    );
}
