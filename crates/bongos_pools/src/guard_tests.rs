//! Disk guards (the path they read, the free-space fact the test injects) and script guards (the
//! reading of an injected runner, and that a running script never holds up the operation queue).

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bongos_pools_model::{GuardCheck, PoolKind};
use futures::channel::oneshot;
use gpui::TestAppContext;

use crate::broker_tests::{
    GIB, POLL, Project, World, ask, guarded, holds, lease, need, pool, read, waiters, watch,
};
use crate::store_test_support::host;
use crate::{PoolsEvent, ScriptOutput};

fn disk(gb: f64, path: Option<&str>) -> GuardCheck {
    GuardCheck::FreeDiskGb {
        gb,
        path: path.map(str::to_string),
    }
}

fn script_guard(name: &str) -> crate::PoolConfig {
    guarded(
        name,
        PoolKind::Guard,
        GuardCheck::Script("pools/net.sh".to_string()),
    )
}

fn answer(project: &Project, exit: i32, first_line: &str) {
    *project.readers.script.lock().unwrap() = Some(Ok(ScriptOutput {
        exit,
        first_line: first_line.to_string(),
    }));
}

/// The next script run of `project` waits until the returned sender is used.
fn gate(project: &Project) -> oneshot::Sender<()> {
    let (open, closed) = oneshot::channel();
    *project.readers.script_gate.lock().unwrap() = Some(closed);
    open
}

fn released(project: &Project, owner: &str) -> usize {
    project
        .events
        .borrow()
        .iter()
        .filter(|event| matches!(event, PoolsEvent::Released { owner: o, .. } if o.0 == owner))
        .count()
}

#[gpui::test]
fn a_disk_guard_passes_and_fails_by_the_free_space_it_is_given(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![guarded(
            "disk",
            PoolKind::Guard,
            disk(20.0, Some("{project_folder}")),
        )],
        vec![],
    );
    *a.readers.disk.lock().unwrap() = Some(10 * GIB);
    let waiting = a.broker.acquire(ask("job", &[need("disk")]));
    let status = waiting.status_source();
    let outcome = watch(cx, waiting);
    cx.run_until_parked();
    assert_eq!(
        status.status().blocked_text().unwrap(),
        "guard on disk failed (10.0 GB, needs 20 GB)"
    );
    assert_eq!(
        *a.readers.disk_paths.lock().unwrap(),
        vec![a.root.path().to_path_buf()],
        "{{project_folder}} is the project's folder"
    );

    *a.readers.disk.lock().unwrap() = Some(30 * GIB);
    world.advance(cx, Duration::from_secs(4));
    assert!(
        outcome.borrow().is_none(),
        "no new reading before the interval"
    );
    world.advance(cx, Duration::from_secs(1));
    assert!(lease(&outcome).hold_ids().is_empty());
}

#[gpui::test]
fn a_disk_guard_that_cannot_be_read_fails_with_its_reason(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![guarded("disk", PoolKind::Guard, disk(1.0, None))],
        vec![],
    );
    let waiting = a.broker.acquire(ask("job", &[need("disk")]));
    cx.run_until_parked();
    let text = waiting.status().blocked_text().unwrap();
    assert!(
        text.starts_with("guard on disk failed (0.0 GB, needs 1 GB): free disk of"),
        "{text}"
    );
    assert!(text.ends_with("could not be read"), "{text}");
}

