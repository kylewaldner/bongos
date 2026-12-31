//! The watcher host driven over a snapshot file each test writes, with injected declarations,
//! probes, scripts, desktop and clock.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_supervision_model::alert::AlertLine;
use bongos_supervision_model::pass::{self, Inputs, Thresholds};
use bongos_supervision_model::snapshot::{
    Failure, Lifecycle, QueueExhausted, Run, Snapshot, Timestamp, Writer,
};
use bongos_supervision_model::watchers::{Builtin, To};
use bongos_workflow::runner_program::{Interpreter, ProgramRunner};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::watch::watcher_folder::{self, SHIPPED_DECLARATIONS};
use crate::watch::watcher_host::{
    DefinitionReader, HostConfig, HostPaths, Probe, Seams, StartError, WatcherHost,
};
use crate::watch::watcher_scripts::{ProgramScripts, ScriptJob, ScriptRunner};

/// A fixed point in time; the host never reads a clock of its own.
const T0: Timestamp = 1_800_000_000_000;
const MINUTE: Timestamp = 60_000;

type Files = Rc<RefCell<BTreeMap<String, String>>>;
type Notices = Rc<RefCell<Vec<(String, String)>>>;

struct FakeReader(Files);

impl DefinitionReader for FakeReader {
    fn watcher_files(&mut self) -> Result<BTreeMap<String, String>, String> {
        Ok(self.0.borrow().clone())
    }
}

struct FakeProbe(Rc<Cell<bool>>);

impl Probe for FakeProbe {
    fn writer_alive(&self, _writer: &Writer) -> bool {
        self.0.get()
    }

    fn inputs(&self, _snapshot: &Snapshot) -> Inputs {
        Inputs::default()
    }
}

type Respond = Box<dyn FnMut(&ScriptJob) -> Result<Value, String>>;

struct FakeScripts(Respond);

impl ScriptRunner for FakeScripts {
    fn run(&mut self, job: &ScriptJob) -> Result<Value, String> {
        (self.0)(job)
    }
}

struct Fixture {
    dir: TempDir,
    paths: HostPaths,
    files: Files,
    notices: Notices,
    writer_alive: Rc<Cell<bool>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let paths = HostPaths::new(&dir.path().join("state"));
        Self {
            dir,
            paths,
            files: Files::default(),
            notices: Notices::default(),
            writer_alive: Rc::new(Cell::new(true)),
        }
    }

    fn config() -> HostConfig {
        HostConfig {
            thresholds: Thresholds::default(),
            script_timeout: Duration::from_secs(20),
            pid: 4242,
            start_time: 7,
            bongos_version: "0.0.0-test".to_string(),
        }
    }

    fn seams(&self, scripts: Box<dyn ScriptRunner>) -> Seams {
        let notices = self.notices.clone();
        Seams {
            reader: Box::new(FakeReader(self.files.clone())),
            probe: Box::new(FakeProbe(self.writer_alive.clone())),
            scripts,
            notify: Box::new(move |title, body| {
                notices
                    .borrow_mut()
                    .push((title.to_string(), body.to_string()))
            }),
        }
    }

    fn start_with(&self, scripts: Box<dyn ScriptRunner>) -> Result<WatcherHost, StartError> {
        WatcherHost::start(self.paths.clone(), Self::config(), self.seams(scripts))
    }

    fn start(&self) -> WatcherHost {
        self.start_with(no_scripts()).expect("the host starts")
    }

    fn write_snapshot(&self, snapshot: &Snapshot) {
        std::fs::create_dir_all(&self.paths.dir).expect("the watchers directory");
        std::fs::write(self.paths.snapshot(), snapshot.to_json()).expect("the snapshot");
    }

    fn alerts(&self) -> Vec<AlertLine> {
        std::fs::read_to_string(self.paths.alerts())
            .unwrap_or_default()
            .lines()
            .map(|line| AlertLine::from_json(line).expect("an alert line"))
            .collect()
    }

    fn declare(&self, path: &str, text: &str) {
        self.files
            .borrow_mut()
            .insert(path.to_string(), text.to_string());
    }
}

fn no_scripts() -> Box<dyn ScriptRunner> {
    Box::new(FakeScripts(Box::new(|_| {
        Err("no script runs in this test".to_string())
    })))
}

fn snapshot(at: Timestamp) -> Snapshot {
    Snapshot {
        at,
        writer: Writer {
            pid: 100,
            start_time: 5,
            mode: "window".to_string(),
            gone: false,
        },
        live: true,
        ..Snapshot::default()
    }
}

