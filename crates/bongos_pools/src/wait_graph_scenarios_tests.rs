//! A pool held by a job that waits for a person, and the job queued behind it: the verdicts of the
//! wait graph, the deadlock the pools refuse, and the recovery once the hold is released. Pure: the
//! facts come from the pools' mapping and the verdicts from the classifier, at a time the test
//! names.

use bongos_pools_model::{
    Hold, Holder, HolderLabel, HolderPath, HostRef, Level, Need, OwnerKey, PoolKind, PoolState,
    PoolTable, Refused, Request, RequestId, Timestamp, Waiter, would_cycle_through,
};
use bongos_wait_graph_model::{
    Edge, EdgeKind, Facts, GraphSnapshot, ItemRef, Mode, Target, WaitArrival, classify,
};

use crate::wait_graph_source::facts_of;

const HOST: HostRef = HostRef { pid: 1, start: 1 };
const NOW: i64 = 1_000_000;

fn holder(owner: &str, level: Level, label: &str) -> Holder {
    Holder {
        project: "p".to_string(),
        path: HolderPath {
            owner: OwnerKey(owner.to_string()),
            level,
        },
        label: HolderLabel(label.to_string()),
        host: HOST,
        process: None,
    }
}

fn need() -> Need {
    Need {
        pool: "P".to_string(),
        mode: None,
        count: Some(1),
    }
}

fn table(holds: Vec<Hold>, waiters: Vec<Waiter>) -> PoolTable {
    let mut pool = PoolState::new(PoolKind::Mutex, 1);
    pool.holds = holds;
    pool.waiters = waiters;
    let mut table = PoolTable::default();
    table.pools.insert("P".to_string(), pool);
    table
}

fn hold(ticket: u64, holder: Holder) -> Hold {
    Hold {
        ticket,
        request: RequestId(ticket),
        holder,
        need: need(),
        since: Timestamp(0),
    }
}

fn run(id: &str) -> ItemRef {
    ItemRef::Run(id.to_string())
}

fn edge(from: ItemRef, to: Target, kind: EdgeKind, why: &str) -> Edge {
    Edge {
        from,
        to,
        kind,
        mode: Mode::All,
        why: why.to_string(),
    }
}

/// J1 holds P and waits at a gate for a person; J2 is queued for P. The runs' own facts come from
/// another source, so they are added here.
fn queued_behind_a_gate() -> Facts {
    let j1 = holder("run-j1", Level::Job, "job J1");
    let j2 = holder("run-j2", Level::Job, "job J2");
    let table = table(
        vec![hold(1, j1)],
        vec![Waiter {
            ticket: 2,
            request: RequestId(7),
            holder: j2,
            mixed: false,
            need: need(),
            since: Timestamp(0),
        }],
    );
    let mut facts = facts_of("p", &[&table], &[]);
    facts.items.push((run("run-j1"), "J1".to_string()));
    facts.items.push((run("run-j2"), "J2".to_string()));
    facts.edges.push(edge(
        run("run-j1"),
        Target::Person {
            what: "approve the deploy".to_string(),
        },
        EdgeKind::Gate,
        "approve the deploy",
    ));
    facts.edges.push(edge(
        run("run-j2"),
        Target::Item(ItemRef::PoolRequest {
            host: HOST,
            id: RequestId(7),
        }),
        EdgeKind::Pool,
        "waits in a pool",
    ));
    facts
}

/// J1 also waits on a prerequisite whose target is J2's task.
fn with_prerequisite_on_j2(mut facts: Facts) -> Facts {
    facts
        .items
        .push((ItemRef::Task("t-j2".to_string()), "J2 task".to_string()));
    facts.edges.push(edge(
        run("run-j1"),
        Target::Item(ItemRef::Task("t-j2".to_string())),
        EdgeKind::Prerequisite,
        "waits for prerequisite J2 task",
    ));
    facts.edges.push(edge(
        ItemRef::Task("t-j2".to_string()),
        Target::Item(run("run-j2")),
        EdgeKind::Owner,
        "job run run-j2",
    ));
    facts
}

fn arrival(snapshot: &GraphSnapshot, item: &ItemRef) -> WaitArrival {
    snapshot
        .get(item)
        .expect("the item is classified")
        .arrival
        .clone()
}

fn third_request() -> Request {
    Request {
        id: RequestId(9),
        holder: holder(
            "run-j2",
            Level::Step {
                key: "s2".to_string(),
            },
            "J2 step",
        ),
        mixed: false,
        needs: vec![need()],
    }
}

