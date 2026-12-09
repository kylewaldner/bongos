use bongos_pools_model::{HolderPath, HostRef, Level, OwnerKey, RequestId};

use super::*;

fn task(id: &str) -> ItemRef {
    ItemRef::Task(id.into())
}

fn run(id: &str) -> ItemRef {
    ItemRef::Run(id.into())
}

fn hold(owner: &str) -> ItemRef {
    ItemRef::PoolPath {
        project: "p".into(),
        path: HolderPath {
            owner: OwnerKey(owner.into()),
            level: Level::Run,
        },
    }
}

fn request(id: u64) -> ItemRef {
    ItemRef::PoolRequest {
        host: HostRef { pid: 1, start: 2 },
        id: RequestId(id),
    }
}

fn edge(from: ItemRef, to: Target, kind: EdgeKind, mode: Mode, why: &str) -> Edge {
    Edge {
        from,
        to,
        kind,
        mode,
        why: why.into(),
    }
}

fn all(from: ItemRef, to: ItemRef, kind: EdgeKind) -> Edge {
    edge(from, Target::Item(to), kind, Mode::All, "")
}

fn any(from: ItemRef, to: ItemRef, kind: EdgeKind) -> Edge {
    edge(from, Target::Item(to), kind, Mode::Any, "")
}

fn running(from: ItemRef) -> Edge {
    edge(
        from,
        Target::Running {
            what: "build".into(),
        },
        EdgeKind::Dependency,
        Mode::All,
        "",
    )
}

fn person(from: ItemRef, kind: EdgeKind, why: &str) -> Edge {
    edge(
        from,
        Target::Person {
            what: "approve the plan".into(),
        },
        kind,
        Mode::All,
        why,
    )
}

fn facts(items: &[(ItemRef, &str)], edges: Vec<Edge>) -> Facts {
    Facts {
        items: items
            .iter()
            .map(|(item, label)| (item.clone(), label.to_string()))
            .collect(),
        edges,
    }
}

fn verdict<'a>(snapshot: &'a GraphSnapshot, item: &ItemRef) -> &'a Classified {
    snapshot.get(item).expect("the item is classified")
}

fn will(snapshot: &GraphSnapshot, item: &ItemRef) -> bool {
    matches!(
        verdict(snapshot, item).arrival,
        WaitArrival::WillArrive { .. }
    )
}

fn needs(snapshot: &GraphSnapshot, item: &ItemRef) -> bool {
    matches!(
        verdict(snapshot, item).arrival,
        WaitArrival::NeedsYou { .. }
    )
}

fn cannot(snapshot: &GraphSnapshot, item: &ItemRef) -> bool {
    matches!(
        verdict(snapshot, item).arrival,
        WaitArrival::CannotArrive { .. }
    )
}

fn incident() -> Facts {
    facts(
        &[(task("T1"), "T1"), (task("T2"), "T2")],
        vec![
            edge(
                task("T2"),
                Target::Item(task("T1")),
                EdgeKind::Area,
                Mode::All,
                "editor",
            ),
            all(task("T1"), task("T2"), EdgeKind::Dependency),
        ],
    )
}

#[test]
fn the_incident_cycle_cannot_arrive_and_reads_as_one_sentence() {
    let snapshot = classify(&incident(), 100, None);
    assert!(cannot(&snapshot, &task("T1")));
    assert!(cannot(&snapshot, &task("T2")));
    let t2 = verdict(&snapshot, &task("T2"));
    assert_eq!(
        t2.chain.end,
        ChainEnd::Cycle {
            back_to: task("T2")
        }
    );
    assert_eq!(
        t2.chain.text(),
        "T2 waits for area `editor`, held by T1, which waits for T2"
    );
    assert_eq!(
        verdict(&snapshot, &task("T1")).chain.text(),
        "T1 waits for T2, which waits for area `editor`, held by T1"
    );
    assert_eq!(snapshot.cycles.len(), 1);
    assert_eq!(snapshot.cycles[0].key, "task:T1>task:T2");
    assert_eq!(snapshot.cycles[0].links.len(), 2);
}

