use bongos_pools_model::{
    Hold, Holder, HolderLabel, HolderPath, HostRef, Level, Need, OwnerKey, PoolKind, PoolState,
    PoolTable, RequestId, Timestamp, Waiter,
};
use bongos_wait_graph_model::{Edge, EdgeKind, ItemRef, Mode, Target};

use crate::queues::ClaimedItem;
use crate::wait_graph_source::facts_of;

const HOST: HostRef = HostRef { pid: 1, start: 1 };

fn holder(project: &str, owner: &str, level: Level, label: &str) -> Holder {
    Holder {
        project: project.to_string(),
        path: HolderPath {
            owner: OwnerKey(owner.to_string()),
            level,
        },
        label: HolderLabel(label.to_string()),
        host: HOST,
        process: None,
    }
}

fn need(count: u32) -> Need {
    Need {
        pool: "gpu".to_string(),
        mode: None,
        count: Some(count),
    }
}

fn hold(ticket: u64, holder: Holder, count: u32) -> Hold {
    Hold {
        ticket,
        request: RequestId(ticket),
        holder,
        need: need(count),
        since: Timestamp(0),
    }
}

fn waiter(ticket: u64, request: u64, holder: Holder, count: u32) -> Waiter {
    Waiter {
        ticket,
        request: RequestId(request),
        holder,
        mixed: false,
        need: need(count),
        since: Timestamp(0),
    }
}

fn table(kind: PoolKind, size: u32, holds: Vec<Hold>, waiters: Vec<Waiter>) -> PoolTable {
    let mut pool = PoolState::new(kind, size);
    pool.holds = holds;
    pool.waiters = waiters;
    let mut table = PoolTable::default();
    table.pools.insert("gpu".to_string(), pool);
    table
}

fn path(project: &str, owner: &str, level: Level) -> ItemRef {
    ItemRef::PoolPath {
        project: project.to_string(),
        path: HolderPath {
            owner: OwnerKey(owner.to_string()),
            level,
        },
    }
}

fn request(id: u64) -> ItemRef {
    ItemRef::PoolRequest {
        host: HOST,
        id: RequestId(id),
    }
}

fn edges_from<'a>(edges: &'a [Edge], from: &ItemRef) -> Vec<&'a Edge> {
    edges.iter().filter(|edge| &edge.from == from).collect()
}

#[test]
fn an_enough_wait_yields_any_edges_and_a_full_pool_yields_all_edges() {
    // A slots pool of 2 held by two other runs: any one releasing frees a slot.
    let slots = table(
        PoolKind::Slots,
        2,
        vec![
            hold(1, holder("p", "a", Level::Job, "job a"), 1),
            hold(2, holder("p", "b", Level::Job, "job b"), 1),
        ],
        vec![waiter(3, 9, holder("p", "c", Level::Job, "job c"), 1)],
    );
    let facts = facts_of("p", &[&slots], &[]);
    let waits = edges_from(&facts.edges, &request(9));
    assert_eq!(waits.len(), 2);
    assert!(
        waits
            .iter()
            .all(|edge| edge.mode == Mode::Any && edge.kind == EdgeKind::Pool)
    );

    // A mutex has one holder that must release: All.
    let mutex = table(
        PoolKind::Mutex,
        1,
        vec![hold(1, holder("p", "a", Level::Job, "job a"), 1)],
        vec![waiter(2, 9, holder("p", "c", Level::Job, "job c"), 1)],
    );
    let facts = facts_of("p", &[&mutex], &[]);
    let waits = edges_from(&facts.edges, &request(9));
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].mode, Mode::All);
    assert_eq!(waits[0].to, Target::Item(path("p", "a", Level::Job)));
}

#[test]
fn a_job_level_hold_points_at_its_run() {
    let mutex = table(
        PoolKind::Mutex,
        1,
        vec![hold(1, holder("p", "run-7", Level::Job, "job on x"), 1)],
        vec![],
    );
    let facts = facts_of("p", &[&mutex], &[]);
    let from = path("p", "run-7", Level::Job);
    let holds = edges_from(&facts.edges, &from);
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0].kind, EdgeKind::Holder);
    assert_eq!(holds[0].to, Target::Item(ItemRef::Run("run-7".to_string())));
    assert!(facts.items.contains(&(from, "job on x".to_string())));
}

#[test]
fn another_projects_holder_ends_at_other_project() {
    let mutex = table(
        PoolKind::Mutex,
        1,
        vec![hold(1, holder("q", "run-1", Level::Job, "job"), 1)],
        vec![waiter(2, 9, holder("p", "c", Level::Job, "job c"), 1)],
    );
    let facts = facts_of("p", &[&mutex], &[]);
    let holds = edges_from(&facts.edges, &path("q", "run-1", Level::Job));
    assert_eq!(holds.len(), 1);
    assert_eq!(
        holds[0].to,
        Target::OtherProject {
            name: "q".to_string()
        }
    );
}

#[test]
fn check_and_tree_holders_end_at_running_and_the_lane() {
    let mutex = table(
        PoolKind::Slots,
        2,
        vec![
            hold(1, holder("p", "check/t/lint", Level::Run, "lint"), 1),
            hold(2, holder("p", "tree/lane-2", Level::Run, "tree"), 1),
        ],
        vec![],
    );
    let facts = facts_of("p", &[&mutex], &[]);
    let check = edges_from(&facts.edges, &path("p", "check/t/lint", Level::Run));
    assert_eq!(
        check[0].to,
        Target::Running {
            what: "lint".to_string()
        }
    );
    let tree = edges_from(&facts.edges, &path("p", "tree/lane-2", Level::Run));
    assert_eq!(
        tree[0].to,
        Target::Item(ItemRef::Lane("lane-2".to_string()))
    );
}

#[test]
fn a_waiter_queues_behind_an_older_waiter() {
    let mutex = table(
        PoolKind::Mutex,
        1,
        vec![hold(1, holder("p", "a", Level::Job, "job a"), 1)],
        vec![
            waiter(2, 8, holder("p", "b", Level::Job, "job b"), 1),
            waiter(3, 9, holder("p", "c", Level::Job, "job c"), 1),
        ],
    );
    let facts = facts_of("p", &[&mutex], &[]);
    let waits = edges_from(&facts.edges, &request(9));
    assert!(waits.iter().any(|edge| edge.to == Target::Item(request(8))));
    assert!(
        edges_from(&facts.edges, &request(8))
            .iter()
            .all(|edge| edge.to != Target::Item(request(9)))
    );
}

#[test]
fn a_claim_points_at_its_run() {
    let claim = ClaimedItem {
        queue: "work".to_string(),
        item: "i1".to_string(),
        run: "run-4".to_string(),
        text: "queue work item 1 claimed by lane 1".to_string(),
    };
    let facts = facts_of("p", &[], &[claim]);
    let from = ItemRef::QueueItem {
        queue: "work".to_string(),
        item: "i1".to_string(),
    };
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].from, from);
    assert_eq!(facts.edges[0].kind, EdgeKind::Claim);
    assert_eq!(
        facts.edges[0].to,
        Target::Item(ItemRef::Run("run-4".to_string()))
    );
    assert_eq!(
        facts.items,
        vec![(from, "queue work item 1 claimed by lane 1".to_string())]
    );
}
