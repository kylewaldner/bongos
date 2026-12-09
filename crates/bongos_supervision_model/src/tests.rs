use std::collections::BTreeMap;

use crate::alert::{ALERT_SCHEMA, AlertLine};
use crate::debounce::{self, Observation};
use crate::host_exit::{Decision, decide};
use crate::key::normalize_key;
use crate::pass::{Inputs, Line, Thresholds, WatcherState, filtered, finalize, pass};
use crate::snapshot::*;
use crate::watchers::*;

const T0: Timestamp = 1_800_000_000_000;
const MIN: i64 = 60_000;

fn th() -> Thresholds {
    Thresholds {
        stall_minutes: 10,
        debounce_seconds: 60,
        repeat_minutes: 30,
        interval_seconds: 30,
        long_hours: 4,
        disk_rearm_percent: 1,
        handover_timeout_seconds: 120,
        ..Thresholds::default()
    }
}

fn node(waiting: NodeWaiting, silent_min: i64) -> Node {
    Node {
        key: "build".into(),
        attempt: Some(1),
        pid: Some(7),
        start_time: Some(1),
        last_output_at: Some(T0 - silent_min * MIN),
        waiting,
        process_gone: false,
        ..Node::default()
    }
}

fn run(id: &str, nodes: Vec<Node>) -> Run {
    Run {
        id: id.into(),
        workflow: "ship".into(),
        lane: "lane1".into(),
        lifecycle: Lifecycle::Running,
        nodes,
        ..Run::default()
    }
}

fn snap(runs: Vec<Run>) -> Snapshot {
    Snapshot {
        at: T0,
        live: true,
        runs,
        ..Snapshot::default()
    }
}

fn go(
    b: Builtin,
    s: &Snapshot,
    st: &mut WatcherState,
    inputs: &Inputs,
    now: Timestamp,
) -> Vec<Line> {
    pass(b, s, st, &th(), inputs, now)
}

#[test]
fn stall_fires_once_after_debounce() {
    let s = snap(vec![run("r1", vec![node(NodeWaiting::None, 30)])]);
    let mut st = WatcherState::default();
    let i = Inputs::default();
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0).is_empty());
    let lines = go(Builtin::Stall, &s, &mut st, &i, T0 + 61_000);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key, "stall:ship:build");
    assert_eq!(lines[0].to, To::Healer);
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0 + 200_000).is_empty());
    // the condition stops, then returns: debounced again
    let quiet = snap(vec![run("r1", vec![node(NodeWaiting::None, 0)])]);
    assert!(go(Builtin::Stall, &quiet, &mut st, &i, T0 + 300_000).is_empty());
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0 + 400_000).is_empty());
}

#[test]
fn a_held_stall_fires_again_after_the_repeat_window() {
    let s = snap(vec![run("r1", vec![node(NodeWaiting::None, 30)])]);
    let mut st = WatcherState::default();
    let i = Inputs::default();
    let t = th();
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0).is_empty());
    let first = go(Builtin::Stall, &s, &mut st, &i, T0 + 61_000);
    assert_eq!(first.len(), 1);
    let a = finalize(first, &mut st, &t, T0 + 61_000);
    assert!(!a[0].again);
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0 + 29 * MIN).is_empty());
    let again = go(Builtin::Stall, &s, &mut st, &i, T0 + 61_000 + 30 * MIN);
    assert_eq!(again.len(), 1);
    let b = finalize(again, &mut st, &t, T0 + 61_000 + 30 * MIN);
    assert!(!b[0].again);
    assert_eq!(b[0].seq, 2);
}