#[test]
fn without_the_area_edge_the_incident_will_arrive() {
    let mut facts = incident();
    facts.edges.retain(|edge| edge.kind != EdgeKind::Area);
    let snapshot = classify(&facts, 100, None);
    assert!(will(&snapshot, &task("T1")));
    assert!(will(&snapshot, &task("T2")));
    assert!(snapshot.cycles.is_empty());
    assert_eq!(
        verdict(&snapshot, &task("T1")).chain.text(),
        "T1 waits for T2, which has nothing recorded"
    );
}

#[test]
fn a_chain_ending_at_a_gate_needs_you_and_never_cannot_arrive() {
    let mut facts = incident();
    facts.edges.retain(|edge| edge.kind != EdgeKind::Dependency);
    facts.items.push((run("R"), "R".into()));
    facts.edges.push(all(task("T1"), run("R"), EdgeKind::Owner));
    facts.edges.push(person(run("R"), EdgeKind::Gate, "review"));
    let snapshot = classify(&facts, 100, None);
    for item in [task("T1"), task("T2"), run("R")] {
        assert!(needs(&snapshot, &item), "{item:?}");
    }
    let t2 = verdict(&snapshot, &task("T2"));
    assert_eq!(t2.chain.end, ChainEnd::Person);
    assert_eq!(
        t2.arrival,
        WaitArrival::NeedsYou {
            who: "R".into(),
            what: "approve the plan".into()
        }
    );
    assert_eq!(
        t2.chain.text(),
        "T2 waits for area `editor`, held by T1, which waits for its owner R, which needs you \
         (gate: review)"
    );
    assert!(snapshot.cycles.is_empty());
}

#[test]
fn a_three_hop_prerequisite_cycle_is_found() {
    let facts = facts(
        &[
            (task("a"), "a"),
            (task("b"), "b"),
            (task("c"), "c"),
            (task("d"), "d"),
        ],
        vec![
            all(task("a"), task("b"), EdgeKind::Prerequisite),
            all(task("b"), task("c"), EdgeKind::Prerequisite),
            all(task("c"), task("a"), EdgeKind::Prerequisite),
            all(task("d"), task("a"), EdgeKind::Dependency),
        ],
    );
    let snapshot = classify(&facts, 100, None);
    for item in ["a", "b", "c", "d"] {
        assert!(cannot(&snapshot, &task(item)), "{item}");
    }
    assert_eq!(snapshot.cycles.len(), 1);
    assert_eq!(snapshot.cycles[0].key, "task:a>task:b>task:c");
    assert!(snapshot.cycles[0].breakers.is_empty());
    let d = verdict(&snapshot, &task("d"));
    assert_eq!(d.chain.end, ChainEnd::Cycle { back_to: task("a") });
    assert_eq!(
        d.chain.text(),
        "d waits for a, which waits for prerequisite b, which waits for prerequisite c, which \
         waits for prerequisite a"
    );
}

fn slots(second_holder_ends: Edge) -> Facts {
    facts(
        &[],
        vec![
            any(request(1), hold("h1"), EdgeKind::Pool),
            any(request(1), hold("h2"), EdgeKind::Pool),
            all(hold("h1"), run("h1"), EdgeKind::Holder),
            all(run("h1"), request(1), EdgeKind::Pool),
            all(hold("h2"), run("h2"), EdgeKind::Holder),
            second_holder_ends,
        ],
    )
}

#[test]
fn a_slots_waiter_with_one_running_holder_will_arrive_and_is_no_cycle() {
    let snapshot = classify(&slots(running(run("h2"))), 100, None);
    assert!(snapshot.items.iter().all(|(item, _)| will(&snapshot, item)));
    assert!(snapshot.cycles.is_empty());
}

#[test]
fn a_slots_waiter_with_one_holder_at_a_gate_needs_you_and_is_no_cycle() {
    let snapshot = classify(&slots(person(run("h2"), EdgeKind::Gate, "")), 100, None);
    assert!(needs(&snapshot, &request(1)));
    assert!(needs(&snapshot, &hold("h1")));
    assert!(snapshot.cycles.is_empty());
}