fn table_of(facts_holds: bool) -> PoolTable {
    let j1 = holder("run-j1", Level::Job, "job J1");
    let j2 = holder("run-j2", Level::Job, "job J2");
    if facts_holds {
        table(
            vec![hold(1, j1)],
            vec![Waiter {
                ticket: 2,
                request: RequestId(7),
                holder: j2,
                mixed: false,
                need: need(),
                since: Timestamp(0),
            }],
        )
    } else {
        table(vec![hold(3, j2)], Vec::new())
    }
}

#[test]
fn a_job_queued_behind_a_hold_that_waits_at_a_gate_needs_you() {
    let snapshot = classify(&queued_behind_a_gate(), NOW, None);
    assert!(
        matches!(
            arrival(&snapshot, &run("run-j2")),
            WaitArrival::NeedsYou { .. }
        ),
        "{:?}",
        arrival(&snapshot, &run("run-j2"))
    );
    assert!(snapshot.cycles.is_empty(), "{:?}", snapshot.cycles);
}

#[test]
fn a_prerequisite_on_the_queued_jobs_task_closes_a_cycle_that_cannot_arrive() {
    let facts = with_prerequisite_on_j2(queued_behind_a_gate());
    let snapshot = classify(&facts, NOW, None);
    assert!(
        matches!(
            arrival(&snapshot, &run("run-j2")),
            WaitArrival::CannotArrive { .. }
        ),
        "{:?}",
        arrival(&snapshot, &run("run-j2"))
    );
    assert_eq!(snapshot.cycles.len(), 1, "{:?}", snapshot.cycles);
    let breakers = &snapshot.cycles[0].breakers;
    assert!(
        breakers
            .iter()
            .any(|line| line.starts_with("`pool: release`")),
        "{breakers:?}"
    );
    assert!(
        breakers
            .iter()
            .any(|line| line.starts_with("`workflow: cancel`")),
        "{breakers:?}"
    );
}

#[test]
fn a_third_request_for_the_pool_is_refused_with_the_chain() {
    let facts = with_prerequisite_on_j2(queued_behind_a_gate());
    let snapshot = classify(&facts, NOW, None);
    assert!(!snapshot.owner_edges.is_empty());
    let table = table_of(true);
    let refused = would_cycle_through(&[&table], &third_request(), &snapshot.owner_edges);
    let Err(Refused::Deadlock { cycle }) = refused else {
        panic!("expected a deadlock, got {refused:?}");
    };
    assert!(cycle.len() >= 2, "{cycle:?}");
    assert!(
        cycle.iter().any(|link| link
            .through
            .as_deref()
            .is_some_and(|through| through.contains("prerequisite"))),
        "{cycle:?}"
    );
}

#[test]
fn releasing_the_hold_recovers_the_rows_and_the_pool_takes_requests_again() {
    let facts = with_prerequisite_on_j2(queued_behind_a_gate());
    let before = classify(&facts, NOW, None);
    assert!(matches!(
        arrival(&before, &run("run-j2")),
        WaitArrival::CannotArrive { .. }
    ));

    // `pool: release` on J1's hold: J2 is granted and runs.
    let released = table_of(false);
    let mut facts = facts_of("p", &[&released], &[]);
    facts.items.push((run("run-j1"), "J1".to_string()));
    facts.items.push((run("run-j2"), "J2".to_string()));
    facts
        .items
        .push((ItemRef::Task("t-j2".to_string()), "J2 task".to_string()));
    facts.edges.push(edge(
        run("run-j2"),
        Target::Running {
            what: "its job".to_string(),
        },
        EdgeKind::Dependency,
        "running",
    ));
    facts.edges.push(edge(
        run("run-j1"),
        Target::Item(ItemRef::Task("t-j2".to_string())),
        EdgeKind::Prerequisite,
        "waits for prerequisite J2 task",
    ));
    facts.edges.push(edge(
        ItemRef::Task("t-j2".to_string()),
        Target::Item(run("run-j2")),
        EdgeKind::Owner,
        "job run run-j2",
    ));
    let after = classify(&facts, NOW + 1, Some(&before));
    assert!(after.cycles.is_empty(), "{:?}", after.cycles);
    assert!(matches!(
        arrival(&after, &run("run-j2")),
        WaitArrival::WillArrive { .. }
    ));

    let other = Request {
        holder: holder("run-j3", Level::Job, "job J3"),
        ..third_request()
    };
    let verdict = would_cycle_through(&[&released], &other, &after.owner_edges);
    assert!(verdict.is_ok(), "{verdict:?}");
}