#[test]
fn a_held_low_disk_repeats_but_a_dip_after_it_does_not() {
    let s = disk_snap();
    let mut st = WatcherState::default();
    go(Builtin::LowDisk, &s, &mut st, &free(500), T0);
    assert_eq!(
        go(Builtin::LowDisk, &s, &mut st, &free(500), T0 + 61_000).len(),
        1
    );
    assert!(go(Builtin::LowDisk, &s, &mut st, &free(500), T0 + 10 * MIN).is_empty());
    assert_eq!(
        go(
            Builtin::LowDisk,
            &s,
            &mut st,
            &free(500),
            T0 + 61_000 + 30 * MIN
        )
        .len(),
        1
    );
}

#[test]
fn waiting_nodes_never_stall() {
    for w in [
        NodeWaiting::Pool,
        NodeWaiting::Wait,
        NodeWaiting::Gate,
        NodeWaiting::Environment,
        NodeWaiting::Check,
        NodeWaiting::Parked,
        NodeWaiting::Prerequisite,
    ] {
        let s = snap(vec![run("r1", vec![node(w, 90)])]);
        let mut st = WatcherState::default();
        go(Builtin::Stall, &s, &mut st, &Inputs::default(), T0);
        assert!(
            go(
                Builtin::Stall,
                &s,
                &mut st,
                &Inputs::default(),
                T0 + 120_000
            )
            .is_empty(),
            "{w:?}"
        );
    }
}

#[test]
fn prerequisite_is_never_a_halt_and_failure_is() {
    let mut parked = run("r1", vec![node(NodeWaiting::Prerequisite, 1)]);
    parked.lifecycle = Lifecycle::Halted;
    parked.attention = Attention::Prerequisite;
    let mut cannot = run("r2", vec![node(NodeWaiting::Prerequisite, 1)]);
    cannot.lifecycle = Lifecycle::Failed;
    let mut failed = run("r3", vec![]);
    failed.lifecycle = Lifecycle::Failed;
    failed.failure = Some(Failure {
        class: "test".into(),
        reason: "tests failed".into(),
        key: "test:crate_42:/tmp/x/y".into(),
    });
    let s = snap(vec![parked, cannot, failed]);
    let mut st = WatcherState::default();
    let lines = go(Builtin::Halt, &s, &mut st, &Inputs::default(), T0);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key, "test:crate_#:<path>");
    assert_eq!(lines[0].target, Target::Run("r3".into()));
    assert!(go(Builtin::Halt, &s, &mut st, &Inputs::default(), T0 + 1000).is_empty());
}

#[test]
fn dead_process_cases() {
    let mut gone = node(NodeWaiting::None, 0);
    gone.process_gone = true;
    let mut s = snap(vec![run("r1", vec![gone])]);
    let i = Inputs::default();
    let mut st = WatcherState::default();
    go(Builtin::DeadProcess, &s, &mut st, &i, T0);
    let lines = go(Builtin::DeadProcess, &s, &mut st, &i, T0 + 61_000);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key, "dead:run:ship:build");
    assert_eq!(lines[0].to, To::Person);

    let mut stop = s.clone();
    stop.stop_requested = true;
    let mut st = WatcherState::default();
    go(Builtin::DeadProcess, &stop, &mut st, &i, T0);
    assert!(go(Builtin::DeadProcess, &stop, &mut st, &i, T0 + 61_000).is_empty());

    s.lanes.push(Lane {
        id: "lane1".into(),
        state: LaneState::Stopped,
        ..Lane::default()
    });
    let mut st = WatcherState::default();
    go(Builtin::DeadProcess, &s, &mut st, &i, T0);
    assert!(go(Builtin::DeadProcess, &s, &mut st, &i, T0 + 61_000).is_empty());
}