#[test]
fn a_slots_waiter_whose_holders_all_wait_back_is_a_cycle() {
    let snapshot = classify(
        &slots(all(run("h2"), request(1), EdgeKind::Pool)),
        100,
        None,
    );
    assert!(cannot(&snapshot, &request(1)));
    assert_eq!(snapshot.cycles.len(), 1);
}

#[test]
fn owner_edges_collapse_run_task_run() {
    let facts = facts(
        &[
            (run("r1"), "Run one"),
            (task("t"), "Task t"),
            (run("r2"), "Run two"),
        ],
        vec![
            all(hold("r1"), run("r1"), EdgeKind::Holder),
            all(run("r1"), task("t"), EdgeKind::Prerequisite),
            all(task("t"), run("r2"), EdgeKind::Owner),
            all(hold("r2"), run("r2"), EdgeKind::Holder),
            all(run("r2"), request(5), EdgeKind::Pool),
        ],
    );
    let snapshot = classify(&facts, 100, None);
    assert_eq!(
        snapshot.owner_edges,
        vec![OwnerEdge {
            project: "p".into(),
            from: OwnerKey("r1".into()),
            to: OwnerKey("r2".into()),
            through: "waits for prerequisite Task t, which waits for its owner Run two".into(),
        }]
    );
}

#[test]
fn a_two_thousand_item_acyclic_line_all_will_arrive() {
    let id = |at: usize| task(&format!("t{at:04}"));
    let mut edges = Vec::new();
    for at in 0..1999 {
        edges.push(all(id(at), id(at + 1), EdgeKind::Dependency));
        if at % 10 == 0 && at + 2 < 2000 {
            edges.push(any(id(at), id(at + 2), EdgeKind::Capacity));
        }
    }
    edges.push(running(id(1999)));
    let snapshot = classify(&facts(&[], edges), 100, None);
    assert_eq!(snapshot.items.len(), 2000);
    assert!(snapshot.items.iter().all(|(item, _)| will(&snapshot, item)));
    let first = verdict(&snapshot, &id(0));
    assert_eq!(first.chain.links.len(), MAX_CHAIN_LINKS);
    // The shortest chain takes each of the 200 `Any` shortcuts.
    assert_eq!(first.chain.more, 1800 - MAX_CHAIN_LINKS);
    assert_eq!(first.chain.end, ChainEnd::Running);
    assert!(
        first
            .chain
            .text()
            .ends_with("waits through 1768 more links to running work")
    );
}

#[test]
fn a_two_thousand_item_ring_is_one_cycle() {
    let id = |at: usize| task(&format!("t{at:04}"));
    let edges = (0..2000)
        .map(|at| all(id(at), id((at + 1) % 2000), EdgeKind::Dependency))
        .collect();
    let snapshot = classify(&facts(&[], edges), 100, None);
    assert!(
        snapshot
            .items
            .iter()
            .all(|(item, _)| cannot(&snapshot, item))
    );
    assert_eq!(snapshot.cycles.len(), 1);
    assert_eq!(snapshot.cycles[0].links.len(), MAX_CHAIN_LINKS);
    assert_eq!(snapshot.cycles[0].more, 2000 - MAX_CHAIN_LINKS);
}

#[test]
fn a_terminal_one_link_away_beats_two_links_to_an_item_with_nothing_recorded() {
    let facts = facts(
        &[
            (task("a"), "A"),
            (task("b"), "B"),
            (task("c"), "C"),
            (task("d"), "D"),
        ],
        vec![
            all(task("a"), task("b"), EdgeKind::Dependency),
            all(task("b"), task("c"), EdgeKind::Dependency),
            all(task("a"), task("d"), EdgeKind::Dependency),
            running(task("d")),
        ],
    );
    let snapshot = classify(&facts, 1, None);
    let a = verdict(&snapshot, &task("a"));
    assert_eq!(a.chain.end, ChainEnd::Running);
    assert_eq!(a.chain.links.len(), 2);
    assert_eq!(
        a.chain.text(),
        "A waits for D, which waits for running work (dependency)"
    );
}