fn halted_run(at: Timestamp) -> Snapshot {
    let mut snapshot = snapshot(at);
    snapshot.runs.push(Run {
        id: "run-1".to_string(),
        workflow: "build".to_string(),
        lane: "lane-1".to_string(),
        lifecycle: Lifecycle::Halted,
        failure: Some(Failure {
            class: "task".to_string(),
            reason: "the tests failed".to_string(),
            key: "task:tests-failed:test".to_string(),
        }),
        ..Run::default()
    });
    snapshot
}

fn shipped_names() -> Vec<String> {
    SHIPPED_DECLARATIONS
        .iter()
        .filter_map(|file| watcher_folder::declaration_name(file.path))
        .map(str::to_string)
        .collect()
}

fn script_declaration(name: &str) -> String {
    format!(
        "program = \"watchers/scripts/{name}.py\"\nwatches = \"project\"\nseverity = \"alert\"\nto = \"person\"\n"
    )
}

#[test]
fn a_crash_between_a_line_and_its_state_repeats_the_line_as_again() {
    let fixture = Fixture::new();
    fixture.write_snapshot(&halted_run(T0));
    let crashing = fixture
        .start()
        .with_fault(Box::new(|watcher| watcher == "halt"));
    let mut crashing = crashing;
    let error = crashing.pass(T0).expect_err("the fault stops the pass");
    assert_eq!(
        error,
        crate::watch::watcher_host::PassError::Fault("halt".into())
    );
    let before: Vec<AlertLine> = fixture
        .alerts()
        .into_iter()
        .filter(|line| line.watcher == "halt")
        .collect();
    assert_eq!(before.len(), 1, "the line is durable before the crash");
    assert!(!before[0].again);
    assert!(
        !fixture.paths.state("halt").exists(),
        "the crash came before the state was saved"
    );
    drop(crashing);

    let mut restarted = fixture.start();
    let report = restarted.pass(T0 + MINUTE).expect("a pass");
    let halts: Vec<AlertLine> = fixture
        .alerts()
        .into_iter()
        .filter(|line| line.watcher == "halt")
        .collect();
    assert_eq!(halts.len(), 2, "no line is lost and the repeat is appended");
    assert_eq!(halts[0].key, halts[1].key);
    assert!(halts[1].again, "the repeated line is marked again");
    assert!(halts[1].seq > halts[0].seq, "seq continues from the log");
    assert!(
        report
            .lines
            .iter()
            .any(|line| line.watcher == "halt" && line.again)
    );
    assert!(fixture.paths.state("halt").exists());
}

fn refusing_runner() -> ProgramScripts {
    let runner = ProgramRunner::new(
        Interpreter {
            program: "python3".into(),
            version: (3, 8),
        },
        BTreeMap::new(),
    )
    .with_sandbox_probe(Arc::new(|_, _| {
        Err("no OS sandbox in this test".to_string())
    }));
    ProgramScripts::with_runner(Ok(runner))
}

const SCRIPTS: [(&str, &str); 3] = [
    (
        "writes",
        "import os\nopen(os.path.join(os.environ['HOME'], 'written-by-watcher'), 'w').write('x')\n",
    ),
    (
        "kills",
        "import subprocess\nsubprocess.run(['kill', '-0', '1'])\n",
    ),
    (
        "connects",
        "import socket\nsocket.create_connection(('127.0.0.1', 9))\n",
    ),
];

#[test]
fn a_script_that_writes_kills_or_connects_is_refused_with_no_sandbox() {
    let fixture = Fixture::new();
    // The confinement records its roots in this process's registry; this test's is its own.
    util::job_roots::init(&fixture.dir.path().join("roots.json")).expect("the registry");
    for (name, text) in SCRIPTS {
        fixture.declare(&format!("watchers/{name}.toml"), &script_declaration(name));
        fixture.declare(&format!("watchers/scripts/{name}.py"), text);
    }
    fixture.write_snapshot(&snapshot(T0));
    let mut host = fixture
        .start_with(Box::new(refusing_runner()))
        .expect("the host starts");
    let report = host.pass(T0).expect("a pass");
    for (name, _) in SCRIPTS {
        let failed: Vec<&AlertLine> = report
            .lines
            .iter()
            .filter(|line| line.key == format!("watcher:{name}"))
            .collect();
        assert_eq!(failed.len(), 1, "one alert for {name}");
        assert_eq!(failed[0].to, To::Person);
        assert!(
            failed[0]
                .text
                .starts_with(&format!("watcher {name} failed: refused: no OS sandbox")),
            "{}",
            failed[0].text
        );
        assert!(
            !fixture.paths.state(name).exists(),
            "the state is unchanged"
        );
        assert!(
            !fixture.paths.scratch(name).exists(),
            "the private scratch is deleted"
        );
    }
    assert!(
        report.ran.contains(&"heartbeat".to_string()),
        "built-ins keep running"
    );
}