#[gpui::test]
fn a_disk_guard_reads_the_folder_it_names_or_the_project_folder(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![
            guarded("none", PoolKind::Guard, disk(1.0, None)),
            guarded("relative", PoolKind::Guard, disk(1.0, Some("data"))),
            guarded(
                "inside",
                PoolKind::Guard,
                disk(1.0, Some("{project_folder}/data")),
            ),
            guarded("absolute", PoolKind::Guard, disk(1.0, Some("/mnt/big"))),
        ],
        vec![],
    );
    *a.readers.disk.lock().unwrap() = Some(100 * GIB);
    let names = ["none", "relative", "inside", "absolute"];
    let needs: Vec<_> = names.iter().map(|name| need(name)).collect();
    let outcome = watch(cx, a.broker.acquire(ask("job", &needs)));
    cx.run_until_parked();
    let _lease = lease(&outcome);
    let root = a.root.path().to_path_buf();
    let mut paths = a.readers.disk_paths.lock().unwrap().clone();
    paths.sort();
    let mut expected: Vec<PathBuf> = vec![
        root.clone(),
        root.join("data"),
        root.join("data"),
        PathBuf::from("/mnt/big"),
    ];
    expected.sort();
    assert_eq!(paths, expected);
}

#[gpui::test]
fn a_machine_disk_guard_reads_the_path_of_the_project_that_set_the_pool(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![guarded(
            "scratch",
            PoolKind::Guard,
            disk(20.0, Some("/mnt/data")),
        )],
    );
    let b = world.project(
        cx,
        "b",
        host(2),
        vec![],
        vec![guarded(
            "scratch",
            PoolKind::Guard,
            disk(4.0, Some("/mnt/other")),
        )],
    );
    *b.readers.disk.lock().unwrap() = Some(10 * GIB);
    let waiting = b.broker.acquire(ask("b-job", &[need("scratch")]));
    let status = waiting.status_source();
    let outcome = watch(cx, waiting);
    cx.run_until_parked();
    assert_eq!(
        status.status().blocked_text().unwrap(),
        "guard on scratch failed (10.0 GB, needs 20 GB)",
        "the figure of the project that set the pool"
    );
    assert_eq!(
        *b.readers.disk_paths.lock().unwrap(),
        vec![PathBuf::from("/mnt/data")],
        "and its path, not b's"
    );
    assert!(a.readers.disk_paths.lock().unwrap().is_empty());

    // a's broker reads nothing while b's reading is fresh, and both see 25 GB once it is read.
    *b.readers.disk.lock().unwrap() = Some(25 * GIB);
    world.advance(cx, Duration::from_secs(5));
    assert!(lease(&outcome).hold_ids().is_empty());
    assert!(a.readers.disk_paths.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_script_guard_passes_on_exit_zero_and_fails_with_its_exit_and_first_line(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let a = world.project(cx, "a", host(1), vec![script_guard("net")], vec![]);
    answer(&a, 3, "no route to the mirror");
    let waiting = a.broker.acquire(ask("job", &[need("net")]));
    let status = waiting.status_source();
    let outcome = watch(cx, waiting);
    cx.run_until_parked();
    assert_eq!(
        status.status().blocked_text().unwrap(),
        "guard on net failed (exit 3, needs exit 0): no route to the mirror"
    );
    assert!(outcome.borrow().is_none());

    answer(&a, 0, "");
    world.advance(cx, Duration::from_secs(5));
    assert!(lease(&outcome).hold_ids().is_empty());
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 2);
    assert_eq!(status.status().guard_note, None, "the old line is gone");
}

#[gpui::test]
fn a_running_script_guard_does_not_hold_the_operation_queue(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("jobs", PoolKind::Slots, 1), script_guard("net")],
        vec![],
    );
    let first = watch(cx, a.broker.acquire(ask("first", &[need("jobs")])));
    cx.run_until_parked();
    let first = lease(&first);
    answer(&a, 0, "");
    let open = gate(&a);
    let net = a.broker.acquire(ask("net-job", &[need("net")]));
    let net_status = net.status_source();
    let net = watch(cx, net);
    let second = watch(cx, a.broker.acquire(ask("second", &[need("jobs")])));
    cx.run_until_parked();
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 1);
    assert!(net.borrow().is_none(), "the script is still running");
    assert_eq!(waiters(&read(&a).0, "jobs"), vec!["second"]);

    // The queue moves: the release and the grant it causes do not wait for the script.
    drop(first);
    cx.run_until_parked();
    assert_eq!(holds(&read(&a).0, "jobs"), vec!["second"]);
    assert_eq!(released(&a, "first"), 1, "dropped once, released once");
    let _second = lease(&second);
    assert!(net.borrow().is_none());
    assert!(net_status.status().blocked.is_some());

    // Polls while the script runs start no second run.
    world.advance(cx, Duration::from_secs(3));
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 1);
    assert!(net.borrow().is_none());

    open.send(()).unwrap();
    cx.run_until_parked();
    assert!(lease(&net).hold_ids().is_empty());
    assert_eq!(released(&a, "first"), 1);
}