#[test]
fn a_never_terminal_one_link_away_beats_going_around_a_cycle() {
    let facts = facts(
        &[
            (task("a"), "A"),
            (task("b"), "B"),
            (task("m1"), "M1"),
            (task("m2"), "M2"),
            (task("m3"), "M3"),
        ],
        vec![
            all(task("a"), task("m1"), EdgeKind::Dependency),
            all(task("a"), task("b"), EdgeKind::Dependency),
            edge(
                task("b"),
                Target::Never {
                    reason: "no workflow".into(),
                },
                EdgeKind::Dependency,
                Mode::All,
                "",
            ),
            all(task("m1"), task("m2"), EdgeKind::Dependency),
            all(task("m2"), task("m3"), EdgeKind::Dependency),
            all(task("m3"), task("m1"), EdgeKind::Dependency),
        ],
    );
    let snapshot = classify(&facts, 1, None);
    let a = verdict(&snapshot, &task("a"));
    assert_eq!(a.chain.end, ChainEnd::Never);
    assert_eq!(
        a.arrival,
        WaitArrival::CannotArrive {
            reason: "no workflow".into()
        }
    );
    assert_eq!(a.chain.links.len(), 2);
    assert_eq!(snapshot.cycles.len(), 1);
    assert_eq!(
        verdict(&snapshot, &task("m2")).chain.text(),
        "M2 waits for M3, which waits for M1, which waits for M2"
    );
}

#[test]
fn a_dense_component_has_one_shortest_way_around_for_every_member() {
    let id = |at: usize| task(&format!("t{at:03}"));
    let mut edges = Vec::new();
    for at in 0..300 {
        for hop in 1..=20 {
            edges.push(all(id(at), id((at + hop) % 300), EdgeKind::Dependency));
        }
    }
    let facts = facts(&[], edges);
    let snapshot = classify(&facts, 1, None);
    assert_eq!(snapshot.cycles.len(), 1);
    let cycle = &snapshot.cycles[0];
    // Fifteen hops of twenty is the shortest way from t000 around 300 items.
    assert_eq!(cycle.links.len(), 15);
    assert_eq!(cycle.more, 0);
    assert_eq!(cycle.links[0].item, id(0));
    for (item, classified) in &snapshot.items {
        assert!(cannot(&snapshot, item), "{item:?}");
        assert!(
            matches!(classified.chain.end, ChainEnd::Cycle { .. }),
            "{item:?}"
        );
        assert!(classified.chain.links.len() <= MAX_CHAIN_LINKS);
    }
    let mut shuffled = facts;
    shuffled.edges.reverse();
    assert_eq!(classify(&shuffled, 1, None), snapshot);
}

#[test]
fn a_long_cycle_keeps_32_links_and_every_breaker() {
    let id = |at: usize| task(&format!("t{at:02}"));
    let mut edges: Vec<Edge> = (0..39)
        .map(|at| all(id(at), id(at + 1), EdgeKind::Dependency))
        .collect();
    edges.push(edge(
        id(39),
        Target::Item(id(0)),
        EdgeKind::Area,
        Mode::All,
        "editor",
    ));
    let snapshot = classify(&facts(&[], edges), 1, None);
    assert_eq!(snapshot.cycles.len(), 1);
    let cycle = &snapshot.cycles[0];
    assert_eq!(cycle.links.len(), MAX_CHAIN_LINKS);
    assert_eq!(cycle.more, 40 - MAX_CHAIN_LINKS);
    assert_eq!(cycle.links[0].item, id(0));
    assert_eq!(
        cycle.breakers,
        vec![
            "`task: drop` on task:t00".to_string(),
            "an `[[exempt]]` entry for area `editor` between task:t39 and task:t00".to_string(),
        ]
    );
}

fn mixed() -> Facts {
    let mut mixed = incident();
    for more in [
        slots(person(run("h2"), EdgeKind::Gate, "g")),
        facts(
            &[(task("x"), "X"), (task("y"), "Y")],
            vec![
                all(task("x"), task("y"), EdgeKind::Dependency),
                any(task("x"), task("T1"), EdgeKind::Dependency),
                any(task("x"), run("h1"), EdgeKind::Dependency),
                running(task("y")),
            ],
        ),
    ] {
        mixed.items.extend(more.items);
        mixed.edges.extend(more.edges);
    }
    mixed
}