#[test]
fn a_script_the_sandbox_stops_raises_watcher_failed() {
    let fixture = Fixture::new();
    for (name, text) in SCRIPTS {
        fixture.declare(&format!("watchers/{name}.toml"), &script_declaration(name));
        fixture.declare(&format!("watchers/scripts/{name}.py"), text);
    }
    fixture.write_snapshot(&snapshot(T0));
    // A sandbox refuses what the script tries; the runner fails the try with the denial.
    let sandbox = FakeScripts(Box::new(|job: &ScriptJob| {
        let denied = if job.script.contains("open(") {
            "write outside the writable roots refused"
        } else if job.script.contains("subprocess") {
            "command 'kill' is not allowed"
        } else {
            "network connection to 127.0.0.1:9 is not allowed"
        };
        Err(denied.to_string())
    }));
    let mut host = fixture
        .start_with(Box::new(sandbox))
        .expect("the host starts");
    let report = host.pass(T0).expect("a pass");
    for (name, _) in SCRIPTS {
        let failed: Vec<&AlertLine> = report
            .lines
            .iter()
            .filter(|line| line.key == format!("watcher:{name}"))
            .collect();
        assert_eq!(failed.len(), 1);
        assert!(
            failed[0]
                .text
                .starts_with(&format!("watcher {name} failed: "))
        );
    }
}

#[test]
fn a_landed_stop_takes_effect_at_the_next_pass() {
    let fixture = Fixture::new();
    fixture.write_snapshot(&snapshot(T0));
    let mut host = fixture.start();
    let first = host.pass(T0).expect("a pass");
    assert!(first.ran.contains(&"stall".to_string()));
    fixture.declare("watchers/stall.toml", "enabled = false\n");
    let second = host.pass(T0 + MINUTE).expect("a pass");
    assert!(
        !second.ran.contains(&"stall".to_string()),
        "the stopped watcher no longer runs"
    );
    assert!(second.ran.contains(&"halt".to_string()));
}

#[test]
fn a_second_host_on_the_same_lock_does_not_start() {
    let fixture = Fixture::new();
    let first = fixture.start();
    assert!(matches!(
        fixture.start_with(no_scripts()),
        Err(StartError::Held)
    ));
    drop(first);
    fixture
        .start_with(no_scripts())
        .expect("the lock is released with the first host");
}

#[test]
fn first_use_runs_every_shipped_declaration() {
    let fixture = Fixture::new();
    fixture.write_snapshot(&snapshot(T0));
    let mut host = fixture.start();
    let report = host.pass(T0).expect("a pass");
    let mut ran = report.ran;
    ran.sort();
    let mut shipped = shipped_names();
    shipped.sort();
    assert_eq!(shipped.len(), 11);
    assert_eq!(ran, shipped);
    let record: crate::watch::watcher_host::HostRecord = serde_json::from_str(
        &std::fs::read_to_string(fixture.paths.host_json()).expect("host.json"),
    )
    .expect("host.json parses");
    assert_eq!(record.pid, 4242);
    assert_eq!(record.last_pass, Some(T0));
}

#[test]
fn the_shipped_layer_holds_every_shipped_declaration() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let layer = watcher_folder::shipped_layer_dir(dir.path(), "1.2.3");
    assert_eq!(watcher_folder::write_shipped_layer(&layer), Ok(11));
    for name in shipped_names() {
        let path = layer.join("watchers").join(format!("{name}.toml"));
        let text = std::fs::read_to_string(&path).expect("the shipped declaration");
        assert!(
            watcher_folder::validate_folder(
                std::path::Path::new(&format!("watchers/{name}.toml")),
                &text
            )
            .is_empty()
        );
    }
}

#[test]
fn the_folder_validator_names_file_and_line() {
    let problems = watcher_folder::validate_folder(
        std::path::Path::new("watchers/mine.toml"),
        "use = \"stall\"\nbogus = 1\n",
    );
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "watchers/mine.toml");
    assert!(
        problems[0].reason.starts_with("line 2:"),
        "{}",
        problems[0].reason
    );
    assert!(
        watcher_folder::validate_folder(
            std::path::Path::new("watchers/scripts/x.py"),
            "not toml at all ["
        )
        .is_empty()
    );
}

