//! [`HostPort`]: the fake keeps its call log and answers its tables, and the real port answers
//! as the six implementations it wraps.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_supervision_model::pass::Inputs;
use bongos_supervision_model::snapshot::{Snapshot, Writer};
use gpui::{App, TestAppContext};
use serde_json::{Value, json};

use crate::test_support::FakeHostPort;
use crate::watch::host_port::{HostError, HostPort, RealHostPort};
use crate::watch::snapshot_writer::{HostSpawner, Liveness, Observed};
use crate::watch::supervision_participant::SnapshotSource;
use crate::watch::watcher_host::{DefinitionReader, Probe};
use crate::watch::watcher_scripts::{ScriptJob, ScriptRunner};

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

/// The wrapped stubs read one fixture folder.
struct Stub(PathBuf);

impl Stub {
    fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }
}

impl DefinitionReader for Stub {
    fn watcher_files(&mut self) -> Result<BTreeMap<String, String>, String> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(self.0.join("watchers")).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let text = fs::read_to_string(entry.path()).map_err(|error| error.to_string())?;
            files.insert(entry.file_name().to_string_lossy().into_owned(), text);
        }
        Ok(files)
    }
}

impl Probe for Stub {
    fn writer_alive(&self, writer: &Writer) -> bool {
        self.exists(&format!("alive-{}", writer.pid))
    }

    fn inputs(&self, _snapshot: &Snapshot) -> Inputs {
        let free = fs::read_to_string(self.0.join("free")).unwrap_or_default();
        let mut inputs = Inputs::default();
        inputs
            .free_bytes
            .insert("disk".to_string(), (free.trim().parse().unwrap_or(0), 100));
        inputs
    }
}

impl ScriptRunner for Stub {
    fn run(&mut self, job: &ScriptJob) -> Result<Value, String> {
        let text = fs::read_to_string(self.0.join(&job.program)).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|error| error.to_string())
    }
}

impl HostSpawner for Stub {
    fn spawn(&self, project_id: &str) -> Result<(), String> {
        if self.exists(&format!("project-{project_id}")) {
            Ok(())
        } else {
            Err(format!("no project {project_id}"))
        }
    }
}

impl Liveness for Stub {
    fn alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        let wanted = start_time.map(|time| time.to_string());
        let found = fs::read_to_string(self.0.join(format!("pid-{pid}"))).ok();
        match (found, wanted) {
            (Some(found), Some(wanted)) => found.trim() == wanted,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

impl SnapshotSource for Stub {
    fn state_dir(&self, project: &str, _cx: &App) -> Option<PathBuf> {
        Some(self.0.join("projects").join(project)).filter(|path| path.exists())
    }

    fn observe(&self, project: &str, _cx: &App) -> Observed {
        Observed {
            last_job: fs::read_to_string(self.0.join("projects").join(project).join("job")).ok(),
            ..Observed::default()
        }
    }
}

#[gpui::test]
fn the_real_port_answers_as_the_six_it_wraps(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let root = dir.path();
    fs::create_dir_all(root.join("watchers")).unwrap();
    fs::write(root.join("watchers/a.toml"), "declaration").unwrap();
    fs::write(root.join("watchers/b.py"), "script").unwrap();
    fs::write(root.join("alive-7"), "").unwrap();
    fs::write(root.join("free"), "42").unwrap();
    fs::write(root.join("result.json"), r#"{"lines":[]}"#).unwrap();
    fs::write(root.join("project-p"), "").unwrap();
    fs::write(root.join("pid-9"), "123").unwrap();
    fs::create_dir_all(root.join("projects/p")).unwrap();
    fs::write(root.join("projects/p/job"), "job-1").unwrap();

    let stub = || Stub(root.to_path_buf());
    let port = RealHostPort::new(
        Box::new(stub()),
        Box::new(stub()),
        Box::new(stub()),
        Box::new(stub()),
        Box::new(stub()),
        Box::new(stub()),
    );

    let files = port.watcher_files().unwrap();
    assert_eq!(files, stub().watcher_files().unwrap());
    assert_eq!(files["a.toml"], "declaration");
    assert!(port.writer_alive(&writer(7)));
    assert!(!port.writer_alive(&writer(8)));
    let snapshot = Snapshot::default();
    assert_eq!(
        port.probe_inputs(&snapshot).free_bytes,
        stub().inputs(&snapshot).free_bytes
    );
    assert_eq!(port.probe_inputs(&snapshot).free_bytes["disk"], (42, 100));
    let run = job("w", "result.json", root);
    assert_eq!(port.run_script(&run), stub().run(&run).map_err(HostError));
    assert_eq!(port.run_script(&run), Ok(json!({ "lines": [] })));
    assert!(port.run_script(&job("w", "missing.json", root)).is_err());
    assert_eq!(port.spawn_host("p"), Ok(()));
    assert_eq!(
        port.spawn_host("q"),
        Err(HostError("no project q".to_string()))
    );
    assert!(port.process_alive(9, Some(123)));
    assert!(!port.process_alive(9, Some(124)));
    assert!(port.process_alive(9, None));
    assert!(!port.process_alive(10, None));
    cx.update(|cx: &mut App| {
        assert_eq!(port.state_dir("p", cx), Some(root.join("projects/p")));
        assert_eq!(port.state_dir("q", cx), None);
        assert_eq!(port.observe("p", cx).last_job.as_deref(), Some("job-1"));
        assert_eq!(port.observe("q", cx).last_job, None);
    });
}