#[test]
fn shuffled_input_gives_an_equal_snapshot() {
    let facts = mixed();
    let expected = classify(&facts, 100, None);
    for rotate in 0..facts.edges.len() {
        let mut shuffled = facts.clone();
        shuffled.edges.reverse();
        shuffled.edges.rotate_left(rotate);
        shuffled.items.reverse();
        shuffled.edges.extend(facts.edges.first().cloned());
        assert_eq!(
            classify(&shuffled, 100, None),
            expected,
            "rotation {rotate}"
        );
    }
}

#[test]
fn since_carries_forward_while_the_kind_of_arrival_is_unchanged() {
    let waiting = facts(&[], vec![all(task("a"), task("b"), EdgeKind::Dependency)]);
    let first = classify(&waiting, 10, None);
    assert_eq!(verdict(&first, &task("a")).since, 10);
    let mut running_now = waiting.clone();
    running_now.edges.push(running(task("b")));
    let second = classify(&running_now, 20, Some(&first));
    assert_eq!(verdict(&second, &task("a")).since, 10);
    let mut gated = waiting;
    gated.edges.push(person(task("b"), EdgeKind::Question, ""));
    let third = classify(&gated, 30, Some(&second));
    assert_eq!(verdict(&third, &task("a")).since, 30);
    let fourth = classify(&gated, 40, Some(&third));
    assert_eq!(verdict(&fourth, &task("a")).since, 30);
}

#[test]
fn an_item_with_no_edges_will_arrive_with_nothing_recorded() {
    let snapshot = classify(&facts(&[(task("x"), "X")], Vec::new()), 1, None);
    let x = verdict(&snapshot, &task("x"));
    assert_eq!(
        x.arrival,
        WaitArrival::WillArrive {
            next: "nothing recorded".into()
        }
    );
    assert_eq!(x.chain.end, ChainEnd::Nothing);
    assert_eq!(x.chain.text(), "X has nothing recorded");
}

#[test]
fn a_never_terminal_cannot_arrive_and_is_no_cycle() {
    let facts = facts(
        &[],
        vec![
            edge(
                task("a"),
                Target::Never {
                    reason: "no workflow".into(),
                },
                EdgeKind::Dependency,
                Mode::All,
                "",
            ),
            all(task("b"), task("a"), EdgeKind::Dependency),
        ],
    );
    let snapshot = classify(&facts, 1, None);
    for item in [task("a"), task("b")] {
        let verdict = verdict(&snapshot, &item);
        assert_eq!(
            verdict.arrival,
            WaitArrival::CannotArrive {
                reason: "no workflow".into()
            }
        );
        assert_eq!(verdict.chain.end, ChainEnd::Never);
    }
    assert!(snapshot.cycles.is_empty());
}

#[test]
fn another_project_will_arrive() {
    let facts = facts(
        &[],
        vec![edge(
            task("a"),
            Target::OtherProject {
                name: "other".into(),
            },
            EdgeKind::Pool,
            Mode::All,
            "",
        )],
    );
    let snapshot = classify(&facts, 1, None);
    let a = verdict(&snapshot, &task("a"));
    assert_eq!(
        a.arrival,
        WaitArrival::WillArrive {
            next: "waits on another project `other`".into()
        }
    );
    assert_eq!(a.chain.end, ChainEnd::OtherProject);
}