fn good_result(n: u64) -> Value {
    json!({
        "lines": [{ "kind": "alert", "key": "release:late", "target": "project", "text": "late" }],
        "state": { "n": n },
    })
}

#[test]
fn a_failing_timed_out_or_invalid_script_raises_one_alert_and_keeps_its_state() {
    let failures: [(&str, Result<Value, String>); 4] = [
        ("fails", Err("exit code 1: boom".to_string())),
        (
            "slow",
            Err("stopped at the time cap of 20 seconds".to_string()),
        ),
        (
            "invalid",
            Ok(
                json!({ "lines": [{ "kind": "loud", "key": "k", "target": "project", "text": "t" }], "state": {} }),
            ),
        ),
        (
            "extra",
            Ok(json!({ "lines": [], "state": {}, "more": true })),
        ),
    ];
    for (name, failure) in failures {
        let fixture = Fixture::new();
        fixture.declare(&format!("watchers/{name}.toml"), &script_declaration(name));
        fixture.declare(&format!("watchers/scripts/{name}.py"), "pass\n");
        fixture.write_snapshot(&snapshot(T0));
        let calls = Rc::new(Cell::new(0));
        let counted = calls.clone();
        let mut failure = Some(failure);
        let scripts = FakeScripts(Box::new(move |job: &ScriptJob| {
            assert_eq!(job.timeout, Duration::from_secs(20));
            assert!(job.input.get("snapshot").is_some());
            counted.set(counted.get() + 1);
            if counted.get() == 1 {
                Ok(good_result(1))
            } else {
                failure.take().expect("one failure")
            }
        }));
        let mut host = fixture
            .start_with(Box::new(scripts))
            .expect("the host starts");
        host.pass(T0).expect("the first pass");
        let saved = std::fs::read(fixture.paths.state(name)).expect("the saved state");
        let report = host.pass(T0 + MINUTE).expect("the second pass");
        let mine: Vec<&AlertLine> = report
            .lines
            .iter()
            .filter(|line| line.watcher == name)
            .collect();
        assert_eq!(mine.len(), 1, "exactly one alert for {name}: {mine:?}");
        assert_eq!(mine[0].key, format!("watcher:{name}"));
        assert!(
            mine[0]
                .text
                .starts_with(&format!("watcher {name} failed: "))
        );
        assert_eq!(
            std::fs::read(fixture.paths.state(name)).expect("the state"),
            saved,
            "the state of {name} is unchanged"
        );
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn a_good_script_result_becomes_lines_and_state() {
    let fixture = Fixture::new();
    fixture.declare("watchers/release.toml", &script_declaration("release"));
    fixture.declare("watchers/scripts/release.py", "pass\n");
    fixture.write_snapshot(&snapshot(T0));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let states = seen.clone();
    let scripts = FakeScripts(Box::new(move |job: &ScriptJob| {
        states.borrow_mut().push(job.input["state"].clone());
        Ok(good_result(states.borrow().len() as u64))
    }));
    let mut host = fixture
        .start_with(Box::new(scripts))
        .expect("the host starts");
    let first = host.pass(T0).expect("a pass");
    let line = first
        .lines
        .iter()
        .find(|line| line.watcher == "release")
        .expect("the script's line");
    assert_eq!(line.key, "release:late");
    assert_eq!(line.to, To::Person);
    host.pass(T0 + MINUTE).expect("a pass");
    assert_eq!(seen.borrow()[1], json!({ "n": 1 }), "the state comes back");
}

#[test]
fn a_panicking_builtin_is_skipped_with_an_alert() {
    let fixture = Fixture::new();
    fixture.write_snapshot(&snapshot(T0));
    let mut host = fixture.start().with_builtin_pass(Box::new(
        |builtin, snapshot, state, thresholds, inputs, now| {
            if builtin == Builtin::Heartbeat {
                panic!("heartbeat broke");
            }
            pass::pass(builtin, snapshot, state, thresholds, inputs, now)
        },
    ));
    let report = host.pass(T0).expect("a pass");
    let failed: Vec<&AlertLine> = report
        .lines
        .iter()
        .filter(|line| line.key == "watcher:heartbeat")
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        failed[0].text,
        "watcher heartbeat failed: it panicked: heartbeat broke"
    );
    assert!(!fixture.paths.state("heartbeat").exists());
    assert!(fixture.paths.state("halt").exists(), "the others ran");
}

#[test]
fn with_no_writer_live_each_person_alert_is_one_desktop_notice() {
    let fixture = Fixture::new();
    let mut quiet = snapshot(T0);
    quiet.live = false;
    quiet.queues_exhausted.push(QueueExhausted {
        queue: "nightly".to_string(),
        item: "item-3".to_string(),
        at: T0,
    });
    fixture.write_snapshot(&quiet);
    fixture.writer_alive.set(false);
    let mut host = fixture.start();
    host.pass(T0).expect("a pass");
    host.pass(T0 + MINUTE).expect("a pass");
    let notices = fixture.notices.borrow().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].1, "queue nightly ran out at item-3");

    let alive = Fixture::new();
    alive.write_snapshot(&quiet);
    let mut host = alive.start();
    host.pass(T0).expect("a pass");
    assert!(
        alive.notices.borrow().is_empty(),
        "a live writer's router delivers instead"
    );
}