#[gpui::test]
fn a_script_guard_wait_cancelled_while_the_script_runs_leaves_nothing_behind(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let a = world.project(cx, "a", host(1), vec![script_guard("net")], vec![]);
    answer(&a, 0, "");
    let open = gate(&a);
    let waiting = a.broker.acquire(ask("job", &[need("net")]));
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "net"), vec!["job"]);
    drop(waiting);
    cx.run_until_parked();
    assert!(waiters(&read(&a).0, "net").is_empty(), "withdrawn at once");

    open.send(()).unwrap();
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert!(waiters(&project, "net").is_empty());
    assert!(holds(&project, "net").is_empty());
    assert!(machine.pools.is_empty());
    assert_eq!(released(&a, "job"), 0);
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 1);

    // The reading was kept: a request a moment later runs no script.
    let again = watch(cx, a.broker.acquire(ask("again", &[need("net")])));
    cx.run_until_parked();
    assert!(lease(&again).hold_ids().is_empty());
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 1);
}

#[gpui::test]
fn a_slow_script_of_one_project_holds_up_no_other_project(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("jobs", PoolKind::Slots, 1), script_guard("net")],
        vec![],
    );
    let b = world.project(cx, "b", host(2), vec![script_guard("net")], vec![]);
    answer(&a, 0, "");
    answer(&b, 0, "");
    let open = gate(&a);
    let a_net = watch(cx, a.broker.acquire(ask("a-net", &[need("net")])));
    let b_net = watch(cx, b.broker.acquire(ask("b-net", &[need("net")])));
    let a_jobs = watch(cx, a.broker.acquire(ask("a-jobs", &[need("jobs")])));
    cx.run_until_parked();
    assert!(a_net.borrow().is_none());
    let _b_net = lease(&b_net);
    let a_jobs = lease(&a_jobs);
    drop(a_jobs);
    cx.run_until_parked();
    assert_eq!(released(&a, "a-jobs"), 1);
    assert_eq!(released(&b, "a-jobs"), 0);
    assert!(a_net.borrow().is_none());
    assert_eq!(a.readers.script_runs.load(Ordering::SeqCst), 1);
    assert_eq!(b.readers.script_runs.load(Ordering::SeqCst), 1);

    open.send(()).unwrap();
    world.advance(cx, POLL);
    assert!(lease(&a_net).hold_ids().is_empty());
}

#[gpui::test]
fn an_old_script_reading_does_not_admit_while_the_next_one_is_running(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(cx, "a", host(1), vec![script_guard("net")], vec![]);
    answer(&a, 0, "");
    let first = watch(cx, a.broker.acquire(ask("first", &[need("net")])));
    cx.run_until_parked();
    let _first = lease(&first);

    // The reading is older than the interval and the script is slow: the next request waits.
    world.advance(cx, Duration::from_secs(10));
    let open = gate(&a);
    let waiting = a.broker.acquire(ask("second", &[need("net")]));
    let status = waiting.status_source();
    let second = watch(cx, waiting);
    cx.run_until_parked();
    assert!(second.borrow().is_none());
    assert_eq!(
        status.status().blocked_text().unwrap(),
        "guard on net failed (exit -1, needs exit 0): guard script pools/net.sh is running"
    );
    open.send(()).unwrap();
    cx.run_until_parked();
    assert!(lease(&second).hold_ids().is_empty());
}