#[test]
fn writer_gone_and_handover() {
    let mut s = snap(vec![]);
    s.writer.gone = true;
    let i = Inputs::default();
    let mut st = WatcherState::default();
    go(Builtin::DeadProcess, &s, &mut st, &i, T0);
    assert_eq!(
        go(Builtin::DeadProcess, &s, &mut st, &i, T0 + 61_000)[0].key,
        "dead:writer"
    );
    s.handover = Some(Handover {
        to_pid: 9,
        to_alive: true,
        since: Some(T0),
    });
    let mut st = WatcherState::default();
    go(Builtin::DeadProcess, &s, &mut st, &i, T0);
    assert!(go(Builtin::DeadProcess, &s, &mut st, &i, T0 + 61_000).is_empty());
    // past the handover timeout the writer counts as dead again
    let late = T0 + 200_000;
    go(Builtin::DeadProcess, &s, &mut st, &i, late);
    assert_eq!(
        go(Builtin::DeadProcess, &s, &mut st, &i, late + 61_000).len(),
        1
    );
}

fn disk_snap() -> Snapshot {
    Snapshot {
        locations: vec![Location {
            name: "work".into(),
            path: String::new(),
            floor: Some(1000),
        }],
        ..Snapshot::default()
    }
}

fn free(n: u64) -> Inputs {
    Inputs {
        free_bytes: BTreeMap::from([("work".to_string(), (n, 100_000))]),
        ..Inputs::default()
    }
}

#[test]
fn low_disk_rearms_only_above_margin() {
    let s = disk_snap();
    let mut st = WatcherState::default();
    go(Builtin::LowDisk, &s, &mut st, &free(500), T0);
    let lines = go(Builtin::LowDisk, &s, &mut st, &free(500), T0 + 61_000);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key, "disk:work");
    assert_eq!(lines[0].to, To::Environment);
    // above the floor but under floor + 1 percent of capacity: quiet, and a dip does not alert
    assert!(go(Builtin::LowDisk, &s, &mut st, &free(1100), T0 + 120_000).is_empty());
    go(Builtin::LowDisk, &s, &mut st, &free(900), T0 + 200_000);
    assert!(go(Builtin::LowDisk, &s, &mut st, &free(900), T0 + 300_000).is_empty());
    // re-armed at 2000
    assert!(go(Builtin::LowDisk, &s, &mut st, &free(2100), T0 + 400_000).is_empty());
    go(Builtin::LowDisk, &s, &mut st, &free(500), T0 + 500_000);
    assert_eq!(
        go(Builtin::LowDisk, &s, &mut st, &free(500), T0 + 600_000).len(),
        1
    );
}

#[test]
fn missing_drive_uses_mount_inputs() {
    let s = Snapshot {
        drives: vec![
            Drive {
                name: "a".into(),
                mount: String::new(),
            },
            Drive {
                name: "b".into(),
                mount: String::new(),
            },
            Drive {
                name: "c".into(),
                mount: String::new(),
            },
        ],
        ..Snapshot::default()
    };
    let i = Inputs {
        mounts_present: BTreeMap::from([("a".to_string(), false), ("b".to_string(), true)]),
        ..Inputs::default()
    };
    let mut st = WatcherState::default();
    go(Builtin::MissingDrive, &s, &mut st, &i, T0);
    let lines = go(Builtin::MissingDrive, &s, &mut st, &i, T0 + 61_000);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].key, "drive:a");
}

#[test]
fn waiting_too_long() {
    let s = Snapshot {
        waits: vec![
            Wait {
                run: "r1".into(),
                reason: "environment".into(),
                since: T0 - 5 * 3_600_000,
                long: false,
            },
            Wait {
                run: "r2".into(),
                reason: "prerequisite".into(),
                since: T0 - 9 * 3_600_000,
                long: true,
            },
            Wait {
                run: "r3".into(),
                reason: "environment".into(),
                since: T0 - 3_600_000,
                long: false,
            },
        ],
        checks_waiting: vec![CheckWaiting {
            task: "t1".into(),
            check: "c".into(),
            pool: "p".into(),
            since: T0 - 6 * 3_600_000,
        }],
        ..Snapshot::default()
    };
    let lines = go(
        Builtin::WaitingTooLong,
        &s,
        &mut WatcherState::default(),
        &Inputs::default(),
        T0,
    );
    let keys: Vec<_> = lines.iter().map(|l| l.key.as_str()).collect();
    assert_eq!(keys, ["waiting:environment:r1", "waiting:check:t1"]);
}

