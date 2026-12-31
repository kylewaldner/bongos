//! [`HostPort`]: the fake keeps its call log and answers its tables, and the real port answers
//! from the machine.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_supervision_model::pass::Inputs;
use bongos_supervision_model::snapshot::{Snapshot, Writer};
use gpui::{App, TestAppContext};
use serde_json::{Value, json};

use crate::test_support::FakeHostPort;
use crate::watch::host_port::{HostError, HostPort, RealHostPort};
use crate::watch::snapshot_writer::Observed;
use crate::watch::watcher_scripts::{ProgramScripts, ScriptJob};

fn writer(pid: u32) -> Writer {
    Writer {
        pid,
        ..Writer::default()
    }
}

fn job(watcher: &str, program: &str, dir: &Path) -> ScriptJob {
    ScriptJob {
        watcher: watcher.to_string(),
        program: program.to_string(),
        script: String::new(),
        input: Value::Null,
        dir: dir.to_path_buf(),
        timeout: Duration::from_secs(1),
    }
}

#[gpui::test]
fn the_fake_records_calls_in_order_and_answers_its_tables(cx: &mut TestAppContext) {
    let fake = FakeHostPort::default();
    fake.set(|answers| {
        answers
            .watcher_files
            .insert("a.toml".to_string(), "text".to_string());
        answers.writer_alive.insert(7, true);
        answers
            .inputs
            .mounts_present
            .insert("drive".to_string(), true);
        answers.scripts.insert(
            ("w".to_string(), "s.py".to_string()),
            Ok(json!({ "lines": [] })),
        );
        answers.alive.insert(9, true);
        answers
            .state_dirs
            .insert("p".to_string(), PathBuf::from("state-of-p"));
        answers.observed.insert(
            "p".to_string(),
            Observed {
                last_job: Some("job-1".to_string()),
                ..Observed::default()
            },
        );
    });
    let port: &dyn HostPort = &fake;
    let dir = PathBuf::from("unused");

    assert_eq!(port.watcher_files().unwrap()["a.toml"], "text");
    assert!(port.writer_alive(&writer(7)));
    assert!(!port.writer_alive(&writer(8)));
    assert_eq!(
        port.probe_inputs(&Snapshot::default()).mounts_present["drive"],
        true
    );
    assert_eq!(
        port.run_script(&job("w", "s.py", &dir)),
        Ok(json!({ "lines": [] }))
    );
    assert!(port.run_script(&job("w", "other.py", &dir)).is_err());
    assert_eq!(port.spawn_host("p"), Ok(()));
    fake.set(|answers| answers.spawn_error = Some("no".to_string()));
    assert_eq!(port.spawn_host("q"), Err(HostError("no".to_string())));
    assert!(port.process_alive(9, Some(3)));
    assert!(!port.process_alive(10, None));
    cx.update(|cx: &mut App| {
        assert_eq!(port.state_dir("p", cx), Some(PathBuf::from("state-of-p")));
        assert_eq!(port.state_dir("q", cx), None);
        assert_eq!(port.observe("p", cx).last_job.as_deref(), Some("job-1"));
        assert_eq!(port.observe("q", cx).last_job, None);
    });

    assert_eq!(
        fake.calls(),
        [
            "watcher_files()",
            "writer_alive(7)",
            "writer_alive(8)",
            "probe_inputs(0)",
            "run_script(w, s.py)",
            "run_script(w, other.py)",
            "spawn_host(p)",
            "spawn_host(q)",
            "process_alive(9, 3)",
            "process_alive(10, none)",
            "state_dir(p)",
            "state_dir(q)",
            "observe(p)",
            "observe(q)",
        ]
    );
}

#[gpui::test]
fn the_real_port_answers_from_the_machine_and_says_what_a_process_lacks(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let port = RealHostPort::new(
        None,
        Some(ProgramScripts::with_runner(Err(
            "no interpreter here".to_string()
        ))),
        Err("no executable".to_string()),
    );

    assert!(port.watcher_files().is_err(), "no definitions reader");
    let run = job("w", "result.json", dir.path());
    assert_eq!(
        port.run_script(&run),
        Err(HostError("no interpreter here".to_string()))
    );
    assert_eq!(
        port.spawn_host("p"),
        Err(HostError("no executable".to_string()))
    );
    assert!(
        RealHostPort::new(None, None, Err(String::new()))
            .run_script(&run)
            .is_err()
    );

    let pid = std::process::id();
    let start = bongos_workflow::process::start_time(pid).expect("this process has a start time");
    assert!(port.process_alive(pid, None));
    assert!(port.process_alive(pid, Some(start)));
    assert!(!port.process_alive(pid, Some(start + 1)));
    assert!(port.writer_alive(&Writer {
        pid,
        start_time: start as i64,
        ..Writer::default()
    }));
    assert!(!port.writer_alive(&writer(0)));
    assert_eq!(
        port.probe_inputs(&Snapshot::default()).free_bytes,
        Inputs::default().free_bytes
    );
    cx.update(|cx: &mut App| {
        assert_eq!(port.state_dir("unknown", cx), None);
    });
}