#[test]
fn a_torn_last_line_is_cut_at_start_and_no_later_line_is_lost() {
    for existing in [true, false] {
        let fixture = Fixture::new();
        fixture.write_snapshot(&halted_run(T0));
        let mut first = fixture.start();
        if existing {
            first.pass(T0).expect("a pass");
        }
        drop(first);
        let mut text = std::fs::read_to_string(fixture.paths.alerts()).unwrap_or_default();
        let whole = text.lines().count();
        text.push_str("{\"seq\":99,\"watcher\":\"ha");
        std::fs::write(fixture.paths.alerts(), &text).expect("a torn log");

        let mut other = snapshot(T0);
        other.queues_exhausted.push(QueueExhausted {
            queue: "nightly".to_string(),
            item: "item-3".to_string(),
            at: T0,
        });
        fixture.write_snapshot(&other);
        let mut host = fixture.start();
        host.pass(T0 + 2 * MINUTE).expect("a pass");
        let alerts = fixture.alerts();
        assert!(alerts.len() > whole, "the new line is a line of its own");
        assert!(alerts.iter().all(|line| line.seq != 99));
        let last = alerts.last().expect("a line");
        assert!(last.seq > whole as u64);
    }
}

#[test]
fn a_line_the_host_notified_says_so_in_the_log() {
    let fixture = Fixture::new();
    let mut quiet = snapshot(T0);
    quiet.live = false;
    quiet.queues_exhausted.push(QueueExhausted {
        queue: "nightly".to_string(),
        item: "item-3".to_string(),
        at: T0,
    });
    fixture.write_snapshot(&quiet);
    fixture.writer_alive.set(false);
    fixture.start().pass(T0).expect("a pass");
    let lines = fixture.alerts();
    let notified: Vec<&AlertLine> = lines.iter().filter(|line| line.notified).collect();
    assert_eq!(notified.len(), 1, "{lines:?}");
    assert_eq!(notified[0].text, "queue nightly ran out at item-3");

    let alive = Fixture::new();
    alive.write_snapshot(&quiet);
    alive.start().pass(T0).expect("a pass");
    assert!(alive.alerts().iter().all(|line| !line.notified));
}

#[test]
fn the_routed_prefix_of_the_log_is_cut_once_a_day_keeping_the_last_routed_line() {
    const DAY: i64 = 86_400_000;
    let fixture = Fixture::new();
    let mut routed = snapshot(T0);
    let lines: Vec<AlertLine> = (1..=3)
        .map(|seq| AlertLine {
            schema: bongos_supervision_model::alert::ALERT_SCHEMA.to_string(),
            seq,
            at: T0,
            watcher: "stall".to_string(),
            kind: bongos_supervision_model::watchers::Severity::Alert,
            key: format!("k{seq}"),
            target: bongos_supervision_model::watchers::Target::Project,
            severity: bongos_supervision_model::watchers::Severity::Alert,
            to: To::Person,
            text: format!("line {seq}"),
            late: false,
            again: false,
            notified: false,
        })
        .collect();
    let text: String = lines
        .iter()
        .map(|line| format!("{}\n", line.to_json()))
        .collect();
    std::fs::create_dir_all(&fixture.paths.dir).unwrap();
    std::fs::write(fixture.paths.alerts(), &text).unwrap();
    // The router routed the first two lines.
    routed.alerts_offset = (lines[0].to_json().len() + lines[1].to_json().len() + 2) as u64;
    routed.alerts_seq = 2;
    fixture.write_snapshot(&routed);
    let mut host = fixture.start();
    host.pass(T0).expect("a pass");
    host.pass(T0 + DAY - 1).expect("a pass");
    assert_eq!(
        fixture
            .alerts()
            .iter()
            .filter(|line| line.watcher == "stall")
            .count(),
        3
    );
    host.pass(T0 + DAY).expect("a pass");
    let kept: Vec<u64> = fixture
        .alerts()
        .iter()
        .filter(|line| line.watcher == "stall")
        .map(|line| line.seq)
        .collect();
    assert_eq!(kept, vec![2, 3]);
}