#[test]
fn heartbeat_and_queue() {
    let mut s = snap(vec![]);
    s.lanes.push(Lane {
        id: "l".into(),
        state: LaneState::Running,
        ..Lane::default()
    });
    s.last_job = Some("ship".into());
    s.queues_exhausted.push(QueueExhausted {
        queue: "q".into(),
        item: "i".into(),
        at: T0,
    });
    let mut st = WatcherState::default();
    let i = Inputs::default();
    let beat = go(Builtin::Heartbeat, &s, &mut st, &i, T0);
    assert_eq!(beat.len(), 1);
    assert_eq!(beat[0].kind, Severity::Report);
    assert!(beat[0].text.contains("1 lanes live") && beat[0].text.contains("ship"));
    assert!(go(Builtin::Heartbeat, &s, &mut st, &i, T0 + 59 * MIN).is_empty());
    assert_eq!(
        go(Builtin::Heartbeat, &s, &mut st, &i, T0 + 60 * MIN).len(),
        1
    );
    assert_eq!(go(Builtin::QueueExhausted, &s, &mut st, &i, T0).len(), 1);
    assert!(go(Builtin::QueueExhausted, &s, &mut st, &i, T0 + 1).is_empty());
}

fn line(key: &str) -> Line {
    Line {
        watcher: "w".into(),
        kind: Severity::Alert,
        key: key.into(),
        target: Target::Project,
        severity: Severity::Alert,
        to: To::Person,
        text: "t".into(),
        at: T0,
        late: false,
    }
}

#[test]
fn repeats_are_again_inside_the_window() {
    let mut st = WatcherState::default();
    let t = th();
    let a = finalize(vec![line("k")], &mut st, &t, T0);
    let b = finalize(vec![line("k")], &mut st, &t, T0 + 29 * MIN);
    let c = finalize(vec![line("k")], &mut st, &t, T0 + 31 * MIN);
    assert_eq!((a[0].again, b[0].again, c[0].again), (false, true, false));
    assert_eq!((a[0].seq, b[0].seq, c[0].seq), (1, 2, 3));
}

#[test]
fn halt_catch_up_after_gap() {
    let mut st = WatcherState::default();
    let i = Inputs::default();
    go(Builtin::Halt, &snap(vec![]), &mut st, &i, T0);
    let mut failed = run("r1", vec![]);
    failed.lifecycle = Lifecycle::Failed;
    failed.failed_at = Some(T0 + 10_000);
    failed.failure = Some(Failure {
        key: "x:1".into(),
        ..Failure::default()
    });
    let lines = go(
        Builtin::Halt,
        &snap(vec![failed]),
        &mut st,
        &i,
        T0 + 10 * MIN,
    );
    assert_eq!(lines.len(), 1);
    assert!(lines[0].late);
    assert_eq!(lines[0].at, T0 + 10_000);
}

#[test]
fn host_exit_rules() {
    let old = Snapshot {
        at: T0,
        live: false,
        ..Snapshot::default()
    };
    let d = |s: Option<&Snapshot>, alive, now| decide(s, alive, now, 10, 120);
    assert_eq!(d(Some(&old), true, T0 + 11 * MIN), Decision::Exit);
    assert_eq!(d(Some(&old), true, T0 + 5 * MIN), Decision::Stay);
    assert_eq!(d(Some(&old), false, T0 + 5 * MIN), Decision::Exit);
    let live = Snapshot {
        live: true,
        ..old.clone()
    };
    assert_eq!(d(Some(&live), false, T0 + 99 * MIN), Decision::Stay);
    assert_eq!(d(None, false, T0), Decision::Stay);
    let hand = Snapshot {
        handover: Some(Handover {
            to_pid: 3,
            to_alive: true,
            since: None,
        }),
        ..old.clone()
    };
    assert_eq!(d(Some(&hand), false, T0 + 60_000), Decision::Stay);
    assert_eq!(d(Some(&hand), false, T0 + 121_000), Decision::Exit);
    // the timeout counts from the handover's own start when it has one
    let begun = Snapshot {
        handover: Some(Handover {
            to_pid: 3,
            to_alive: true,
            since: Some(T0 + 100_000),
        }),
        ..old
    };
    assert_eq!(d(Some(&begun), false, T0 + 200_000), Decision::Stay);
    assert_eq!(d(Some(&begun), false, T0 + 221_000), Decision::Exit);
}