#[test]
fn breakers_follow_the_cycle_link_kinds() {
    let facts = facts(
        &[
            (task("a"), "A"),
            (task("b"), "B"),
            (run("r"), "R"),
            (request(1), "Q"),
            (hold("h"), "H"),
            (run("h"), "RH"),
        ],
        vec![
            edge(
                task("a"),
                Target::Item(task("b")),
                EdgeKind::Area,
                Mode::All,
                "editor",
            ),
            all(task("b"), run("r"), EdgeKind::Owner),
            all(run("r"), request(1), EdgeKind::Pool),
            all(request(1), hold("h"), EdgeKind::Pool),
            all(hold("h"), run("h"), EdgeKind::Holder),
            all(run("h"), task("a"), EdgeKind::Gate),
        ],
    );
    let snapshot = classify(&facts, 1, None);
    assert_eq!(snapshot.cycles.len(), 1);
    assert_eq!(
        snapshot.cycles[0].breakers,
        vec![
            "`task: drop` on B".to_string(),
            "an `[[exempt]]` entry for area `editor` between A and B".to_string(),
            "`lanes: adopt` on R: reruns the holder; its task stays in flight, so this row stays \
             cannot arrive until it finishes"
                .to_string(),
            "`pool: release` on H".to_string(),
            "`workflow: cancel` on RH".to_string(),
            "the Waits tab's `a` or `bongos wait answer` for RH".to_string(),
        ]
    );

    let quiet = self::facts(
        &[],
        vec![
            all(task("x"), task("y"), EdgeKind::Dependency),
            all(
                task("y"),
                ItemRef::QueueItem {
                    queue: "q".into(),
                    item: "i".into(),
                },
                EdgeKind::Prerequisite,
            ),
            all(
                ItemRef::QueueItem {
                    queue: "q".into(),
                    item: "i".into(),
                },
                run("z"),
                EdgeKind::Claim,
            ),
            all(run("z"), task("x"), EdgeKind::Capacity),
        ],
    );
    let snapshot = classify(&quiet, 1, None);
    assert_eq!(snapshot.cycles.len(), 1);
    assert!(snapshot.cycles[0].breakers.is_empty());
}

// An owner link offers `lanes: adopt` only where its unit holds a halted or blocked run: a unit
// waiting for its leaf while its run is running offers none.
#[test]
fn adopt_is_offered_only_for_a_halted_or_blocked_holder() {
    let facts_with = |run_waits: Target, kind: EdgeKind| {
        facts(
            &[
                (task("a"), "A"),
                (task("b"), "B"),
                (task("c"), "C"),
                (run("r"), "R"),
            ],
            vec![
                all(task("a"), task("b"), EdgeKind::Area),
                all(task("b"), task("c"), EdgeKind::Owner),
                all(task("c"), task("a"), EdgeKind::Dependency),
                all(task("b"), run("r"), EdgeKind::Owner),
                edge(run("r"), run_waits, kind, Mode::All, "r waits"),
            ],
        )
    };
    let adopt = |facts: &Facts| -> Vec<String> {
        let snapshot = classify(facts, 1, None);
        assert_eq!(snapshot.cycles.len(), 1);
        snapshot.cycles[0]
            .breakers
            .iter()
            .filter(|line| line.starts_with("`lanes: adopt`"))
            .cloned()
            .collect()
    };
    let running = facts_with(
        Target::Running {
            what: "the job".into(),
        },
        EdgeKind::Capacity,
    );
    assert_eq!(adopt(&running), Vec::<String>::new());
    let halted = facts_with(
        Target::Person {
            what: "the run is halted".into(),
        },
        EdgeKind::Stop,
    );
    assert_eq!(
        adopt(&halted),
        vec![
            "`lanes: adopt` on R: reruns the holder; its task stays in flight, so this row stays \
             cannot arrive until it finishes"
                .to_string()
        ]
    );
}

#[test]
fn a_cycle_keeps_its_key_and_links_across_rebuilds() {
    let first = classify(&incident(), 1, None);
    let mut grown = incident();
    grown.edges.reverse();
    grown.items.push((task("A0"), "A0".into()));
    grown
        .edges
        .push(all(task("A0"), task("T2"), EdgeKind::Dependency));
    grown.edges.push(running(task("z")));
    let second = classify(&grown, 2, Some(&first));
    assert_eq!(second.cycles, first.cycles);
    assert_eq!(second.cycles[0].key, "task:T1>task:T2");
    assert_eq!(verdict(&second, &task("T2")).since, 1);
    assert_eq!(verdict(&second, &task("A0")).since, 2);
}