fn stall_line(seq: u64) -> AlertLine {
    AlertLine {
        schema: bongos_supervision_model::alert::ALERT_SCHEMA.to_string(),
        seq,
        at: T0,
        watcher: "stall".to_string(),
        kind: bongos_supervision_model::watchers::Severity::Alert,
        key: format!("k{seq}"),
        target: bongos_supervision_model::watchers::Target::Project,
        severity: bongos_supervision_model::watchers::Severity::Alert,
        to: To::Person,
        text: format!("line {seq}"),
        late: false,
        again: false,
        notified: false,
    }
}

fn stall_seqs(fixture: &Fixture) -> Vec<u64> {
    fixture
        .alerts()
        .iter()
        .filter(|line| line.watcher == "stall")
        .map(|line| line.seq)
        .collect()
}

#[test]
fn a_stale_offset_after_an_earlier_cut_does_not_cut_unrouted_lines() {
    const DAY: i64 = 86_400_000;
    let fixture = Fixture::new();
    // The file as an earlier cut left it: line 3 kept, 4 and 5 not routed yet. The snapshot still
    // has the offset of line 3 in the old file (after lines 1 to 3), which now ends line 4.
    let lines: Vec<AlertLine> = (3..=5).map(stall_line).collect();
    let text: String = lines
        .iter()
        .map(|line| format!("{}\n", line.to_json()))
        .collect();
    std::fs::create_dir_all(&fixture.paths.dir).unwrap();
    std::fs::write(fixture.paths.alerts(), &text).unwrap();
    let mut stale = snapshot(T0);
    stale.alerts_offset = (lines[0].to_json().len() + lines[1].to_json().len() + 2) as u64;
    stale.alerts_seq = 3;
    fixture.write_snapshot(&stale);
    let mut host = fixture.start();
    host.pass(T0).expect("a pass");
    host.pass(T0 + DAY).expect("a pass");
    assert_eq!(stall_seqs(&fixture)[..3], [3, 4, 5]);
}

#[test]
fn the_log_is_not_cut_while_no_writer_is_alive() {
    const DAY: i64 = 86_400_000;
    let fixture = Fixture::new();
    let lines: Vec<AlertLine> = (1..=3).map(stall_line).collect();
    let text: String = lines
        .iter()
        .map(|line| format!("{}\n", line.to_json()))
        .collect();
    std::fs::create_dir_all(&fixture.paths.dir).unwrap();
    std::fs::write(fixture.paths.alerts(), &text).unwrap();
    let mut routed = snapshot(T0);
    routed.alerts_offset = (lines[0].to_json().len() + lines[1].to_json().len() + 2) as u64;
    routed.alerts_seq = 2;
    fixture.write_snapshot(&routed);
    fixture.writer_alive.set(false);
    let mut host = fixture.start();
    host.pass(T0).expect("a pass");
    host.pass(T0 + DAY).expect("a pass");
    assert_eq!(stall_seqs(&fixture)[..3], [1, 2, 3]);
}

#[test]
fn the_notice_is_sent_before_the_state_is_saved_and_not_again_after_a_crash() {
    let fixture = Fixture::new();
    let mut quiet = snapshot(T0);
    quiet.live = false;
    quiet.queues_exhausted.push(QueueExhausted {
        queue: "nightly".to_string(),
        item: "item-3".to_string(),
        at: T0,
    });
    fixture.write_snapshot(&quiet);
    fixture.writer_alive.set(false);
    let mut crashing = fixture
        .start()
        .with_fault(Box::new(|watcher| watcher == "queue-exhausted"));
    crashing.pass(T0).expect_err("the fault stops the pass");
    assert_eq!(fixture.notices.borrow().len(), 1);
    drop(crashing);
    let mut restarted = fixture.start();
    restarted.pass(T0 + MINUTE).expect("a pass");
    assert_eq!(
        fixture.notices.borrow().len(),
        1,
        "the repeat is not announced again"
    );
}