#[test]
fn debounce_observe_and_clear() {
    let mut s = Default::default();
    assert_eq!(
        debounce::observe(&mut s, "k", T0, 1000, 60_000),
        Observation::Hold
    );
    assert_eq!(
        debounce::observe(&mut s, "k", T0 + 999, 1000, 60_000),
        Observation::Hold
    );
    assert_eq!(
        debounce::observe(&mut s, "k", T0 + 1000, 1000, 60_000),
        Observation::Fire
    );
    assert_eq!(
        debounce::observe(&mut s, "k", T0 + 5000, 1000, 60_000),
        Observation::Hold
    );
    debounce::clear(&mut s, "k");
    assert_eq!(
        debounce::observe(&mut s, "k", T0 + 6000, 1000, 60_000),
        Observation::Hold
    );
}

fn errs(text: &str) -> Vec<DeclarationError> {
    match parse("w/x.toml", text) {
        Ok(d) => d.validate(),
        Err(e) => e,
    }
}

fn only(text: &str) -> DeclarationError {
    let mut e = errs(text);
    assert_eq!(e.len(), 1, "{e:?}");
    e.remove(0)
}

#[test]
fn declaration_errors_carry_file_and_line() {
    let e = only("use = \"stall\"\nbogus = 1\n");
    assert_eq!((e.file.as_str(), e.line), ("w/x.toml", 2));
    assert!(matches!(e.kind, ErrorKind::UnknownKey(_)));
    let e = only("use = \"stall\"\n[thresholds]\nminutes = 3\nmystery = 4\n");
    assert_eq!(e.line, 4);
    let e = only("use = \"stall\"\nprogram = \"watchers/a.sh\"\n");
    assert_eq!((e.kind, e.line), (ErrorKind::UseXorProgram, 2));
    let e = only("enabled = true\n");
    assert_eq!(e.kind, ErrorKind::UseXorProgram);
    let e = only("enabled = true\nuse = \"nope\"\n");
    assert_eq!(
        (e.line, e.kind),
        (2, ErrorKind::UnknownBuiltin("nope".into()))
    );
    for path in ["../evil.sh", "/etc/x.sh", "other/a.sh", "watchers/../a.sh"] {
        let e = only(&format!("program = \"{path}\"\n"));
        assert!(
            matches!(e.kind, ErrorKind::ProgramOutsideWatchers(_)),
            "{path}"
        );
    }
    let e = only("use = \"stall\"\n\n[thresholds]\nhours = 3\n");
    assert_eq!(e.line, 4);
    assert!(matches!(e.kind, ErrorKind::UnknownThreshold { .. }));
    let e = only("use = \"low-disk\"\nto = \"healer\"\n");
    assert_eq!(
        (e.line, e.kind),
        (
            2,
            ErrorKind::HealerOnNonRun {
                builtin: "low-disk".into()
            }
        )
    );
    let e = only("use = \"stall\"\n\n[bogus]\nx = 1\n");
    assert_eq!(e.line, 3);
    let e = only("use = \"stall\"\nenabled = true\n\n[only]\nmystery = 1\n");
    assert_eq!(e.line, 5);
    let e = errs("use = \n");
    assert!(matches!(e[0].kind, ErrorKind::Syntax(_)) && e[0].line == 1);
}

