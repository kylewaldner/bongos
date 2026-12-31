//! The cost of one watcher pass (Risk 4): every shipped watcher over a snapshot of 50 runs and 10
//! lanes, files included, and the size of that snapshot.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bongos_supervision_model::pass::{Inputs, Thresholds};
use bongos_supervision_model::snapshot::{
    CheckWaiting, Failure, Lane, LaneState, Lifecycle, Location, Node, Run, Snapshot, Timestamp,
    Wait, Writer,
};
use serde_json::Value;

use crate::watch::watcher_host::{
    DefinitionReader, HostConfig, HostPaths, Probe, Seams, WatcherHost,
};
use crate::watch::watcher_scripts::{ScriptJob, ScriptRunner};

const T0: Timestamp = 1_800_000_000_000;
const BUDGET: Duration = Duration::from_millis(50);

struct NoProject;

impl DefinitionReader for NoProject {
    fn watcher_files(&mut self) -> Result<BTreeMap<String, String>, String> {
        Ok(BTreeMap::new())
    }
}

struct Alive;

impl Probe for Alive {
    fn writer_alive(&self, _writer: &Writer) -> bool {
        true
    }

    fn inputs(&self, snapshot: &Snapshot) -> Inputs {
        let mut inputs = Inputs::default();
        for location in &snapshot.locations {
            inputs
                .free_bytes
                .insert(location.name.clone(), (1 << 30, 1 << 40));
        }
        inputs
    }
}

struct NoScripts;

impl ScriptRunner for NoScripts {
    fn run(&mut self, _job: &ScriptJob) -> Result<Value, String> {
        Err("none".to_string())
    }
}

fn synthetic_snapshot() -> Snapshot {
    let mut snapshot = Snapshot {
        at: T0,
        writer: Writer {
            pid: 100,
            start_time: 5,
            mode: "host".to_string(),
            gone: false,
        },
        live: true,
        ..Snapshot::default()
    };
    for lane in 0..10 {
        snapshot.lanes.push(Lane {
            id: format!("lane-{lane}"),
            kind: "build".to_string(),
            state: if lane == 9 {
                LaneState::Halted
            } else {
                LaneState::Running
            },
            halt_reason: (lane == 9).then(|| "disk full".to_string()),
            host_pid: Some(2000 + lane),
            recorded_live: true,
            ..Lane::default()
        });
    }
    for run in 0..50u32 {
        let failed = run % 10 == 0;
        snapshot.runs.push(Run {
            id: format!("run-{run}"),
            workflow: format!("workflow-{}", run % 5),
            lane: format!("lane-{}", run % 10),
            lifecycle: if failed {
                Lifecycle::Failed
            } else {
                Lifecycle::Running
            },
            failure: failed.then(|| Failure {
                class: "task".to_string(),
                reason: "the tests failed".to_string(),
                key: format!("task:tests-failed:node-{run}"),
            }),
            nodes: (0..4)
                .map(|node| Node {
                    key: format!("node-{node}"),
                    attempt: Some(1),
                    pid: Some(10_000 + run * 10 + node),
                    start_time: Some(1),
                    last_output_at: Some(T0 - i64::from(run) * 60_000),
                    ..Node::default()
                })
                .collect(),
            ..Run::default()
        });
        if run % 7 == 0 {
            snapshot.waits.push(Wait {
                run: format!("run-{run}"),
                reason: "environment".to_string(),
                since: T0 - 8 * 3_600_000,
                long: true,
            });
        }
    }
    for check in 0..5 {
        snapshot.checks_waiting.push(CheckWaiting {
            task: format!("task-{check}"),
            check: "tests".to_string(),
            pool: "gpu".to_string(),
            since: T0 - 3_600_000,
        });
    }
    for location in 0..4 {
        snapshot.locations.push(Location {
            name: format!("location-{location}"),
            path: format!("/srv/location-{location}"),
            floor: None,
        });
    }
    snapshot
}

#[test]
fn one_pass_over_fifty_runs_and_ten_lanes_stays_in_budget() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let paths = HostPaths::new(&dir.path().join("state"));
    std::fs::create_dir_all(&paths.dir).expect("the watchers directory");
    let snapshot = synthetic_snapshot();
    let text = snapshot.to_json();
    std::fs::write(paths.snapshot(), &text).expect("the snapshot");
    let mut host = WatcherHost::start(
        paths,
        HostConfig {
            thresholds: Thresholds::default(),
            script_timeout: Duration::from_secs(20),
            pid: 1,
            start_time: 1,
            bongos_version: "perf".to_string(),
        },
        Seams {
            reader: Box::new(NoProject),
            probe: Box::new(Alive),
            scripts: Box::new(NoScripts),
            notify: Box::new(|_, _| {}),
        },
    )
    .expect("the host starts");
    let mut best = Duration::MAX;
    for pass in 0..5 {
        // Every watcher is due again a minute later.
        let now = T0 + pass * 61_000;
        let started = Instant::now();
        let report = host.pass(now).expect("a pass");
        best = best.min(started.elapsed());
        assert_eq!(report.ran.len(), 11);
    }
    println!(
        "watcher pass: best of 5 {:.3} ms over 50 runs and 10 lanes; snapshot {} bytes",
        best.as_secs_f64() * 1000.0,
        text.len()
    );
    assert!(best < BUDGET, "one pass took {best:?}, over {BUDGET:?}");
}