#[test]
fn a_failure_repeat_survives_a_restart() {
    let fixture = Fixture::new();
    let mut quiet = snapshot(T0);
    quiet.live = false;
    fixture.write_snapshot(&quiet);
    fixture.writer_alive.set(false);
    let breaking = |host: WatcherHost| {
        host.with_builtin_pass(Box::new(
            |builtin, snapshot, state, thresholds, inputs, now| {
                if builtin == Builtin::Heartbeat {
                    panic!("heartbeat broke");
                }
                pass::pass(builtin, snapshot, state, thresholds, inputs, now)
            },
        ))
    };
    let mut host = breaking(fixture.start());
    host.pass(T0).expect("a pass");
    drop(host);
    let before = fixture.notices.borrow().len();
    let mut host = breaking(fixture.start());
    let report = host.pass(T0 + MINUTE).expect("a pass");
    let failed: Vec<&AlertLine> = report
        .lines
        .iter()
        .filter(|line| line.key == "watcher:heartbeat")
        .collect();
    assert_eq!(failed.len(), 1);
    assert!(failed[0].again, "the repeat inside the window is again");
    assert_eq!(fixture.notices.borrow().len(), before);
}

#[test]
fn the_wait_is_until_the_next_watcher_is_due_within_a_floor_and_the_default() {
    let fixture = Fixture::new();
    fixture.write_snapshot(&snapshot(T0));
    fixture.declare(
        "watchers/quick.toml",
        &format!("{}interval_seconds = 5\n", script_declaration("quick")),
    );
    let mut host = fixture.start();
    let floor = Duration::from_secs(1);
    host.pass(T0).expect("a pass");
    let wait = host.next_wait(T0, floor);
    assert!(wait >= floor && wait <= Duration::from_secs(5), "{wait:?}");
    assert_eq!(host.next_wait(T0 + 60 * 60 * 1000, floor), floor);
}

#[test]
fn watcher_wait_is_the_full_interval_with_no_snapshot_or_a_stale_one() {
    let default = Duration::from_secs(Thresholds::default().interval_seconds);
    let floor = Duration::from_secs(1);

    let none = Fixture::new();
    none.declare(
        "watchers/quick.toml",
        &format!("{}interval_seconds = 5\n", script_declaration("quick")),
    );
    let mut host = none.start();
    host.pass(T0).expect("a pass");
    assert_eq!(host.next_wait(T0 + 10 * MINUTE, floor), default);

    let stale = Fixture::new();
    stale.declare(
        "watchers/quick.toml",
        &format!("{}interval_seconds = 5\n", script_declaration("quick")),
    );
    stale.write_snapshot(&snapshot(T0));
    stale.writer_alive.set(false);
    let mut host = stale.start();
    host.pass(T0).expect("a pass");
    assert_eq!(host.next_wait(T0, floor), default);
    assert_eq!(host.next_wait(T0 + 10 * MINUTE, floor), floor);
}

#[test]
fn watcher_state_save_failure_does_not_announce_the_line_twice() {
    let fixture = Fixture::new();
    let mut quiet = snapshot(T0);
    quiet.live = false;
    quiet.queues_exhausted.push(QueueExhausted {
        queue: "nightly".to_string(),
        item: "item-3".to_string(),
        at: T0,
    });
    fixture.write_snapshot(&quiet);
    fixture.writer_alive.set(false);
    let mut host = fixture.start();
    // A directory where the state file goes makes the save's rename fail.
    std::fs::create_dir_all(fixture.paths.state("queue-exhausted")).expect("a blocking directory");
    host.pass(T0).expect_err("the save fails");
    assert_eq!(fixture.notices.borrow().len(), 1);
    host.pass(T0 + MINUTE).expect_err("the save fails again");
    assert_eq!(
        fixture.notices.borrow().len(),
        1,
        "the repeat is not announced"
    );
}

#[test]
fn watcher_script_line_with_the_reserved_key_is_an_invalid_result() {
    let fixture = Fixture::new();
    fixture.declare("watchers/rogue.toml", &script_declaration("rogue"));
    fixture.declare("watchers/scripts/rogue.py", "pass\n");
    fixture.write_snapshot(&snapshot(T0));
    let scripts = FakeScripts(Box::new(|_| {
        Ok(json!({
            "lines": [{ "kind": "alert", "key": "watcher:rogue", "target": "project", "text": "x" }],
            "state": {},
        }))
    }));
    let mut host = fixture
        .start_with(Box::new(scripts))
        .expect("the host starts");
    let report = host.pass(T0).expect("a pass");
    let mine: Vec<&AlertLine> = report
        .lines
        .iter()
        .filter(|line| line.watcher == "rogue")
        .collect();
    assert_eq!(mine.len(), 1);
    assert!(mine[0].text.contains("reserved key"), "{}", mine[0].text);
    assert!(!fixture.paths.state("rogue").exists());
}