#[test]
fn valid_declarations() {
    let d = parse("a.toml", "use = \"stall\"\nwatches = \"run\"\nseverity = \"alert\"\nto = \"healer\"\ninterval_seconds = 15\nonly = { workflows = [\"ship\"], lanes = [] }\n[thresholds]\nminutes = 5\n").unwrap();
    assert!(d.validate().is_empty());
    assert!(
        d.enabled
            && d.filter().applies_to_run("ship", "l")
            && !d.filter().applies_to_run("other", "l")
    );
    assert_eq!(d.builtin(), Some(Builtin::Stall));
    assert_eq!(th().for_declaration(&d).stall_minutes, 5);
    assert!(
        errs("program = \"watchers/check.sh\"\nwatches = \"run\"\nto = \"healer\"\n").is_empty()
    );
    assert_eq!(
        errs("program = \"watchers/check.sh\"\nwatches = \"project\"\nto = \"healer\"\n").len(),
        1
    );
}

#[test]
fn filtered_snapshot_drops_runs() {
    let s = snap(vec![run("r1", vec![])]);
    let f = Filter {
        workflows: vec!["other".into()],
        lanes: vec![],
    };
    assert!(filtered(&s, &f).runs.is_empty());
}

#[test]
fn shipped_assets_parse_and_validate() {
    let assets: [(&str, &str); 11] = [
        (
            "stall",
            include_str!("../../bongos_supervision/assets/watchers/stall.toml"),
        ),
        (
            "dead-process",
            include_str!("../../bongos_supervision/assets/watchers/dead-process.toml"),
        ),
        (
            "halt",
            include_str!("../../bongos_supervision/assets/watchers/halt.toml"),
        ),
        (
            "low-disk",
            include_str!("../../bongos_supervision/assets/watchers/low-disk.toml"),
        ),
        (
            "missing-drive",
            include_str!("../../bongos_supervision/assets/watchers/missing-drive.toml"),
        ),
        (
            "heartbeat",
            include_str!("../../bongos_supervision/assets/watchers/heartbeat.toml"),
        ),
        (
            "queue-exhausted",
            include_str!("../../bongos_supervision/assets/watchers/queue-exhausted.toml"),
        ),
        (
            "waiting-too-long",
            include_str!("../../bongos_supervision/assets/watchers/waiting-too-long.toml"),
        ),
        (
            "stuck-holder",
            include_str!("../../bongos_supervision/assets/watchers/stuck-holder.toml"),
        ),
        (
            "overrun",
            include_str!("../../bongos_supervision/assets/watchers/overrun.toml"),
        ),
        (
            "starved",
            include_str!("../../bongos_supervision/assets/watchers/starved.toml"),
        ),
    ];
    for (name, text) in assets {
        let d = parse(name, text).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(d.validate().is_empty(), "{name}");
        assert_eq!(d.use_builtin.as_deref(), Some(name));
        for bad in ["/home", "/run", "/mnt"] {
            assert!(!text.contains(bad), "{name} contains {bad}");
        }
    }
    assert_eq!(BUILTINS.len(), 11);
}

#[test]
fn serde_round_trips_and_schema_checks() {
    let mut s = snap(vec![run("r1", vec![node(NodeWaiting::Pool, 1)])]);
    s.handover = Some(Handover {
        to_pid: 4,
        to_alive: true,
        since: None,
    });
    assert_eq!(Snapshot::from_json(&s.to_json()).unwrap(), s);
    let with_extra = s.to_json().replacen('{', "{\"future\":1,", 1);
    assert_eq!(Snapshot::from_json(&with_extra).unwrap(), s);
    assert!(
        Snapshot::from_json(&s.to_json().replace("watch-snapshot 1", "watch-snapshot 2")).is_err()
    );

    let mut st = WatcherState::default();
    let a = finalize(vec![line("k")], &mut st, &th(), T0).remove(0);
    assert_eq!(a.schema, ALERT_SCHEMA);
    let json = a.to_json();
    assert!(!json.contains('\n'));
    assert_eq!(AlertLine::from_json(&json).unwrap(), a);
    assert!(AlertLine::from_json(&json.replace("watch-alert 1", "watch-alert 9")).is_err());
    let st2: WatcherState = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
    assert_eq!(st, st2);
}

