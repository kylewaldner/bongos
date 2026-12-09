use bongos_pools_model::{HolderPath, HostRef, Level, OwnerKey, RequestId};

use super::*;

fn every_item() -> Vec<ItemRef> {
    vec![
        ItemRef::QueueItem {
            queue: "q".into(),
            item: "i".into(),
        },
        ItemRef::PoolRequest {
            host: HostRef { pid: 7, start: 9 },
            id: RequestId(3),
        },
        ItemRef::PoolPath {
            project: "p".into(),
            path: HolderPath {
                owner: OwnerKey("run-1".into()),
                level: Level::Run,
            },
        },
        ItemRef::Lane("lane".into()),
        ItemRef::Run("run".into()),
        ItemRef::Task("task".into()),
    ]
}

fn classified() -> Classified {
    Classified {
        arrival: WaitArrival::WillArrive { next: "x".into() },
        chain: Chain {
            links: Vec::new(),
            end: ChainEnd::Running,
            more: 0,
        },
        since: 5,
    }
}

#[test]
fn a_snapshot_of_every_item_kind_round_trips_through_json() {
    let mut items: Vec<_> = every_item()
        .into_iter()
        .map(|i| (i, classified()))
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let snapshot = GraphSnapshot {
        at: 42,
        items,
        ..GraphSnapshot::default()
    };
    let text = serde_json::to_string(&snapshot).expect("serializes");
    let back: GraphSnapshot = serde_json::from_str(&text).expect("parses");
    assert_eq!(back, snapshot);
    assert_eq!(back.schema, "wait-graph 1");
    for item in every_item() {
        assert!(back.get(&item).is_some());
    }
    assert!(back.get(&ItemRef::Task("none".into())).is_none());
}

#[test]
fn classify_orders_items_by_item_ref() {
    let facts = Facts {
        items: every_item()
            .into_iter()
            .map(|i| (i, String::new()))
            .collect(),
        edges: Vec::new(),
    };
    let snapshot = classify(&facts, 1, None);
    let keys: Vec<_> = snapshot.items.iter().map(|(k, _)| k.clone()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    assert_eq!(keys.len(), 6);
    assert_eq!(keys[0], ItemRef::Task("task".into()));
}

#[test]
fn every_named_item_and_edge_source_is_classified() {
    let facts = Facts {
        items: vec![(ItemRef::Task("a".into()), "A".into())],
        edges: vec![Edge {
            from: ItemRef::Run("r".into()),
            to: Target::Person {
                what: "an answer".into(),
            },
            kind: EdgeKind::Question,
            mode: Mode::All,
            why: "asked".into(),
        }],
    };
    let first = classify(&facts, 10, None);
    assert_eq!(first.items.len(), 2);
    assert_eq!(
        first.get(&ItemRef::Task("a".into())).map(|v| &v.arrival),
        Some(&WaitArrival::WillArrive {
            next: "nothing recorded".into()
        })
    );
    assert_eq!(
        first.get(&ItemRef::Run("r".into())).map(|v| &v.arrival),
        Some(&WaitArrival::NeedsYou {
            who: "run:r".into(),
            what: "an answer".into()
        })
    );
    assert!(first.items.iter().all(|(_, v)| v.since == 10));
    let second = classify(&facts, 99, Some(&first));
    assert_eq!(second.at, 99);
    assert!(second.items.iter().all(|(_, v)| v.since == 10));
}