/// Every file under `root` with its bytes, by path relative to `root`, leaving out `skip`.
fn files_under(
    root: &std::path::Path,
    skip: &std::path::Path,
) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)
            .expect("a readable directory")
            .flatten()
        {
            let path = entry.path();
            if path.starts_with(skip) {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("a readable file");
                files.insert(path.strip_prefix(root).unwrap().to_path_buf(), bytes);
            }
        }
    }
    files
}

#[test]
fn the_host_reads_run_state_and_never_writes_it() {
    let fixture = Fixture::new();
    let project = fixture.dir.path();
    let state_dir = project.join("state");
    // What the writer keeps of the project: its store, its host record and a run's log.
    std::fs::create_dir_all(state_dir.join("runs/run-1")).unwrap();
    std::fs::write(state_dir.join("state.db"), b"the store's bytes").unwrap();
    std::fs::write(state_dir.join("host.json"), br#"{"pid":100}"#).unwrap();
    std::fs::write(
        state_dir.join("runs/run-1/events.jsonl"),
        b"{\"event\":\"Ended\"}\n",
    )
    .unwrap();
    fixture.write_snapshot(&halted_run(T0));
    let snapshot_before = std::fs::read(fixture.paths.snapshot()).unwrap();
    let before = files_under(project, &fixture.paths.dir);

    let mut host = fixture.start();
    host.pass(T0).expect("a pass");
    host.pass(T0 + 5 * MINUTE).expect("a second pass");
    let mut ended = snapshot(T0 + 10 * MINUTE);
    ended.live = false;
    fixture.write_snapshot(&ended);
    let snapshot_ended = std::fs::read(fixture.paths.snapshot()).unwrap();
    host.pass(T0 + 10 * MINUTE)
        .expect("a pass after the work ended");
    drop(host);

    assert!(
        fixture.alerts().iter().any(|line| line.watcher == "halt"),
        "the host read the halted run"
    );
    assert_eq!(
        files_under(project, &fixture.paths.dir),
        before,
        "nothing outside the watchers folder was written, added or removed"
    );
    assert_ne!(snapshot_before, snapshot_ended);
    assert_eq!(
        std::fs::read(fixture.paths.snapshot()).unwrap(),
        snapshot_ended,
        "the snapshot is the writer's: the host never rewrites it"
    );
    let written: Vec<String> = files_under(&fixture.paths.dir, &fixture.paths.snapshot())
        .into_keys()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    for path in &written {
        assert!(
            ["host.lock", "host.json", "alerts.jsonl"].contains(&path.as_str())
                || path.starts_with("state/")
                || path.starts_with("scratch/"),
            "the host wrote {path}, which is not its own"
        );
    }
}

#[test]
fn two_concurrent_atomic_writes_of_one_file_both_succeed_and_leave_one_whole_payload() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("snapshot.json");
    let first = "a".repeat(64 * 1024);
    let second = "b".repeat(64 * 1024);
    std::thread::scope(|scope| {
        for payload in [&first, &second] {
            let path = &path;
            scope.spawn(move || {
                for _ in 0..20 {
                    crate::watch::watcher_host::write_atomic(path, payload.as_bytes()).unwrap();
                }
            });
        }
    });
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content == first || content == second);
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["snapshot.json".to_string()]);
}

#[test]
fn an_atomic_write_into_a_missing_directory_creates_it() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("one").join("two").join("snapshot.json");
    crate::watch::watcher_host::write_atomic(&path, b"{}").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
}

#[cfg(unix)]
#[test]
fn an_atomic_write_gives_a_new_file_the_mode_file_create_gives_and_keeps_an_existing_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().unwrap();
    let mode_of = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
    let reference = dir.path().join("reference");
    std::fs::File::create(&reference).unwrap();
    let path = dir.path().join("snapshot.json");
    crate::watch::watcher_host::write_atomic(&path, b"1").unwrap();
    assert_eq!(mode_of(&path), mode_of(&reference));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    crate::watch::watcher_host::write_atomic(&path, b"2").unwrap();
    assert_eq!(mode_of(&path), 0o100640);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "2");
}