#[test]
fn key_normalization() {
    assert_eq!(
        normalize_key("test:crate_42 failed at 17"),
        "test:crate_# failed at #"
    );
    assert_eq!(normalize_key("fail:/home/a/b.rs:12"), "fail:<path>:#");
    assert_eq!(normalize_key("a:1"), normalize_key("a:99"));
    assert_eq!(normalize_key("x /tmp/run-3/out y"), "x <path> y");
}

fn named(node_key: &str) -> Node {
    Node {
        key: node_key.into(),
        ..node(NodeWaiting::None, 30)
    }
}

#[test]
fn two_stalled_nodes_in_one_run_raise_two_stalls() {
    let s = snap(vec![run("r1", vec![named("step1"), named("step2")])]);
    let mut st = WatcherState::default();
    let i = Inputs::default();
    go(Builtin::Stall, &s, &mut st, &i, T0);
    let lines = go(Builtin::Stall, &s, &mut st, &i, T0 + 61_000);
    let keys: Vec<_> = lines.iter().map(|l| l.key.as_str()).collect();
    assert_eq!(keys, ["stall:ship:step1", "stall:ship:step2"]);
}

#[test]
fn a_stalled_node_in_a_run_parked_on_a_prerequisite_raises_no_stall() {
    let mut r = run("r1", vec![node(NodeWaiting::None, 90)]);
    r.attention = Attention::Prerequisite;
    let s = snap(vec![r]);
    let mut st = WatcherState::default();
    let i = Inputs::default();
    go(Builtin::Stall, &s, &mut st, &i, T0);
    assert!(go(Builtin::Stall, &s, &mut st, &i, T0 + 61_000).is_empty());
}

#[test]
fn two_dead_lanes_raise_two_alerts_that_are_not_again() {
    let mut s = snap(vec![]);
    for id in ["lane1", "lane2"] {
        s.lanes.push(Lane {
            id: id.into(),
            host_gone: true,
            recorded_live: true,
            ..Lane::default()
        });
    }
    let mut st = WatcherState::default();
    let i = Inputs::default();
    go(Builtin::DeadProcess, &s, &mut st, &i, T0);
    let lines = go(Builtin::DeadProcess, &s, &mut st, &i, T0 + 61_000);
    assert_eq!(lines.len(), 2);
    let alerts = finalize(lines, &mut st, &th(), T0 + 61_000);
    assert!(alerts.iter().all(|a| !a.again));
}

#[test]
fn two_runs_waiting_too_long_both_alert_without_again() {
    let wait = |run: &str| Wait {
        run: run.into(),
        reason: "environment".into(),
        since: T0 - 5 * 3_600_000,
        long: false,
    };
    let s = Snapshot {
        waits: vec![wait("r1"), wait("r2")],
        ..Snapshot::default()
    };
    let mut st = WatcherState::default();
    let lines = go(Builtin::WaitingTooLong, &s, &mut st, &Inputs::default(), T0);
    assert_eq!(lines.len(), 2);
    let alerts = finalize(lines, &mut st, &th(), T0);
    assert!(alerts.iter().all(|a| !a.again));
}

#[test]
fn an_old_snapshot_without_arrivals_or_cycles_parses_with_both_empty() {
    let old = r#"{"schema":"watch-snapshot 1","at":5,"live":true}"#;
    let snapshot = Snapshot::from_json(old).unwrap();
    assert_eq!(snapshot.at, 5);
    assert!(snapshot.arrivals.is_empty());
    assert!(snapshot.cycles.is_empty());
}
