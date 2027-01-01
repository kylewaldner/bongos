use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

type Replies = Rc<dyn Fn(&Value) -> Result<Value, RequestError>>;

struct FakeSession {
    sent: Rc<RefCell<Vec<Value>>>,
    timeouts: Rc<RefCell<Vec<Duration>>>,
    replies: Replies,
}

impl Session for FakeSession {
    fn request(&self, command: &CliCommand, timeout: Duration) -> Result<Value, RequestError> {
        let command = serde_json::to_value(command).unwrap();
        self.sent.borrow_mut().push(command.clone());
        self.timeouts.borrow_mut().push(timeout);
        (self.replies)(&command)
    }
}

/// A machine with fakes for the host, the writer and the app binary. `log` records every call
/// that reaches past the settings, in order.
struct Fake {
    enabled: bool,
    pools: bool,
    work: bool,
    repository: bool,
    github: bool,
    /// The settings of a runner engine, read instead of the machine's when set.
    runner: Option<Value>,
    /// Whether the named checkout's `main` is under the github authority, when it is known.
    under_github: Option<bool>,
    misses: RefCell<Vec<String>>,
    projects: Vec<ProjectRef>,
    cwd: PathBuf,
    checkouts: Vec<CheckoutInfo>,
    writer: Option<WriterInfo>,
    start: Result<WriterInfo, StartFailure>,
    read: Result<ReadOutput, String>,
    connect_error: Option<RequestError>,
    /// `BONGOS_RUN_ID`, as the run this command line runs inside names itself.
    run_id: Option<String>,
    replies: Replies,
    log: RefCell<Vec<String>>,
    sent: Rc<RefCell<Vec<Value>>>,
    /// The answer timeout of each command in `sent`.
    timeouts: Rc<RefCell<Vec<Duration>>>,
    /// The process environment the command reads, when set; the real one otherwise.
    vars: Option<std::collections::BTreeMap<String, String>>,
    /// The provider the command calls itself, when set.
    forge: Option<std::sync::Arc<bongos_forge::FakeForge>>,
    /// The answers of `wait_writer_gone`, in order; the writer's absence once they run out.
    gone_answers: RefCell<std::collections::VecDeque<bool>>,
    /// The writers `kill_writer` was asked to kill.
    kills: RefCell<Vec<u32>>,
    /// The live writer accepts connections but answers no status probe (a wedged host).
    wedged: bool,
    /// The wait of each status probe of the live writer, in order.
    probes: RefCell<Vec<Duration>>,
}

fn project(id: &str, folder: &str) -> ProjectRef {
    ProjectRef {
        id: id.to_string(),
        name: folder.rsplit('/').next().unwrap().to_string(),
        folder: PathBuf::from(folder),
        state: PathBuf::from(format!("/state/{id}")),
        checkout: None,
    }
}

fn host_writer() -> WriterInfo {
    WriterInfo {
        pid: 11,
        window: false,
        socket: Some(PathBuf::from("/hosts/p1.sock")),
    }
}

fn window_writer() -> WriterInfo {
    WriterInfo {
        pid: 22,
        window: true,
        socket: Some(PathBuf::from("/hosts/p1.sock")),
    }
}

impl Fake {
    fn new() -> Self {
        Self {
            enabled: true,
            pools: true,
            work: true,
            repository: true,
            github: true,
            runner: None,
            under_github: None,
            misses: RefCell::new(Vec::new()),
            projects: vec![project("p1", "/work/one")],
            cwd: PathBuf::from("/elsewhere"),
            checkouts: Vec::new(),
            writer: None,
            start: Ok(host_writer()),
            read: Ok(ReadOutput {
                code: 0,
                stdout: "read mode output\n".to_string(),
                stderr: String::new(),
            }),
            connect_error: None,
            run_id: None,
            replies: Rc::new(|command| Ok(json!({ "message": format!("ok {command}") }))),
            log: RefCell::new(Vec::new()),
            sent: Rc::default(),
            timeouts: Rc::default(),
            vars: None,
            forge: None,
            gone_answers: RefCell::default(),
            kills: RefCell::default(),
            wedged: false,
            probes: RefCell::default(),
        }
    }

    fn with_gone_answers(self, answers: &[bool]) -> Self {
        *self.gone_answers.borrow_mut() = answers.iter().copied().collect();
        self
    }

    fn with_writer(mut self, writer: WriterInfo) -> Self {
        self.writer = Some(writer);
        self
    }

    fn replying(
        mut self,
        replies: impl Fn(&Value) -> Result<Value, RequestError> + 'static,
    ) -> Self {
        self.replies = Rc::new(replies);
        self
    }

    fn run(&self, words: &str) -> Outcome {
        let args: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        execute(&args, self)
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn sent(&self) -> Vec<Value> {
        self.sent.borrow().clone()
    }

    fn timeouts(&self) -> Vec<Duration> {
        self.timeouts.borrow().clone()
    }
}

impl Machine for Fake {
    fn run_id(&self) -> Option<String> {
        self.run_id.clone()
    }

    fn lanes_enabled(&self) -> bool {
        self.enabled
    }

    fn pools_enabled(&self) -> bool {
        self.pools
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(self.projects.clone())
    }

    fn state_dir(&self) -> PathBuf {
        PathBuf::from("/state")
    }

    fn checkout(&self, dir: &Path) -> Option<CheckoutInfo> {
        self.checkouts.iter().find(|info| info.path == dir).cloned()
    }

    fn current_dir(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn work_enabled(&self) -> bool {
        self.work
    }

    fn project_repository_enabled(&self) -> bool {
        self.repository
    }

    fn github_lanes_enabled(&self) -> bool {
        self.github
    }

    fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
        self.runner.clone()
    }

    fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
        self.under_github
    }

    fn now(&self) -> String {
        NOW.to_string()
    }

    fn record_miss(&self, line: &str) -> Result<(), String> {
        self.misses.borrow_mut().push(line.to_string());
        Ok(())
    }

    fn var(&self, name: &str) -> Option<String> {
        match &self.vars {
            Some(vars) => vars.get(name).cloned(),
            None => std::env::var(name).ok(),
        }
    }

    fn forge(&self) -> std::sync::Arc<dyn bongos_forge::Forge> {
        match &self.forge {
            Some(forge) => forge.clone(),
            None => std::sync::Arc::new(bongos_forge::FakeForge::default()),
        }
    }

    fn ask(&self, _question: &str) -> Option<String> {
        None
    }

    fn show(&self, _text: &str) -> bool {
        false
    }

    fn github_setup_headless(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }
}

impl Writer for Fake {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        self.writer.clone()
    }

    fn wait_writer_gone(&self, project: &ProjectRef, _limit: Duration) -> bool {
        match self.gone_answers.borrow_mut().pop_front() {
            Some(answer) => answer,
            None => self.writer(project).is_none(),
        }
    }

    fn kill_writer(&self, _project: &ProjectRef) {
        self.kills
            .borrow_mut()
            .push(self.writer.as_ref().map_or(0, |writer| writer.pid));
    }

    fn writer_answers(&self, _writer: &WriterInfo, limit: Duration) -> bool {
        self.probes.borrow_mut().push(limit);
        !self.wedged
    }

    fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        self.log
            .borrow_mut()
            .push(format!("connect {}", socket.display()));
        if let Some(error) = &self.connect_error {
            return Err(error.clone());
        }
        Ok(Box::new(FakeSession {
            sent: self.sent.clone(),
            timeouts: self.timeouts.clone(),
            replies: self.replies.clone(),
        }))
    }

    fn start_host(
        &self,
        project: &ProjectRef,
        reason: &str,
        hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        self.log.borrow_mut().push(format!(
            "start_host {} {reason} hand_over={hand_over}",
            project.id
        ));
        self.start.clone()
    }

    fn read_mode(&self, project: &ProjectRef, args: &[String]) -> Result<ReadOutput, String> {
        self.log
            .borrow_mut()
            .push(format!("read_mode {} {}", project.id, args.join(" ")));
        self.read.clone()
    }

    fn read_mode_input(
        &self,
        _project: &ProjectRef,
        _args: &[String],
        _input: &str,
    ) -> Result<ReadOutput, String> {
        Err("this program cannot hand a proof line to the read mode".to_string())
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        _plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        Err(ProofFailure::Refused(
            "Refused: no proof of a person (this program cannot acquire one).".to_string(),
        ))
    }
}

/// The pinned time of the fake machine.
const NOW: &str = "2026-02-03T04:05:06+00:00";

fn lane(id: &str, state: &str, task: Option<&str>, reason: Option<&str>) -> Value {
    json!({
        "id": id,
        "kind": id.rsplit_once('-').unwrap().0,
        "state": state,
        "reason": reason,
        "task": task,
        "goal": task.map(|task| format!("goal of {task}")),
        "run": task.map(|_| "run-1"),
        "workflow": task.map(|_| "build"),
        "run_lifecycle": task.map(|_| "running"),
        "job_started": task.map(|_| "2026-01-01T00:00:00Z"),
        "jobs_done": 3,
    })
}

fn status_doc(split: bool) -> Value {
    let mut doc = json!({
        "schema": "lanes-status 1",
        "project": "p1",
        "header": {
            "dispatcher": "running", "lanes": 2, "running": 1, "idle": 1, "waiting": 0,
            "paused": 0, "stopped": 0, "halted": 0, "table_commit": "abc", "table_wait": null,
        },
        "lanes": [
            lane("build-1", "running", Some("t1"), split.then_some("waiting: master is split")),
            lane("build-2", "idle", None, None),
        ],
    });
    if split {
        doc["master_split"] = json!({ "change_id": "c1", "main": "m", "verified": "v" });
    }
    doc
}

fn status_replies(split: bool) -> impl Fn(&Value) -> Result<Value, RequestError> {
    move |_| Ok(json!({ "message": "text", "status": status_doc(split) }))
}

#[test]
fn lanes_start_with_no_writer_starts_a_host_then_sends_start() {
    let fake = Fake::new();
    let outcome = fake.run("lanes start --max-jobs 3 --unattended on");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.log(),
        vec![
            "start_host p1 bongos lanes start hand_over=false".to_string(),
            "connect /hosts/p1.sock".to_string()
        ]
    );
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["lanes"]["verb"], "start");
    assert_eq!(sent[0]["lanes"]["payload"]["max_jobs"], 3);
    assert_eq!(sent[0]["lanes"]["payload"]["unattended"], "on");
}

/// A machine that implements only the two halves of [`Env`], never `Env` itself.
struct Halves {
    sent: Rc<RefCell<Vec<Value>>>,
}

impl Machine for Halves {
    fn lanes_enabled(&self) -> bool {
        true
    }

    fn pools_enabled(&self) -> bool {
        true
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(vec![project("p1", "/work/one")])
    }

    fn state_dir(&self) -> PathBuf {
        PathBuf::from("/state")
    }

    fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
        None
    }

    fn current_dir(&self) -> PathBuf {
        PathBuf::from("/elsewhere")
    }

    fn work_enabled(&self) -> bool {
        true
    }

    fn project_repository_enabled(&self) -> bool {
        true
    }

    fn github_lanes_enabled(&self) -> bool {
        true
    }

    fn github_setup_headless(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }

    fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
        None
    }

    fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
        None
    }

    fn now(&self) -> String {
        NOW.to_string()
    }

    fn record_miss(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }

    fn ask(&self, _question: &str) -> Option<String> {
        None
    }

    fn show(&self, _text: &str) -> bool {
        false
    }
}

impl Writer for Halves {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        Some(host_writer())
    }

    fn connect(&self, _socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        Ok(Box::new(FakeSession {
            sent: self.sent.clone(),
            timeouts: Rc::default(),
            replies: Rc::new(|command| Ok(json!({ "message": format!("ok {command}") }))),
        }))
    }

    fn start_host(
        &self,
        _project: &ProjectRef,
        _reason: &str,
        _hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        Ok(host_writer())
    }

    fn read_mode(&self, _project: &ProjectRef, _args: &[String]) -> Result<ReadOutput, String> {
        Err("no read mode".to_string())
    }

    fn read_mode_input(
        &self,
        _project: &ProjectRef,
        _args: &[String],
        _input: &str,
    ) -> Result<ReadOutput, String> {
        Err("no read mode".to_string())
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        _plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        Err(ProofFailure::Refused("no proof".to_string()))
    }
}

#[test]
fn a_machine_and_a_writer_without_env_run_a_command_through_dyn_env() {
    let halves = Halves {
        sent: Rc::default(),
    };
    let env: &dyn Env = &halves;
    let args = vec!["lanes".to_string(), "start".to_string()];
    let outcome = execute(&args, env);
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(halves.sent.borrow().len(), 1);
    assert_eq!(halves.sent.borrow()[0]["lanes"]["verb"], "start");
}

#[test]
fn lanes_start_with_a_window_writer_starts_a_host_that_takes_it_over() {
    let fake = Fake::new().with_writer(window_writer());
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.log()[0],
        "start_host p1 bongos lanes start hand_over=true"
    );
    assert_eq!(fake.sent().len(), 1);
}

#[test]
fn lanes_start_with_a_host_writer_attaches_without_starting_another() {
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("lanes start").code, EXIT_DONE);
    assert_eq!(fake.log(), vec!["connect /hosts/p1.sock".to_string()]);
}

#[test]
fn status_json_carries_every_field_of_the_schema() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(status_replies(false));
    let outcome = fake.run("lanes status --json");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let doc: Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert_eq!(doc["schema"], STATUS_SCHEMA);
    for key in [
        "dispatcher",
        "lanes",
        "running",
        "idle",
        "waiting",
        "paused",
        "stopped",
        "halted",
        "table_commit",
        "table_wait",
    ] {
        assert!(doc["header"].get(key).is_some(), "header lacks {key}");
    }
    for lane in doc["lanes"].as_array().unwrap() {
        for key in [
            "id",
            "kind",
            "state",
            "reason",
            "task",
            "goal",
            "run",
            "workflow",
            "run_lifecycle",
            "job_started",
            "jobs_done",
        ] {
            assert!(lane.get(key).is_some(), "lane lacks {key}");
        }
    }
    assert!(doc.get("master_split").is_none());
    assert_eq!(fake.sent()[0]["lanes"]["verb"], "status");
}

#[test]
fn a_split_master_shows_in_the_text_and_the_json_and_a_waiting_lane_keeps_its_task() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(status_replies(true));
    let text = fake.run("lanes status");
    assert_eq!(text.code, EXIT_DONE, "{text:?}");
    assert!(text.stdout.contains(
        "master is split: every landing waits until a person runs project: resolve split"
    ));
    let row = text
        .stdout
        .lines()
        .find(|line| line.starts_with("build-1"))
        .unwrap();
    assert!(row.contains("running"), "{row}");
    assert!(row.contains("t1"), "{row}");
    assert!(row.contains("waiting: master is split"), "{row}");

    let doc: Value = serde_json::from_str(&fake.run("lanes status --json").stdout).unwrap();
    assert_eq!(doc["master_split"]["change_id"], "c1");
    assert_eq!(doc["lanes"][0]["task"], "t1");
    assert_eq!(doc["lanes"][0]["reason"], "waiting: master is split");

    let clean = Fake::new()
        .with_writer(host_writer())
        .replying(status_replies(false));
    assert!(!clean.run("lanes status").stdout.contains("master is split"));
}

#[test]
fn waiting_fixes_show_in_the_text_and_the_json_and_no_waits_leave_both_as_they_were() {
    let line = "fixes#3 waits: waits for task group Invoice export (area billing)";
    let with_waits = Fake::new().with_writer(host_writer()).replying(move |_| {
        let mut doc = status_doc(false);
        doc["fix_waits"] = json!([line]);
        Ok(json!({ "message": "text", "status": doc }))
    });
    let text = with_waits.run("lanes status");
    assert_eq!(text.code, EXIT_DONE, "{text:?}");
    assert_eq!(
        text.stdout.lines().last(),
        Some("fix fixes#3 waits: waits for task group Invoice export (area billing)")
    );
    let doc: Value = serde_json::from_str(&with_waits.run("lanes status --json").stdout).unwrap();
    assert_eq!(doc["fix_waits"], json!([line]));

    let clean = Fake::new()
        .with_writer(host_writer())
        .replying(status_replies(false));
    assert!(!clean.run("lanes status").stdout.contains("fix "));
    let doc: Value = serde_json::from_str(&clean.run("lanes status --json").stdout).unwrap();
    assert!(doc.get("fix_waits").is_none());
}

#[test]
fn a_status_of_another_schema_is_a_protocol_mismatch() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Ok(json!({ "status": { "schema": "lanes-status 2" } })));
    let outcome = fake.run("lanes status --json");
    assert_eq!(outcome.code, EXIT_PROTOCOL);
    assert!(outcome.stderr.contains("lanes-status 1"));
}

#[test]
fn dry_run_pick_and_run_reach_the_writer_and_print_its_answer() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|command| Ok(json!({ "message": "answer", "echo": command })));
    let dry = fake.run("lanes dry-run");
    assert_eq!((dry.code, dry.stdout.as_str()), (EXIT_DONE, "answer\n"));
    let pick = fake.run("lanes pick --lane build-2 --json");
    assert_eq!(pick.code, EXIT_DONE);
    let doc: Value = serde_json::from_str(&pick.stdout).unwrap();
    assert_eq!(doc["echo"]["lanes"]["verb"], "pick");
    assert_eq!(doc["echo"]["lanes"]["payload"]["lane"], "build-2");
    let run = fake.run("run build --task t1 --queue");
    assert_eq!(run.code, EXIT_DONE, "{run:?}");
    let sent = fake.sent();
    let last = sent.last().unwrap();
    assert_eq!(last["workflow"]["verb"], "start");
    assert_eq!(last["workflow"]["payload"]["task_id"], "t1");
    assert_eq!(last["workflow"]["payload"]["workflow"], "build");
    assert_eq!(last["workflow"]["payload"]["queue"], true);
}

#[test]
fn run_prints_a_start_refusal_wait_and_exits_done() {
    let line = "run 0190a0a0-0000-7000-8000-000000000001 is waiting on the environment: drive \
                'fast' is not mounted";
    let fake = Fake::new().replying(move |_| Ok(Value::String(line.to_string())));
    let outcome = fake.run("run build --task t1");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{line}\n"));
}

#[test]
fn run_with_no_writer_starts_a_host() {
    let fake = Fake::new();
    let outcome = fake.run("run build --task t1");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(fake.log()[0], "start_host p1 bongos run hand_over=false");
    assert_eq!(fake.sent()[0]["workflow"]["verb"], "start");
}

#[test]
fn every_command_but_start_reaches_a_window_writer_and_starts_no_host() {
    for words in [
        "lanes status",
        "lanes status --json",
        "lanes dry-run",
        "lanes pick --lane build-1",
        "lanes stop",
        "lanes stop build-1",
        "lanes pause build-1",
        "lanes resume build-1",
        "run build --task t1",
        "host status",
        "host stop",
    ] {
        let fake = Fake::new()
            .with_writer(window_writer())
            .replying(|command| {
                Ok(if command["lanes"]["verb"] == "status" {
                    json!({ "status": status_doc(false) })
                } else {
                    json!({ "message": "done" })
                })
            });
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
        assert_eq!(
            fake.log(),
            vec!["connect /hosts/p1.sock".to_string()],
            "{words}"
        );
        assert_eq!(fake.sent().len(), 1, "{words}");
    }
}

#[test]
fn verbs_reach_the_writer_with_their_lane() {
    let fake = Fake::new().with_writer(host_writer());
    fake.run("lanes stop");
    fake.run("lanes pause build-2");
    fake.run("lanes resume build-2");
    fake.run("host stop --now");
    fake.run("host stop");
    let sent = fake.sent();
    assert_eq!(sent[0]["lanes"]["verb"], "stop");
    assert_eq!(sent[0]["lanes"]["payload"]["lane"], Value::Null);
    assert_eq!(sent[1]["lanes"]["verb"], "pause");
    assert_eq!(sent[1]["lanes"]["payload"]["lane"], "build-2");
    assert_eq!(sent[2]["lanes"]["verb"], "resume");
    assert_eq!(
        sent[3],
        json!({ "host": { "stop": { "at_job_boundary": false } } })
    );
    assert_eq!(
        sent[4],
        json!({ "host": { "stop": { "at_job_boundary": true } } })
    );
}

#[test]
fn with_no_writer_status_dry_run_and_pick_use_the_read_mode_and_start_nothing() {
    let fake = Fake::new();
    for (words, expected) in [
        ("lanes status", "read_mode p1 status"),
        ("lanes status --json", "read_mode p1 status --json"),
        ("lanes dry-run", "read_mode p1 dry-run"),
        (
            "lanes pick --lane build-1 --json",
            "read_mode p1 pick --json --lane build-1",
        ),
    ] {
        fake.log.borrow_mut().clear();
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}");
        assert_eq!(outcome.stdout, "read mode output\n", "{words}");
        assert_eq!(fake.log(), vec![expected.to_string()], "{words}");
    }
    assert!(fake.sent().is_empty());
}

#[test]
fn a_read_mode_exit_code_and_stderr_pass_through() {
    let mut fake = Fake::new();
    fake.read = Ok(ReadOutput {
        code: 2,
        stdout: String::new(),
        stderr: "no such read mode\n".to_string(),
    });
    let outcome = fake.run("lanes status");
    assert_eq!(
        (outcome.code, outcome.stderr.as_str()),
        (2, "no such read mode\n")
    );
    fake.read = Err("could not run the app".to_string());
    assert_eq!(fake.run("lanes status").code, EXIT_REFUSED);
}

#[test]
fn with_no_writer_stop_pause_resume_and_the_host_words_say_nothing_runs() {
    let fake = Fake::new();
    for (words, text) in [
        ("lanes stop", "no lanes are running"),
        ("lanes pause build-1", "no lanes are running"),
        ("lanes resume build-1", "no lanes are running"),
        ("host status", "no engine host runs for one"),
        ("host stop", "no engine host is running"),
    ] {
        let outcome = fake.run(words);
        assert_eq!(
            (outcome.code, outcome.stdout.trim()),
            (EXIT_DONE, text),
            "{words}"
        );
    }
    assert!(fake.log().is_empty());
}

#[test]
fn with_lanes_off_every_word_says_so_and_touches_nothing() {
    let mut fake = Fake::new();
    fake.enabled = false;
    for words in [
        "lanes start",
        "lanes status",
        "lanes dry-run",
        "lanes pick --lane build-1",
        "lanes stop",
        "run build --task t1",
        "host status",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert!(outcome.stderr.contains("lanes are off"), "{words}");
        assert!(outcome.stdout.is_empty());
    }
    assert!(fake.log().is_empty());
}

#[test]
fn exit_code_one_is_a_refusal_of_the_writer() {
    let fake = Fake::new().with_writer(host_writer()).replying(|_| {
        Err(RequestError::Refused(
            "Lanes are off (lanes.enabled)".to_string(),
        ))
    });
    let outcome = fake.run("lanes pause build-1");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr, "Lanes are off (lanes.enabled)\n");
    assert!(outcome.stdout.is_empty());

    let mut unreachable = Fake::new().with_writer(host_writer());
    unreachable.connect_error = Some(RequestError::Unreachable("no socket".to_string()));
    assert_eq!(unreachable.run("lanes stop").code, EXIT_REFUSED);

    let mut no_socket = Fake::new().with_writer(WriterInfo {
        socket: None,
        ..window_writer()
    });
    let outcome = no_socket.run("lanes status");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert!(outcome.stderr.contains("serves no socket"));
    no_socket.writer = None;
}

#[test]
fn exit_code_two_is_usage_or_a_project_that_is_not_found() {
    let fake = Fake::new();
    for words in [
        "lanes",
        "lanes frobnicate",
        "lanes pause",
        "lanes pause nolane",
        "lanes pick --lane",
        "lanes status --bogus",
        "run build",
        "lanes status --project nope",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_USAGE, "{words}: {outcome:?}");
        assert!(!outcome.stderr.is_empty(), "{words}");
    }
    assert!(fake.log().is_empty());
    let mut none = Fake::new();
    none.projects.clear();
    assert_eq!(none.run("lanes status").code, EXIT_USAGE);
}

#[test]
fn help_exits_zero_on_stdout() {
    let outcome = Fake::new().run("lanes --help");
    assert_eq!(outcome.code, EXIT_DONE);
    assert!(outcome.stdout.contains("start"));
}

#[test]
fn exit_code_three_is_a_host_that_could_not_start_with_its_log() {
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log: PathBuf::from("/logs/engine-host-abc.log"),
    });
    for words in ["lanes start", "run build --task t1"] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_HOST_START, "{words}");
        assert!(
            outcome.stderr.contains("/logs/engine-host-abc.log"),
            "{words}"
        );
        assert!(outcome.stderr.contains("exited"), "{words}");
    }
    assert!(fake.sent().is_empty());
}

#[test]
fn a_host_that_could_not_start_shows_the_tail_of_its_log_without_secrets() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    std::fs::write(
        &log,
        "starting the engine host: lanes start\nopening the store\nbongos engine host: no space left, token s3cr3t-value-77 rejected\n",
    )
    .unwrap();
    let mut fake = Fake::new();
    fake.vars = Some(std::collections::BTreeMap::from([(
        "GH_TOKEN".to_string(),
        "s3cr3t-value-77".to_string(),
    )]));
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 3)".to_string(),
        log: log.clone(),
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_HOST_START, "{outcome:?}");
    assert!(
        outcome.stderr.starts_with(&format!(
            "the engine host exited (exit status: 3); see {}",
            log.display()
        )),
        "{outcome:?}"
    );
    assert!(outcome.stderr.contains("opening the store"), "{outcome:?}");
    assert!(outcome.stderr.contains("no space left"), "{outcome:?}");
    assert!(!outcome.stderr.contains("s3cr3t-value-77"), "{outcome:?}");
}

#[test]
fn a_host_log_longer_than_the_bound_shows_only_its_tail() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    let lines: Vec<String> = (0..500)
        .map(|number| format!("log line {number}"))
        .collect();
    std::fs::write(&log, lines.join("\n") + "\n").unwrap();
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log,
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_HOST_START);
    assert!(!outcome.stderr.contains("log line 0\n"), "{outcome:?}");
    assert!(!outcome.stderr.contains("log line 479"), "{outcome:?}");
    assert!(outcome.stderr.contains("log line 499"), "{outcome:?}");
    assert!(outcome.stderr.lines().count() <= 22, "{outcome:?}");
    assert!(outcome.stderr.len() <= 4096 + 512, "{outcome:?}");
}

#[test]
fn a_host_log_of_one_huge_line_is_cut_on_a_char_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    std::fs::write(&log, format!("first\n{}\n", "é".repeat(10_000))).unwrap();
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log,
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_HOST_START);
    assert!(outcome.stderr.len() <= 4096 + 512, "{outcome:?}");
    assert!(!outcome.stderr.contains("first"), "{outcome:?}");
}

#[test]
fn a_secret_split_by_the_byte_cut_of_the_host_log_tail_is_still_masked() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    let secret = "s3cr3t-value-77";
    // The secret starts a few bytes before the cut, so a cut made first would keep its suffix.
    let line = format!("{}{secret}{}", "a".repeat(10), "b".repeat(4090));
    std::fs::write(&log, format!("{line}\n")).unwrap();
    let mut fake = Fake::new();
    fake.vars = Some(std::collections::BTreeMap::from([(
        "GH_TOKEN".to_string(),
        secret.to_string(),
    )]));
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log,
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_HOST_START);
    for fragment in ["s3cr3t", "value-77", "-77"] {
        assert!(!outcome.stderr.contains(fragment), "{outcome:?}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_real_host_that_exits_at_start_has_its_reason_in_the_error() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::create_dir_all(root.join("state")).unwrap();
    let script = root.join("host.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\necho \"bongos engine host: the store is on a read-only disk\"\nexit 3\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut project = project("p1", "/work");
    project.state = root.join("state");
    let failure = crate::lanes_cli::real::start_host_process(
        &script,
        &project,
        "bongos lanes start",
        false,
        &root.join("logs").join("engine-host.log"),
        std::time::Duration::from_secs(60),
        // A hang bound only: the host has exited by then.
        std::time::Duration::from_millis(100),
    )
    .unwrap_err();
    let mut fake = Fake::new();
    fake.start = Err(failure);
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_HOST_START, "{outcome:?}");
    assert!(outcome.stderr.contains("exited"), "{outcome:?}");
    assert!(
        outcome.stderr.contains("the store is on a read-only disk"),
        "{outcome:?}"
    );
}

#[test]
fn a_checkout_start_waits_for_the_hosts_probe_and_readiness_limits() {
    use crate::lanes_cli::real::{
        CHECKOUT_OPEN_LIMIT, CHECKOUT_PROBE_LIMIT, CHECKOUT_READINESS_LIMIT, DEFAULT_START_TIMEOUT,
        host_start_wait,
    };

    let limits = CHECKOUT_PROBE_LIMIT + CHECKOUT_OPEN_LIMIT + CHECKOUT_READINESS_LIMIT;
    assert_eq!(host_start_wait(None, false), DEFAULT_START_TIMEOUT);
    assert_eq!(
        host_start_wait(Some(Duration::from_secs(5)), false),
        Duration::from_secs(5)
    );
    assert!(host_start_wait(None, true) > limits + DEFAULT_START_TIMEOUT);
    assert!(host_start_wait(Some(Duration::from_secs(5)), true) > limits + Duration::from_secs(5));
    // The handover wait is added to what the host may take, not absorbed by it.
    assert_eq!(
        host_start_wait(Some(Duration::from_secs(1000)), true)
            - host_start_wait(Some(Duration::from_secs(0)), true),
        Duration::from_secs(1000)
    );
}

#[test]
#[cfg(target_os = "linux")]
fn a_host_that_does_not_start_in_time_is_killed() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    std::fs::create_dir_all(root.join("state")).unwrap();
    let script = root.join("host.sh");
    // Never announces itself; stops on its own after a minute so a failing run leaves nothing.
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > {}\ni=0\nwhile [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done\n",
            root.join("pid").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut project = project("p1", "/work");
    project.state = root.join("state");
    let failure = crate::lanes_cli::real::start_host_process(
        &script,
        &project,
        "bongos lanes start",
        false,
        &root.join("logs").join("engine-host.log"),
        // The timeout is the behavior under test.
        std::time::Duration::from_millis(200),
        std::time::Duration::from_millis(100),
    )
    .unwrap_err();
    assert!(
        failure.message.contains("did not start within"),
        "{}",
        failure.message
    );
    let script_name = script.to_string_lossy().into_owned();
    // A process whose command line names the script (a reaped or zombie process has none, and
    // a reused pid does not run the script).
    let running = || {
        std::fs::read_dir("/proc").unwrap().any(|entry| {
            let Ok(entry) = entry else { return false };
            std::fs::read(entry.path().join("cmdline")).is_ok_and(|cmdline| {
                String::from_utf8_lossy(&cmdline).contains(script_name.as_str())
            })
        })
    };
    // A hang guard: the host should already be gone when the error returns.
    let bound = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while running() && std::time::Instant::now() < bound {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(!running(), "the host that did not start still runs");
}

#[test]
fn a_host_refused_by_a_newer_state_is_one_line_and_exit_one() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    let message = "the project's state was written by a newer bongos (schema 2; this bongos knows schema 1); install a newer release";
    std::fs::write(
        &log,
        format!("starting the engine host: lanes start\nbongos engine host: {message}\n"),
    )
    .unwrap();
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log,
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr.trim_end(), message);
}

#[test]
fn a_newer_state_refusal_is_one_line_for_the_headless_program_name() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("engine-host-abc.log");
    let message = "the project's state was written by a newer bongos (schema 2; this bongos knows schema 1); install a newer release";
    std::fs::write(&log, format!("bongos-headless engine host: {message}\n")).unwrap();
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log,
    });
    let outcome = fake.run("lanes start");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr.trim_end(), message);
}

#[test]
fn exit_code_four_is_a_protocol_or_version_mismatch() {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.connect_error = Some(RequestError::Protocol(
        "the engine host runs bongos 9; stop it with bongos host stop when its jobs end"
            .to_string(),
    ));
    let outcome = fake.run("lanes status");
    assert_eq!(outcome.code, EXIT_PROTOCOL);
    assert!(outcome.stderr.contains("bongos host stop"));
}

/// The hello's version must equal the app's built beside it. In a dev build the build scripts of
/// `cli` and the app rerun at different times, so a commit sha in it would differ from the app's
/// and every command would be refused (exit 4); such a build embeds none.
#[test]
fn a_dev_build_says_a_version_with_no_commit_sha() {
    let dev = option_env!("BONGOS_SKIP_GIT_HEAD_WATCH")
        .is_some_and(|value| !value.is_empty() && value != "0");
    if dev {
        assert_eq!(option_env!("ZED_COMMIT_SHA"), None);
    }
}

#[test]
fn the_project_is_chosen_by_flag_folder_or_being_the_only_one() {
    let mut fake = Fake::new();
    fake.projects = vec![
        project("p1", "/work/one"),
        project("p2", "/work/two"),
        project("p3", "/work/two/inner"),
    ];
    fake.cwd = PathBuf::from("/work/two/inner/src");
    // The deepest folder holding the current directory.
    fake.run("lanes status");
    assert_eq!(fake.log(), vec!["read_mode p3 status".to_string()]);

    for (words, expected) in [
        ("lanes status --project p1", "read_mode p1 status"),
        ("lanes status --project two", "read_mode p2 status"),
        ("lanes status --project /work/one", "read_mode p1 status"),
    ] {
        fake.log.borrow_mut().clear();
        assert_eq!(fake.run(words).code, EXIT_DONE, "{words}");
        assert_eq!(fake.log(), vec![expected.to_string()], "{words}");
    }

    // Outside every folder with several projects: exit 2 listing them.
    fake.cwd = PathBuf::from("/tmp/elsewhere");
    let outcome = fake.run("lanes status");
    assert_eq!(outcome.code, EXIT_USAGE);
    for id in ["p1", "p2", "p3"] {
        assert!(outcome.stderr.contains(id), "{}", outcome.stderr);
    }

    // The only project is the default anywhere.
    fake.projects.truncate(1);
    fake.log.borrow_mut().clear();
    assert_eq!(fake.run("lanes status").code, EXIT_DONE);
    assert_eq!(fake.log(), vec!["read_mode p1 status".to_string()]);
}

#[test]
fn only_the_lanes_words_are_taken() {
    assert!(is_lanes_word(Some("lanes")));
    assert!(is_lanes_word(Some("run")));
    assert!(is_lanes_word(Some("host")));
    for word in [
        "trigger", "queue", "pool", "profile", "wait", "decision", "ledger", "github", "project",
    ] {
        assert!(is_lanes_word(Some(word)), "{word}");
    }
    assert!(!is_lanes_word(Some("./lanes")));
    assert!(!is_lanes_word(Some("--version")));
    assert!(!is_lanes_word(None));
}

fn extension_of(command: &Value) -> (&str, &Value) {
    let extension = &command["extension"];
    (
        extension["namespace"].as_str().unwrap(),
        &extension["payload"],
    )
}

fn pools_doc() -> Value {
    json!({
        "schema": POOLS_SCHEMA,
        "project": "p1",
        "pools": [{
            "name": "db", "scope": "project", "kind": "mutex", "size": 1,
            "holds": [{ "id": "db#3", "holder": "lane build-1, job on Invoice" }],
            "waiters": [{ "position": 1, "holder": "lane build-2" }],
        }],
    })
}

fn items_doc() -> Value {
    json!({
        "schema": QUEUE_ITEMS_SCHEMA,
        "project": "p1",
        "items": [
            { "ref": "fixes#1", "state": "open", "attempts": 0, "fields": { "test": "cargo test" } },
            { "ref": "fixes#2", "state": "claimed", "attempts": 1, "fields": {},
              "claim": { "by": { "lane": "build-1" }, "run": "r2", "since": "t" } },
            { "ref": "fixes#3", "state": "closed", "attempts": 0, "fields": {},
              "ended": { "by": "cli", "at": "t", "why": "duplicate" } },
        ],
    })
}

fn triggers_doc() -> Value {
    json!({
        "schema": TRIGGERS_SCHEMA,
        "project": "p1",
        "triggers": [
            { "name": "nightly", "on": { "kind": "timer" }, "next_slot": "2026-03-02T03:00:00Z",
              "last_fired": "2026-03-01T03:00:00Z", "last_result": "started run 0193abcd", "firing": false },
            { "name": "after", "on": { "kind": "run_ended" }, "next_slot": null,
              "last_result": null, "firing": false },
        ],
    })
}

/// The answers of a writer to the listing commands.
fn listing_replies(command: &Value) -> Result<Value, RequestError> {
    let (namespace, payload) = extension_of(command);
    Ok(match (namespace, payload["verb"].as_str().unwrap()) {
        ("pool", "status") => json!({ "message": "1 pools", "status": pools_doc() }),
        ("queue", "list") => json!({ "message": "3 items", "items": items_doc() }),
        ("trigger", "list") => json!({ "message": "2 triggers", "triggers": triggers_doc() }),
        (_, verb) => json!({ "message": format!("{namespace} {verb} done") }),
    })
}

#[test]
fn trigger_queue_and_pool_reach_the_writer_as_extension_commands() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(listing_replies);
    for (words, namespace, verb) in [
        ("trigger fire nightly", "trigger", "fire"),
        ("trigger list", "trigger", "list"),
        ("queue push build --field test=x", "queue", "push"),
        ("queue list", "queue", "list"),
        ("queue requeue fixes#3", "queue", "requeue"),
        ("queue close fixes#1 --reason dup", "queue", "close"),
        ("pool status", "pool", "status"),
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
        let sent = fake.sent();
        let (sent_namespace, payload) = extension_of(sent.last().unwrap());
        assert_eq!(
            (sent_namespace, payload["verb"].as_str()),
            (namespace, Some(verb)),
            "{words}"
        );
    }
    let sent = fake.sent();
    assert_eq!(extension_of(&sent[0]).1["name"], "nightly");
    assert_eq!(extension_of(&sent[0]).1["scheduled"], false);
    assert_eq!(fake.log(), vec!["connect /hosts/p1.sock".to_string(); 7]);
    assert_eq!(fake.sent().len(), 7);
}

#[test]
fn a_push_carries_its_fields_and_its_unattended_choice() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("queue push build --field test=cargo --field note=a=b --unattended off");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["queue"], "build");
    assert_eq!(payload["fields"], json!({ "test": "cargo", "note": "a=b" }));
    assert_eq!(payload["unattended"], "off");

    let outcome = fake.run("queue push build");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[1]);
    assert_eq!(payload["fields"], json!({}));
    assert_eq!(payload["unattended"], Value::Null);
}

#[test]
fn a_push_carries_repeated_before_and_after_links() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome =
        fake.run("queue push build --before fixes#1 --after t1 --before t2 --after fixes#4");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["before"], json!(["fixes#1", "t2"]));
    assert_eq!(payload["after"], json!(["t1", "fixes#4"]));

    fake.run("queue push build");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[1]);
    assert_eq!(payload["before"], json!([]));
    assert_eq!(payload["after"], json!([]));
}

#[test]
fn fire_trigger_sends_the_fire_and_prints_the_whole_reply_as_json() {
    let fake = Fake::new().with_writer(host_writer()).replying(|_| {
        Ok(json!({
            "message": "nightly: firing, run 1234",
            "outcome": "claimed",
            "run": "run-1234-full-id",
        }))
    });
    let outcome = run_command(
        &project("p1", "/work/one"),
        Command::FireTrigger(json!({ "name": "nightly", "scheduled": false, "inputs": null })),
        &fake,
    );
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(
        (
            namespace,
            payload["verb"].as_str(),
            payload["name"].as_str()
        ),
        ("trigger", Some("fire"), Some("nightly"))
    );
    let reply: Value = serde_json::from_str(outcome.stdout.trim()).unwrap();
    assert_eq!(reply["outcome"], "claimed");
    assert_eq!(reply["run"], "run-1234-full-id");

    // With no writer nothing is fired.
    let none = Fake::new();
    let outcome = run_command(
        &project("p1", "/work/one"),
        Command::FireTrigger(json!({ "name": "nightly" })),
        &none,
    );
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert!(none.sent().is_empty());
}

#[test]
fn queue_link_names_an_item_or_its_own_run() {
    let mut fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("queue link fixes#3 --before t1 --after fixes#1 --after t9");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(
        (namespace, payload["verb"].as_str()),
        ("queue", Some("link"))
    );
    assert_eq!(payload["reference"], "fixes#3");
    assert_eq!(payload["before"], json!(["t1"]));
    assert_eq!(payload["after"], json!(["fixes#1", "t9"]));
    assert!(payload.get("own").is_none());

    fake.run_id = Some("run-7".to_string());
    let outcome = fake.run("queue link --own --after t1");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[1]);
    assert_eq!(payload["own"], "run-7");
    assert!(payload.get("reference").is_none());
    assert_eq!(payload["after"], json!(["t1"]));
}

#[test]
fn queue_link_usage_errors_send_nothing() {
    let mut fake = Fake::new().with_writer(host_writer());
    // No BONGOS_RUN_ID: `--own` is refused with a clear text.
    let outcome = fake.run("queue link --own --before t1");
    assert_eq!(outcome.code, EXIT_USAGE, "{outcome:?}");
    assert!(outcome.stderr.contains("BONGOS_RUN_ID"), "{outcome:?}");
    fake.run_id = Some("run-7".to_string());
    for words in [
        "queue link fixes#1 --own --before t1",
        "queue link --before t1",
        "queue link fixes#1",
        "queue link --own",
    ] {
        assert_eq!(fake.run(words).code, EXIT_USAGE, "{words}");
    }
    assert!(fake.sent().is_empty());
}

#[test]
fn a_refused_link_reaches_the_error_text() {
    let fake = Fake::new().with_writer(host_writer()).replying(|_| {
        Err(RequestError::Refused(
            "fixes#4 must come after fixes#1".to_string(),
        ))
    });
    for words in [
        "queue push build --before fixes#1",
        "queue link fixes#4 --after fixes#1",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert_eq!(
            outcome.stderr, "fixes#4 must come after fixes#1\n",
            "{words}"
        );
    }
}

#[test]
fn the_pools_words_need_a_subcommand_and_their_arguments() {
    let fake = Fake::new();
    for words in [
        "trigger",
        "trigger fire",
        "trigger frob",
        "queue",
        "queue push",
        "queue push q --field novalue",
        "queue push q --field =x",
        "queue push q --field a=1 --field a=2",
        "queue push q --unattended maybe",
        "queue list --state bogus",
        "queue requeue",
        "queue close fixes#1",
        "queue close --reason x",
        "pool",
        "pool frob",
        "pool status --bogus",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_USAGE, "{words}: {outcome:?}");
        assert!(!outcome.stderr.is_empty(), "{words}");
    }
    assert!(fake.log().is_empty());
}

#[test]
fn listings_render_the_documents_as_text_and_as_json() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(listing_replies);
    let pools = fake.run("pool status");
    assert_eq!(
        pools.stdout,
        "db (project, mutex, size 1): 1 held, 1 waiting\n  held db#3  lane build-1, job on Invoice\n  waiting 1  lane build-2\n"
    );
    let items = fake.run("queue list");
    assert_eq!(
        items.stdout,
        "fixes#1  open  attempts 0  test=cargo test\nfixes#2  claimed  attempts 1  run r2\nfixes#3  closed  attempts 0  (duplicate)\n"
    );
    let triggers = fake.run("trigger list");
    assert_eq!(
        triggers.stdout,
        "nightly  timer  next 2026-03-02T03:00:00Z  last: started run 0193abcd at 2026-03-01T03:00:00Z\nafter  run_ended  never fired\n"
    );
    for (words, schema) in [
        ("pool status --json", "pools-status 1"),
        ("queue list --json", "queue-items 1"),
        ("trigger list --json", "triggers 1"),
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}");
        let doc: Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(doc["schema"], schema, "{words}");
    }
    // A list names the queue and the state it filters by.
    fake.run("queue list fixes --state open");
    let sent = fake.sent();
    let (_, payload) = extension_of(sent.last().unwrap());
    assert_eq!(
        (payload["queue"].as_str(), payload["state"].as_str()),
        (Some("fixes"), Some("open"))
    );
}

#[test]
fn a_listing_of_another_schema_is_a_protocol_mismatch() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Ok(json!({ "status": { "schema": "pools-status 9", "pools": [] } })));
    let outcome = fake.run("pool status");
    assert_eq!(outcome.code, EXIT_PROTOCOL, "{outcome:?}");
    assert!(outcome.stderr.contains("pools-status 1"));
    let none = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Ok(json!({ "message": "no document" })));
    assert_eq!(none.run("queue list").code, EXIT_PROTOCOL);
}

fn read_json(doc: Value) -> Result<ReadOutput, String> {
    Ok(ReadOutput {
        code: 0,
        stdout: format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()),
        stderr: String::new(),
    })
}

// With no writer a listing runs the read mode and starts nothing; the text is rendered here.
#[test]
fn with_no_writer_listings_use_the_read_mode_and_start_nothing() {
    for (words, mode_args, doc, first_line) in [
        (
            "pool status",
            "pools",
            pools_doc(),
            "db (project, mutex, size 1)",
        ),
        ("queue list", "queues", items_doc(), "fixes#1  open"),
        (
            "queue list fixes --state open",
            "queues --queue fixes --state open",
            items_doc(),
            "fixes#1  open",
        ),
        ("trigger list", "triggers", triggers_doc(), "nightly  timer"),
    ] {
        let mut fake = Fake::new();
        fake.read = read_json(doc);
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
        assert!(
            outcome.stdout.starts_with(first_line),
            "{words}: {}",
            outcome.stdout
        );
        assert_eq!(
            fake.log(),
            vec![format!("read_mode p1 {mode_args}")],
            "{words}"
        );
        assert!(fake.sent().is_empty());
    }
    for (words, schema) in [
        ("pool status --json", "pools-status 1"),
        ("queue list --json", "queue-items 1"),
        ("trigger list --json", "triggers 1"),
    ] {
        let mut fake = Fake::new();
        fake.read = read_json(match schema {
            "pools-status 1" => pools_doc(),
            "queue-items 1" => items_doc(),
            _ => triggers_doc(),
        });
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}");
        let doc: Value = serde_json::from_str(&outcome.stdout).unwrap();
        assert_eq!(doc["schema"], schema);
        assert_eq!(fake.log().len(), 1, "no host starts: {:?}", fake.log());
    }
    // The app's exit code and message pass through, and a document of another schema is exit 4.
    let mut failing = Fake::new();
    failing.read = Ok(ReadOutput {
        code: 1,
        stdout: String::new(),
        stderr: "pools are off (pools.enabled)\n".to_string(),
    });
    let outcome = failing.run("pool status");
    assert_eq!(
        (outcome.code, outcome.stderr.as_str()),
        (1, "pools are off (pools.enabled)\n")
    );
    let mut other = Fake::new();
    other.read = read_json(json!({ "schema": "pools-status 2" }));
    assert_eq!(other.run("pool status").code, EXIT_PROTOCOL);
    let mut garbage = Fake::new();
    garbage.read = Ok(ReadOutput {
        code: 0,
        stdout: "not json\n".to_string(),
        stderr: String::new(),
    });
    assert_eq!(garbage.run("queue list").code, EXIT_PROTOCOL);
}

// Requeue and close change an item: with no writer they change nothing and start nothing.
#[test]
fn with_no_writer_requeue_and_close_change_nothing() {
    let fake = Fake::new();
    for words in ["queue requeue fixes#1", "queue close fixes#1 --reason dup"] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert!(outcome.stderr.contains("nothing was changed"), "{words}");
    }
    assert!(fake.log().is_empty());
    assert!(fake.sent().is_empty());
}

// A push and a firing by hand start a host (a headless start) when nothing holds the writer.
#[test]
fn a_push_and_a_firing_with_no_writer_start_a_host_and_send_to_it() {
    for (words, reason) in [
        ("queue push build --field test=x", "bongos queue push"),
        ("trigger fire nightly", "bongos trigger fire"),
    ] {
        let fake = Fake::new();
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
        assert_eq!(
            fake.log(),
            vec![
                format!("start_host p1 {reason} hand_over=false"),
                "connect /hosts/p1.sock".to_string()
            ],
            "{words}"
        );
        assert_eq!(fake.sent().len(), 1);
    }
}

// The setting that is off is named, and nothing starts, reads or connects.
#[test]
fn with_pools_off_the_pools_words_say_so_and_start_nothing() {
    let mut fake = Fake::new();
    fake.pools = false;
    for words in [
        "pool status",
        "pool status --json",
        "queue push build --field test=x",
        "queue list",
        "queue requeue fixes#1",
        "queue close fixes#1 --reason dup",
        "trigger fire nightly",
        "trigger fire nightly --scheduled",
        "trigger list",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert_eq!(outcome.stderr, "pools are off (pools.enabled)\n", "{words}");
        assert!(outcome.stdout.is_empty(), "{words}");
    }
    assert!(fake.log().is_empty());
    assert!(fake.sent().is_empty());
    assert!(fake.misses.borrow().is_empty());

    // The lanes' words do not need pools, and with lanes off lanes are named first.
    assert_eq!(fake.run("lanes status").code, EXIT_DONE);
    fake.enabled = false;
    assert_eq!(fake.run("pool status").stderr, format!("{LANES_OFF}\n"));
}

#[test]
fn a_scheduled_firing_with_no_writer_starts_a_host_and_sends_to_it() {
    let fake = Fake::new();
    let outcome = fake.run("trigger fire nightly --scheduled");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.log(),
        vec![
            "start_host p1 bongos trigger fire hand_over=false".to_string(),
            "connect /hosts/p1.sock".to_string()
        ]
    );
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "trigger");
    assert_eq!(payload["scheduled"], true);
    // A run started this way is a hand-started run: nothing names a lane.
    assert!(payload.get("lane").is_none());
    assert!(fake.misses.borrow().is_empty());
}

#[test]
fn a_scheduled_firing_goes_to_a_window_or_a_host_that_holds_the_writer_and_starts_none() {
    for writer in [window_writer(), host_writer()] {
        let fake = Fake::new().with_writer(writer.clone());
        let outcome = fake.run("trigger fire nightly --scheduled");
        assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
        assert_eq!(fake.log(), vec!["connect /hosts/p1.sock".to_string()]);
        assert_eq!(fake.sent().len(), 1);
    }
}

#[test]
fn a_scheduled_firing_with_lanes_off_names_the_setting_and_starts_nothing() {
    let mut fake = Fake::new();
    fake.enabled = false;
    for words in [
        "trigger fire nightly --scheduled",
        "queue push build",
        "pool status",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert_eq!(
            outcome.stderr, "lanes are off (lanes.enabled); open the project in a window\n",
            "{words}"
        );
        assert!(outcome.stdout.is_empty());
    }
    assert!(fake.log().is_empty());
    assert!(fake.misses.borrow().is_empty());
}

#[test]
fn a_scheduled_firing_whose_host_cannot_start_is_exit_three_with_the_log() {
    let mut fake = Fake::new();
    fake.start = Err(StartFailure {
        message: "the engine host exited (exit status: 1)".to_string(),
        log: PathBuf::from("/logs/engine-host-abc.log"),
    });
    let outcome = fake.run("trigger fire nightly --scheduled");
    assert_eq!(outcome.code, EXIT_HOST_START);
    assert!(outcome.stderr.contains("/logs/engine-host-abc.log"));
    assert!(fake.sent().is_empty());
}

#[test]
fn a_scheduled_firing_for_a_project_not_on_this_machine_records_one_miss_and_is_exit_two() {
    let fake = Fake::new();
    let outcome = fake.run("trigger fire nightly --scheduled --project elsewhere");
    assert_eq!(outcome.code, EXIT_USAGE, "{outcome:?}");
    assert!(outcome.stderr.contains("elsewhere"));
    assert!(outcome.stderr.contains(MISSES_FILE));
    assert!(fake.log().is_empty());
    let misses = fake.misses.borrow();
    assert_eq!(misses.len(), 1);
    let line: Value = serde_json::from_str(&misses[0]).unwrap();
    assert_eq!(line["at"], NOW);
    assert_eq!(line["project"], "elsewhere");
    assert_eq!(line["trigger"], "nightly");
    assert!(line["reason"].as_str().unwrap().contains("elsewhere"));
    assert_eq!(line.as_object().unwrap().len(), 4);
    drop(misses);

    // A project that cannot be told apart is as missing.
    let mut none = Fake::new();
    none.projects.clear();
    assert_eq!(none.run("trigger fire build --scheduled").code, EXIT_USAGE);
    let line: Value = serde_json::from_str(&none.misses.borrow()[0]).unwrap();
    assert_eq!(line["project"], Value::Null);
    assert_eq!(line["trigger"], "build");

    // A firing by hand, and every other pools word, records nothing.
    let by_hand = Fake::new();
    for words in [
        "trigger fire nightly --project elsewhere",
        "queue push build --project elsewhere",
        "queue list --project elsewhere",
        "pool status --project elsewhere",
    ] {
        assert_eq!(by_hand.run(words).code, EXIT_USAGE, "{words}");
    }
    assert!(by_hand.misses.borrow().is_empty());
}

// Several projects: the project is named by `--project` (name, id or folder), or by the current
// directory; otherwise it is ambiguous (exit 2, listing them) and nothing starts.
#[test]
fn the_pools_words_pick_their_project_and_refuse_an_ambiguous_one() {
    let mut fake = Fake::new();
    fake.projects = vec![project("p1", "/work/one"), project("p2", "/work/two")];
    fake.cwd = PathBuf::from("/elsewhere");
    for words in [
        "pool status",
        "queue push build --field test=x",
        "trigger fire nightly",
        "trigger fire nightly --scheduled",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_USAGE, "{words}: {outcome:?}");
        for id in ["p1", "p2"] {
            assert!(outcome.stderr.contains(id), "{words}: {}", outcome.stderr);
        }
    }
    // Only the scheduled one is recorded as a miss.
    assert_eq!(fake.misses.borrow().len(), 1);
    assert!(fake.log().is_empty());

    let outcome = fake.run("queue push build --field test=x --project two");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.log()[0],
        "start_host p2 bongos queue push hand_over=false"
    );
    fake.log.borrow_mut().clear();
    fake.cwd = PathBuf::from("/work/one/src");
    fake.read = read_json(pools_doc());
    assert_eq!(fake.run("pool status").code, EXIT_DONE);
    assert_eq!(fake.log(), vec!["read_mode p1 pools".to_string()]);
}

#[test]
fn misses_are_appended_one_json_line_each_to_the_state_folder() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    append_miss(&state, r#"{"trigger":"a"}"#).unwrap();
    append_miss(&state, r#"{"trigger":"b"}"#).unwrap();
    let text = std::fs::read_to_string(state.join(MISSES_FILE)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, [r#"{"trigger":"a"}"#, r#"{"trigger":"b"}"#]);
    assert!(text.ends_with('\n'));
}

#[test]
fn profile_reads_with_lanes_off_whatever_holds_the_writer() {
    for writer in [None, Some(window_writer()), Some(host_writer())] {
        let mut fake = Fake::new();
        fake.writer = writer;
        fake.enabled = false;
        let outcome = fake.run("profile show --json --lane build-1");
        assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
        assert_eq!(outcome.stdout, "read mode output\n");
        assert_eq!(
            fake.log(),
            vec!["read_mode p1 profile show --json --lane build-1".to_string()]
        );
        assert!(fake.sent().is_empty());
    }
    let fake = Fake::new();
    assert_eq!(fake.run("profile").code, EXIT_DONE);
    assert_eq!(fake.log(), vec!["read_mode p1 profile".to_string()]);
}

#[test]
fn ledger_words_go_to_the_read_mode_whatever_holds_the_writer() {
    let fake = Fake::new();
    assert_eq!(fake.run("ledger jobs --since 7d --json").code, EXIT_DONE);
    assert_eq!(
        fake.log(),
        vec!["read_mode p1 ledger jobs --since 7d --json".to_string()]
    );
    assert!(fake.sent().is_empty());
    // A `--project` after the word still picks the project.
    let fake = Fake::new();
    assert_eq!(fake.run("ledger waits --project p1").code, EXIT_DONE);
    assert_eq!(fake.log(), vec!["read_mode p1 ledger waits".to_string()]);
}

#[test]
fn profile_needs_work_and_project_repositories_but_not_lanes() {
    let mut fake = Fake::new();
    fake.work = false;
    let outcome = fake.run("profile show");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr, "work is off (work.enabled)\n");
    fake.work = true;
    fake.repository = false;
    let outcome = fake.run("profile show");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert!(outcome.stderr.contains("project_repository.enabled"));
    assert!(fake.log().is_empty());
}

#[test]
fn an_unregistered_profile_read_exits_with_the_apps_code() {
    let mut fake = Fake::new();
    fake.read = Ok(ReadOutput {
        code: 2,
        stdout: String::new(),
        stderr: "no read mode profile is registered\n".to_string(),
    });
    let outcome = fake.run("profile");
    assert_eq!(
        (outcome.code, outcome.stderr.as_str()),
        (2, "no read mode profile is registered\n")
    );
}

#[cfg(unix)]
mod socket {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use bongos_engine_protocol::client::BlockingClient;

    use super::*;
    use crate::lanes_cli::RealEnv;

    /// Serves one connection of the project's socket: the hello, then each request answered
    /// with `answer(&command)`. Ends when the client closes.
    fn serve(listener: UnixListener, version: &'static str, answer: fn(&Value) -> Value) {
        serve_protocol(
            listener,
            version,
            bongos_version::ENGINE_HOST_PROTOCOL,
            answer,
        );
    }

    /// `serve` for a host that runs `protocol`.
    fn serve_protocol(
        listener: UnixListener,
        version: &'static str,
        protocol: u32,
        answer: fn(&Value) -> Value,
    ) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                serve_connection(stream, version, protocol, answer);
            }
        });
    }

    fn serve_connection(
        stream: std::os::unix::net::UnixStream,
        version: &str,
        protocol: u32,
        answer: fn(&Value) -> Value,
    ) {
        {
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let hello: Value = serde_json::from_str(&line).unwrap();
            if hello["bongos_version"] != version || hello["protocol"] != protocol {
                writeln!(writer, "{}", json!({ "message": "refused", "text": format!("the engine host runs bongos {version}; stop it with bongos host stop when its jobs end") })).unwrap();
                return;
            }
            assert_eq!(hello["client"], "cli");
            writeln!(writer, "{}", json!({ "message": "welcome", "protocol": protocol, "bongos_version": version, "writer_pid": 1, "mode": "host", "generation": 0 })).unwrap();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                // An event first: the client skips lines that are not its reply.
                writeln!(
                    writer,
                    "{}",
                    json!({ "message": "event", "event": { "event": "lanes-changed" } })
                )
                .unwrap();
                let result = answer(&request["command"]);
                writeln!(
                    writer,
                    "{}",
                    json!({ "message": "reply", "id": request["id"], "result": result })
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn a_request_over_the_real_socket_is_answered_and_a_refusal_is_exit_one() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("p1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        serve(listener, "9.9.9", |command| {
            if command["lanes"]["verb"] == "pause" {
                json!({ "refused": "build-1 is not a lane" })
            } else {
                json!({ "ok": { "message": "Stopping at the job boundary" } })
            }
        });
        let env = FakeSocketEnv {
            inner: RealEnv {
                program: PathBuf::from("/nonexistent"),
                bongos_version: "9.9.9".to_string(),
            },
            socket: path,
        };
        let stop = execute(&["lanes".to_string(), "stop".to_string()], &env);
        assert_eq!(
            (stop.code, stop.stdout.as_str()),
            (EXIT_DONE, "Stopping at the job boundary\n")
        );
        let pause = execute(
            &[
                "lanes".to_string(),
                "pause".to_string(),
                "build-1".to_string(),
            ],
            &env,
        );
        assert_eq!(
            (pause.code, pause.stderr.as_str()),
            (EXIT_REFUSED, "build-1 is not a lane\n")
        );
    }

    #[test]
    fn a_version_the_host_does_not_run_is_exit_four() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("p1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        serve(listener, "1.0.0", |_| json!({ "ok": null }));
        let env = FakeSocketEnv {
            inner: RealEnv {
                program: PathBuf::from("/nonexistent"),
                bongos_version: "2.0.0".to_string(),
            },
            socket: path,
        };
        let outcome = execute(&["lanes".to_string(), "stop".to_string()], &env);
        assert_eq!(outcome.code, EXIT_PROTOCOL);
        assert!(outcome.stderr.contains("bongos host stop"), "{outcome:?}");
    }

    #[test]
    fn a_stale_cli_with_an_old_protocol_is_exit_four() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("p1.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // The same dev version string on both sides; the host runs a newer protocol than the
        // shared constant the CLI says hello with.
        serve_protocol(
            listener,
            "0.1.0+stable",
            bongos_version::ENGINE_HOST_PROTOCOL + 1,
            |_| json!({ "ok": null }),
        );
        let env = FakeSocketEnv {
            inner: RealEnv {
                program: PathBuf::from("/nonexistent"),
                bongos_version: "0.1.0+stable".to_string(),
            },
            socket: path,
        };
        let outcome = execute(&["lanes".to_string(), "stop".to_string()], &env);
        assert_eq!(outcome.code, EXIT_PROTOCOL, "{outcome:?}");
    }

    /// The machine of two timers that fire at once: the real start of a host with `program`, the
    /// real socket, the settings and the project list replaced. Both check for a writer at the
    /// same moment, so both start a host.
    #[cfg(target_os = "linux")]
    struct TimerEnv {
        project: ProjectRef,
        program: PathBuf,
        log: PathBuf,
        both_checked: std::sync::Barrier,
    }

    #[cfg(target_os = "linux")]
    impl Machine for TimerEnv {
        fn lanes_enabled(&self) -> bool {
            true
        }
        fn pools_enabled(&self) -> bool {
            true
        }
        fn projects(&self) -> Result<Vec<ProjectRef>, String> {
            Ok(vec![self.project.clone()])
        }
        fn state_dir(&self) -> PathBuf {
            self.project.state.clone()
        }
        fn current_dir(&self) -> PathBuf {
            self.project.folder.clone()
        }
        fn work_enabled(&self) -> bool {
            true
        }
        fn project_repository_enabled(&self) -> bool {
            true
        }
        fn now(&self) -> String {
            NOW.to_string()
        }
        fn record_miss(&self, _: &str) -> Result<(), String> {
            panic!("no miss")
        }
        fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
            None
        }
        fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
            None
        }
        fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
            None
        }
        fn ask(&self, _question: &str) -> Option<String> {
            None
        }
        fn show(&self, _text: &str) -> bool {
            false
        }
        fn github_lanes_enabled(&self) -> bool {
            true
        }
        fn github_setup_headless(&self) -> bool {
            true
        }
        fn github_job_budget(&self) -> bool {
            true
        }
    }

    impl Writer for TimerEnv {
        fn writer(&self, project: &ProjectRef) -> Option<WriterInfo> {
            self.both_checked.wait();
            crate::lanes_cli::real::live_writer(project)
        }
        fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError> {
            Ok(Box::new(BlockingClient::connect(
                socket,
                "9.9.9",
                Duration::from_millis(1),
            )?))
        }
        fn start_host(
            &self,
            project: &ProjectRef,
            reason: &str,
            hand_over: bool,
        ) -> Result<WriterInfo, StartFailure> {
            crate::lanes_cli::real::start_host_process(
                &self.program,
                project,
                reason,
                hand_over,
                &self.log,
                Duration::from_secs(60),
                // A hang guard: the loser's host exits at once, and the winner may take a while
                // to announce itself on a loaded machine.
                Duration::from_secs(60),
            )
        }
        fn read_mode(&self, _: &ProjectRef, _: &[String]) -> Result<ReadOutput, String> {
            panic!("no read mode")
        }

        fn read_mode_input(
            &self,
            _project: &ProjectRef,
            _args: &[String],
            _input: &str,
        ) -> Result<ReadOutput, String> {
            Err("this program cannot hand a proof line to the read mode".to_string())
        }

        fn person_proof(
            &self,
            _project: &ProjectRef,
            _plan: &Value,
        ) -> Result<PersonProof, ProofFailure> {
            Err(ProofFailure::Refused(
                "Refused: no proof of a person (this program cannot acquire one).".to_string(),
            ))
        }
    }

    /// A stand-in for the app binary: the first one started wins the lock, announces itself in
    /// `host.json` and stays until `alive` is removed; any other exits at once, as a host refused
    /// by the lock does. It reads its start time from `/proc`, so it runs on Linux only.
    #[cfg(target_os = "linux")]
    const HOST_SCRIPT: &str = r#"#!/bin/sh
echo "$$" >> "@DIR@/starts"
if mkdir "@DIR@/lock" 2>/dev/null; then
  echo "$$" >> "@DIR@/hosts"
  start=$(awk '{print $22}' /proc/$$/stat)
  printf '{"pid":%s,"start_time":%s,"socket":"@DIR@/p1.sock","bongos_version":"0.0.0","mode":"host","started":"2026-01-02T03:04:05Z"}' "$$" "$start" > "@DIR@/state/host.json.tmp"
  mv "@DIR@/state/host.json.tmp" "@DIR@/state/host.json"
  while [ -e "@DIR@/alive" ]; do sleep 0.05; done
else
  exit 1
fi
"#;

    #[test]
    #[cfg(target_os = "linux")]
    fn two_scheduled_firings_with_no_writer_both_attach_to_one_host() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join("state")).unwrap();
        std::fs::write(root.join("alive"), "").unwrap();
        let script = root.join("host.sh");
        std::fs::write(
            &script,
            HOST_SCRIPT.replace("@DIR@", root.to_str().unwrap()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let listener = UnixListener::bind(root.join("p1.sock")).unwrap();
        serve(
            listener,
            "9.9.9",
            |_| json!({ "ok": { "message": "fired" } }),
        );

        let env = TimerEnv {
            project: ProjectRef {
                id: "p1".to_string(),
                name: "one".to_string(),
                folder: root.join("work"),
                state: root.join("state"),
                checkout: None,
            },
            program: script,
            log: root.join("host.log"),
            both_checked: std::sync::Barrier::new(2),
        };
        let args: Vec<String> = [
            "trigger",
            "fire",
            "nightly",
            "--scheduled",
            "--project",
            "p1",
        ]
        .map(str::to_string)
        .into();
        let outcomes: Vec<Outcome> = std::thread::scope(|scope| {
            let timers: Vec<_> = (0..2)
                .map(|_| scope.spawn(|| execute(&args, &env)))
                .collect();
            timers
                .into_iter()
                .map(|timer| timer.join().unwrap())
                .collect()
        });
        std::fs::remove_file(root.join("alive")).unwrap();

        for outcome in &outcomes {
            assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
            assert_eq!(outcome.stdout, "fired\n");
        }
        let hosts = std::fs::read_to_string(root.join("hosts")).unwrap();
        assert_eq!(hosts.lines().count(), 1, "one host took the lock: {hosts}");
    }

    /// The real connection with the machine's lookups replaced: a host writer on `socket`.
    struct FakeSocketEnv {
        inner: RealEnv,
        socket: PathBuf,
    }

    impl Machine for FakeSocketEnv {
        fn lanes_enabled(&self) -> bool {
            true
        }
        fn pools_enabled(&self) -> bool {
            true
        }
        fn projects(&self) -> Result<Vec<ProjectRef>, String> {
            Ok(vec![project("p1", "/work/one")])
        }
        fn state_dir(&self) -> PathBuf {
            PathBuf::from("/state")
        }
        fn current_dir(&self) -> PathBuf {
            PathBuf::from("/work/one")
        }
        fn work_enabled(&self) -> bool {
            true
        }
        fn project_repository_enabled(&self) -> bool {
            true
        }
        fn now(&self) -> String {
            NOW.to_string()
        }
        fn record_miss(&self, _: &str) -> Result<(), String> {
            panic!("no miss")
        }
        fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
            None
        }
        fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
            None
        }
        fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
            None
        }
        fn ask(&self, _question: &str) -> Option<String> {
            None
        }
        fn show(&self, _text: &str) -> bool {
            false
        }
        fn github_lanes_enabled(&self) -> bool {
            true
        }
        fn github_setup_headless(&self) -> bool {
            true
        }
        fn github_job_budget(&self) -> bool {
            true
        }
    }

    impl Writer for FakeSocketEnv {
        fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
            Some(WriterInfo {
                pid: 1,
                window: false,
                socket: Some(self.socket.clone()),
            })
        }
        fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError> {
            Ok(Box::new(BlockingClient::connect(
                socket,
                &self.inner.bongos_version,
                Duration::from_millis(1),
            )?))
        }
        fn start_host(&self, _: &ProjectRef, _: &str, _: bool) -> Result<WriterInfo, StartFailure> {
            panic!("no host starts")
        }
        fn read_mode(&self, _: &ProjectRef, _: &[String]) -> Result<ReadOutput, String> {
            panic!("no read mode")
        }

        fn read_mode_input(
            &self,
            _project: &ProjectRef,
            _args: &[String],
            _input: &str,
        ) -> Result<ReadOutput, String> {
            Err("this program cannot hand a proof line to the read mode".to_string())
        }

        fn person_proof(
            &self,
            _project: &ProjectRef,
            _plan: &Value,
        ) -> Result<PersonProof, ProofFailure> {
            Err(ProofFailure::Refused(
                "Refused: no proof of a person (this program cannot acquire one).".to_string(),
            ))
        }
    }
}

#[test]
fn profile_takes_project_after_the_verb() {
    let fake = Fake::new();
    let outcome = fake.run("profile verify --project p1 --json");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.log(),
        vec!["read_mode p1 profile verify --json".to_string()]
    );
    let fake = Fake::new();
    let outcome = fake.run("profile verify --project=p1");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(fake.log(), vec!["read_mode p1 profile verify".to_string()]);
}

// `bongos wait probe` reaches a live writer (a host or a window) as the extension command `wait`
// with the run, `--lane` or `--trigger` as its target, and prints the writer's answer.
#[test]
fn wait_probe_reaches_the_writer_with_its_target() {
    for writer in [host_writer(), window_writer()] {
        let fake = Fake::new()
            .with_writer(writer)
            .replying(|_| Ok(json!({ "message": "Run r1 no longer waits on the environment." })));
        let outcome = fake.run("wait probe r1");
        assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
        assert_eq!(
            outcome.stdout,
            "Run r1 no longer waits on the environment.\n"
        );
        fake.run("wait probe --lane build-2");
        fake.run("wait probe --trigger nightly");
        assert_eq!(
            fake.sent(),
            [
                json!({ "extension": { "namespace": "wait", "payload": { "verb": "probe_now", "target": { "run": "r1" } } } }),
                json!({ "extension": { "namespace": "wait", "payload": { "verb": "probe_now", "target": { "lane": "build-2" } } } }),
                json!({ "extension": { "namespace": "wait", "payload": { "verb": "probe_now", "target": { "trigger": "nightly" } } } }),
            ]
        );
        assert!(!fake.log().iter().any(|line| line.starts_with("start_host")));
    }
}

// With no writer, `bongos wait probe` starts a host as `bongos run` does and sends to it; the
// writer's refusal is printed with exit 1.
#[test]
fn wait_probe_with_no_writer_starts_a_host_and_passes_a_refusal_on() {
    let fake = Fake::new().replying(|_| {
        Err(RequestError::Refused(
            "Run r1 is not waiting on the environment.".to_string(),
        ))
    });
    let outcome = fake.run("wait probe r1");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(
        outcome.stderr,
        "Run r1 is not waiting on the environment.\n"
    );
    assert_eq!(
        fake.log(),
        [
            "start_host p1 bongos wait probe hand_over=false".to_string(),
            "connect /hosts/p1.sock".to_string(),
        ]
    );
}

// The target is one of a run, `--lane` and `--trigger`, and a lane must look like one.
#[test]
fn wait_probe_takes_exactly_one_target() {
    let fake = Fake::new().with_writer(host_writer());
    for words in [
        "wait probe",
        "wait probe r1 --lane build-1",
        "wait probe --lane build-1 --trigger nightly",
        "wait probe --lane build",
    ] {
        assert_eq!(fake.run(words).code, EXIT_USAGE, "{words}");
    }
    assert!(fake.sent().is_empty());
}

// `bongos wait answer` and `bongos decision accept|overturn` reach a live writer as the extension
// commands `wait` and `decision`, never naming a person, and print the writer's answer.
#[test]
fn wait_answer_and_decision_reach_the_writer_with_no_person() {
    for writer in [host_writer(), window_writer()] {
        let fake = Fake::new()
            .with_writer(writer)
            .replying(|_| Ok(json!({ "message": "Answered" })));
        let outcome = fake.run("wait answer r1 use the second store");
        assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
        assert_eq!(outcome.stdout, "Answered\n");
        assert_eq!(fake.run("decision accept d-1").code, EXIT_DONE);
        assert_eq!(fake.run("decision overturn d-2 postgres").code, EXIT_DONE);
        assert_eq!(
            fake.sent(),
            [
                json!({ "extension": { "namespace": "wait", "payload": { "verb": "answer", "run": "r1", "text": "use the second store" } } }),
                json!({ "extension": { "namespace": "decision", "payload": { "verb": "accept", "id": "d-1" } } }),
                json!({ "extension": { "namespace": "decision", "payload": { "verb": "overturn", "id": "d-2", "option": "postgres" } } }),
            ]
        );
        assert!(!fake.log().iter().any(|line| line.starts_with("start_host")));
    }
}

// With no writer they start a host as `bongos run` does; a missing answer or option is a usage
// error that sends nothing.
#[test]
fn wait_answer_and_decision_start_a_host_with_no_writer() {
    let fake = Fake::new().replying(|_| Ok(json!({ "message": "Accepted" })));
    assert_eq!(fake.run("decision accept d-1").code, EXIT_DONE);
    assert_eq!(
        fake.log(),
        [
            "start_host p1 bongos decision accept hand_over=false".to_string(),
            "connect /hosts/p1.sock".to_string(),
        ]
    );
    let fake = Fake::new().with_writer(host_writer());
    for words in ["wait answer r1", "decision overturn d-1", "decision accept"] {
        assert_eq!(fake.run(words).code, EXIT_USAGE, "{words}");
    }
    assert!(fake.sent().is_empty());
}

// `bongos wait answer --key` and `bongos wait unblock [--key] <run> [text...]` reach the writer as
// the `wait` extension command with the key and the answer only when given, and never a person.
#[test]
fn wait_answer_and_unblock_take_a_key_and_never_name_a_person() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Ok(json!({ "message": "Let the step go on" })));
    for words in [
        "wait answer --key build#1 r1 use nom",
        "wait unblock r1",
        "wait unblock --key build#2 r1 the plan deletes them",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
        assert_eq!(outcome.stdout, "Let the step go on\n");
    }
    assert_eq!(
        fake.sent(),
        [
            json!({ "extension": { "namespace": "wait", "payload": { "verb": "answer", "run": "r1", "key": "build#1", "text": "use nom" } } }),
            json!({ "extension": { "namespace": "wait", "payload": { "verb": "unblock", "run": "r1" } } }),
            json!({ "extension": { "namespace": "wait", "payload": { "verb": "unblock", "run": "r1", "key": "build#2", "text": "the plan deletes them" } } }),
        ]
    );
    for sent in fake.sent() {
        assert!(
            sent["extension"]["payload"].get("person").is_none(),
            "{sent}"
        );
    }
    // A run is needed.
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("wait unblock").code, EXIT_USAGE);
    assert!(fake.sent().is_empty());
}

// `bongos wait explain <item>` sends the item to the writer and prints its text; with `--json` it
// prints the structured answer instead.
#[test]
fn wait_explain_prints_the_text_or_the_json() {
    let reply = json!({
        "message": "Task one\n\nEnds at: a person\n",
        "explain": { "item": "task:t1", "waiting": true, "end": "Person" },
    });
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(move |_| Ok(reply.clone()));
    let text = fake.run("wait explain task:t1");
    assert_eq!(text.code, EXIT_DONE, "{text:?}");
    assert_eq!(text.stdout, "Task one\n\nEnds at: a person\n");
    let structured = fake.run("wait explain task:t1 --json");
    assert_eq!(structured.code, EXIT_DONE, "{structured:?}");
    let printed: Value = serde_json::from_str(&structured.stdout).unwrap();
    assert_eq!(
        printed,
        json!({ "item": "task:t1", "waiting": true, "end": "Person" })
    );
    let sent = json!({ "extension": { "namespace": "wait", "payload": { "verb": "explain", "item": "task:t1" } } });
    assert_eq!(fake.sent(), [sent.clone(), sent]);
}

// `bongos checks flaky` sends the verb and the project to the writer and prints its message as it
// is; `--json` asks for the document. The word needs no lanes switch: the writer says when the
// registry is off.
#[test]
fn checks_flaky_asks_the_writer_for_the_text_or_the_json() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Ok(json!({ "message": "check\tkey\nunit\ta" })));
    let text = fake.run("checks flaky");
    assert_eq!(text.code, EXIT_DONE, "{text:?}");
    assert_eq!(text.stdout, "check\tkey\nunit\ta\n");
    let structured = fake.run("checks flaky --json");
    assert_eq!(structured.code, EXIT_DONE, "{structured:?}");
    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    for (request, as_json) in sent.iter().zip([false, true]) {
        let payload = &request["extension"]["payload"];
        assert_eq!(request["extension"]["namespace"], "checks");
        assert_eq!(payload["verb"], "flaky");
        assert_eq!(payload["json"], as_json);
        assert!(payload["project"].is_string(), "{payload}");
    }
    assert_eq!(fake.run("checks nonsense").code, EXIT_USAGE);
}

#[cfg(unix)]
#[test]
fn the_projects_include_the_engines_started_from_a_checkout() {
    let state = tempfile::tempdir().unwrap();
    let state = state.path();
    let location = |id: &str, folder: &str, project_state: &str| {
        format!(
            "[[project]]\nid = \"{id}\"\nfolder = \"{folder}\"\nrepository = \"{folder}\"\n\
             working_copies = \"/w\"\nstate = \"{project_state}\"\nfiles = \"/f\"\n"
        )
    };
    std::fs::write(
        state.join("project-repositories.toml"),
        location("p1", "/projects/one", "/state/one"),
    )
    .unwrap();
    for (hex, id, folder) in [
        ("aaaaaaaaaaaa", "p2", "/runner/checkout"),
        ("bbbbbbbbbbbb", "p1", "/runner/again"),
    ] {
        let cache = state.join("engine-checkouts").join(hex);
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            cache.join("project-repositories.toml"),
            location(id, folder, &format!("/cache/{hex}/state")),
        )
        .unwrap();
    }
    let unreadable = state.join("engine-checkouts").join("cccccccccccc");
    std::fs::create_dir_all(&unreadable).unwrap();
    std::fs::write(unreadable.join("project-repositories.toml"), "not toml [").unwrap();

    let projects = crate::lanes_cli::real::machine_projects(state).unwrap();

    assert_eq!(
        projects,
        [
            ProjectRef {
                id: "p1".into(),
                name: "one".into(),
                folder: "/projects/one".into(),
                state: "/state/one".into(),
                checkout: None,
            },
            ProjectRef {
                id: "p2".into(),
                name: "checkout".into(),
                folder: "/runner/checkout".into(),
                state: "/cache/aaaaaaaaaaaa/state".into(),
                // Its checkout, so a later command reads the runner settings from it.
                checkout: Some("/runner/checkout".into()),
            },
        ]
    );
}

#[cfg(unix)]
#[test]
fn a_good_settings_read_is_kept_for_the_process() {
    use std::cell::Cell;
    use std::sync::OnceLock;

    let cell = OnceLock::new();
    let reads = Cell::new(0);
    let read = |value: Value| {
        let reads = &reads;
        move || {
            reads.set(reads.get() + 1);
            Some(value.clone())
        }
    };

    let first =
        crate::lanes_cli::real::cached_settings(&cell, read(json!({"lanes": {"enabled": false}})));
    let second =
        crate::lanes_cli::real::cached_settings(&cell, read(json!({"lanes": {"enabled": false}})));

    assert_eq!(first, json!({"lanes": {"enabled": false}}));
    assert_eq!(second, first);
    assert_eq!(reads.get(), 1, "the second call reads nothing");

    // A different file later does not replace the first.
    let third =
        crate::lanes_cli::real::cached_settings(&cell, read(json!({"lanes": {"enabled": true}})));
    assert_eq!(third, first);
    assert_eq!(reads.get(), 1);
}

#[cfg(unix)]
#[test]
fn a_failed_settings_read_is_never_kept() {
    use std::cell::Cell;
    use std::sync::OnceLock;

    let cell = OnceLock::new();
    let reads = Cell::new(0);
    let answer: Cell<Option<Value>> = Cell::new(None);
    let call = || {
        crate::lanes_cli::real::cached_settings(&cell, || {
            reads.set(reads.get() + 1);
            let value = answer.take();
            answer.set(value.clone());
            value
        })
    };

    // No file: Null, and the next call reads again.
    assert_eq!(call(), Value::Null);
    assert_eq!(call(), Value::Null);
    assert_eq!(
        reads.get(),
        2,
        "a missing or malformed file is read on each call"
    );
    assert!(cell.get().is_none());

    // The file appears: its value, then kept.
    answer.set(Some(json!({"work": {"enabled": false}})));
    assert_eq!(call(), json!({"work": {"enabled": false}}));
    assert_eq!(reads.get(), 3);
    assert_eq!(call(), json!({"work": {"enabled": false}}));
    assert_eq!(reads.get(), 3, "the good read is kept");

    // Gone again after a good read: the kept value stays.
    answer.set(None);
    assert_eq!(call(), json!({"work": {"enabled": false}}));
    assert_eq!(reads.get(), 3);
}

#[cfg(unix)]
#[test]
fn racing_first_settings_reads_agree_on_one_value() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, OnceLock};

    let cell = OnceLock::new();
    let barrier = Barrier::new(4);
    let reads = AtomicUsize::new(0);

    let values: Vec<Value> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    crate::lanes_cli::real::cached_settings(&cell, || {
                        // Every thread is inside its read before any sets the cell.
                        barrier.wait();
                        let number = reads.fetch_add(1, Ordering::SeqCst);
                        Some(json!({"read": number}))
                    })
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(reads.load(Ordering::SeqCst), 4);
    assert!(values.iter().all(|value| *value == values[0]), "{values:?}");
    assert_eq!(Some(&values[0]), cell.get());
}

fn checkout_info(path: &str, id: &str) -> CheckoutInfo {
    CheckoutInfo {
        path: PathBuf::from(path),
        id: id.to_string(),
    }
}

fn checkout_machine() -> Fake {
    let mut fake = Fake::new();
    fake.projects.clear();
    fake.cwd = PathBuf::from("/home/me");
    fake.checkouts = vec![checkout_info("/code/app", "app-id")];
    fake
}

#[test]
fn a_checkout_path_selects_a_checkout_project_with_nothing_registered() {
    let fake = checkout_machine();

    let project = select_project(Some("/code/app"), &fake).unwrap();

    assert_eq!(project.id, "app-id");
    assert_eq!(project.name, "app");
    assert_eq!(project.folder, PathBuf::from("/code/app"));
    assert_eq!(project.checkout, Some(PathBuf::from("/code/app")));
}

#[test]
fn a_relative_checkout_path_is_taken_from_the_current_directory() {
    let mut fake = checkout_machine();
    fake.cwd = PathBuf::from("/code");

    let project = select_project(Some("app"), &fake).unwrap();

    assert_eq!(project.id, "app-id");
}

#[test]
fn a_registered_folder_wins_over_a_checkout() {
    let mut fake = checkout_machine();
    fake.projects = vec![project("registered", "/code/app")];

    let project = select_project(Some("/code/app"), &fake).unwrap();

    assert_eq!(project.id, "registered");
    assert_eq!(project.checkout, None);
}

#[test]
fn a_directory_that_is_not_a_checkout_keeps_todays_texts() {
    let mut fake = checkout_machine();

    assert_eq!(
        select_project(Some("/code/other"), &fake),
        Err("no project is set up on this machine".to_string())
    );

    fake.projects = vec![project("p1", "/work/one")];
    let error = select_project(Some("/code/other"), &fake).unwrap_err();
    assert!(
        error.starts_with("no project /code/other; the projects are:"),
        "{error}"
    );
}

#[test]
fn a_checkout_project_keeps_its_state_in_the_checkout_cache() {
    let fake = checkout_machine();

    let project = select_project(Some("/code/app"), &fake).unwrap();

    assert_eq!(
        project.state,
        bongos_core::paths::checkout_cache_dir(Path::new("/state"), Path::new("/code/app"))
            .join("state")
    );
    assert_eq!(
        project.state,
        Path::new("/state")
            .join("engine-checkouts")
            .join(bongos_core::paths::project_hex("/code/app"))
            .join("state")
    );
}

#[test]
fn a_host_for_a_checkout_starts_with_the_checkout_path() {
    let fake = checkout_machine();
    let checkout = select_project(Some("/code/app"), &fake).unwrap();

    let args = crate::lanes_cli::real::engine_host_args(&checkout);
    assert_eq!(args, ["--engine-host", "--checkout", "/code/app"]);

    let registered = crate::lanes_cli::real::engine_host_args(&project("p1", "/work/one"));
    assert_eq!(registered, ["--engine-host", "p1"]);
}

#[test]
fn a_read_word_with_no_writer_for_a_checkout_is_refused() {
    let fake = checkout_machine();
    let refusal =
        "no engine runs for this checkout; start one with `lanes start --project <path>`\n";

    for words in [
        "lanes status --project /code/app",
        "lanes dry-run --project /code/app",
        "queue list --project /code/app",
        "profile --project /code/app",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert_eq!(outcome.stderr, refusal, "{words}");
    }
    assert_eq!(fake.log(), Vec::<String>::new());
}

#[test]
fn a_start_word_for_a_checkout_starts_a_host() {
    let fake = checkout_machine();

    let outcome = fake.run("lanes start --project /code/app");

    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    assert_eq!(
        fake.log()[0],
        "start_host app-id bongos lanes start hand_over=false"
    );
}

const GITHUB_VERBS: [&str; 16] = [
    "requirements",
    "status",
    "dispatch",
    "job",
    "finish",
    "prepare",
    "verify-job",
    "branch",
    "cache-key",
    "warm",
    "cache-budget",
    "cache-prune",
    "cache-place",
    "cache-fit",
    "release",
    "clear-pause",
];

#[test]
fn the_github_verbs_of_the_word_are_the_hosted_verbs() {
    assert_eq!(GITHUB_VERBS, bongos_hosted::github_words::VERBS);
}

#[test]
fn there_are_fourteen_words_and_the_usage_lists_each() {
    assert_eq!(WORDS.len(), 14);
    let usage = usage();
    for word in WORDS {
        assert!(is_lanes_word(Some(word)), "{word}");
        assert!(
            usage
                .lines()
                .any(|line| line.trim_start().starts_with(word)),
            "{word} is not in the usage:\n{usage}"
        );
    }
}

#[test]
fn the_github_word_is_refused_while_its_setting_is_off() {
    let mut fake = Fake::new();
    fake.github = false;
    for verb in GITHUB_VERBS {
        // `release` names its task, or it is a usage error first.
        let task = if verb == "release" { " t1" } else { "" };
        let outcome = fake.run(&format!("github {verb}{task}"));
        assert_eq!(outcome.code, EXIT_REFUSED, "{verb}");
        assert_eq!(outcome.stderr, format!("{GITHUB_OFF}\n"), "{verb}");
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
    // The other words do not look at the setting.
    assert_eq!(fake.run("lanes status").code, EXIT_DONE);
}

#[test]
fn the_github_lanes_default_is_the_one_of_default_json() {
    let defaults: Value =
        serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json"))
            .expect("default.json parses");
    assert_eq!(
        defaults["github_lanes"]["enabled"].as_bool(),
        Some(GITHUB_LANES_DEFAULT)
    );
}

#[test]
fn a_runner_engine_reads_its_settings_from_the_runner_settings_not_the_machine() {
    // The machine's settings file turns hosted lanes off; the profile's runner settings turn them
    // on, and they win.
    let mut fake = Fake::new();
    fake.github = false;
    fake.runner = Some(json!({ "github_lanes": { "enabled": true } }));
    assert_eq!(fake.run("github status").code, EXIT_DONE);

    // The other way round: runner settings that turn them off leave them off, whatever the
    // machine says.
    let mut fake = Fake::new();
    fake.runner = Some(json!({ "github_lanes": { "enabled": false } }));
    let outcome = fake.run("github status");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr, format!("{GITHUB_OFF}\n"));

    // Runner settings that do not name them keep their default, on as in `default.json`, though
    // the machine has them off.
    let mut fake = Fake::new();
    fake.github = false;
    fake.runner = Some(json!({ "lanes": { "reevaluate_interval": 2 } }));
    assert_eq!(fake.run("github status").code, EXIT_DONE);
    // A section they do not name keeps its default: lanes are on.
    assert_eq!(fake.run("lanes status").code, EXIT_DONE);

    // A section they turn off is off, though the machine has it on.
    fake.runner = Some(json!({ "lanes": { "enabled": false } }));
    let outcome = fake.run("lanes status");
    assert_eq!(outcome.code, EXIT_REFUSED);
    assert_eq!(outcome.stderr, format!("{LANES_OFF}\n"));
}

#[test]
fn the_runner_settings_are_those_of_the_one_profile_listing_the_label() {
    let profile = |name: &str, labels: &str, settings: &str| {
        (
            name.to_string(),
            format!("schema = 1\nname = \"{name}\"\n\n[runner]\nlabels = [{labels}]\n{settings}"),
        )
    };
    let runner = profile(
        "runner",
        "\"gh-linux\"",
        "\n[runner.settings.github_lanes]\nenabled = true\n\n[runner.settings.lanes]\nreevaluate_interval = 2\n",
    );
    let desk = profile("desk", "\"mac\"", "");
    let broken = (
        "broken".to_string(),
        "schema = 1\nname = \"x\"\nspeed = 3\n[runner]\nlabels = [\"gh-linux\"]\n".to_string(),
    );

    assert_eq!(
        runner_settings_of("gh-linux", &[desk.clone(), runner.clone(), broken]),
        Some(json!({ "github_lanes": { "enabled": true }, "lanes": { "reevaluate_interval": 2 } }))
    );
    // A label with no settings table: empty settings, every section at its default.
    assert_eq!(
        runner_settings_of("mac", &[desk.clone(), runner.clone()]),
        Some(json!({}))
    );
    // No profile, or several, list the label: none.
    assert_eq!(runner_settings_of("other", &[desk, runner.clone()]), None);
    let twin = profile("twin", "\"gh-linux\"", "");
    assert_eq!(runner_settings_of("gh-linux", &[runner, twin]), None);
    assert_eq!(runner_settings_of("gh-linux", &[]), None);
}

#[test]
fn the_github_verbs_with_no_writer_read_without_starting_a_host() {
    let fake = Fake::new();
    // `job`, `dispatch`, `verify-job`, `finish` and `branch` are process modes of their own: they
    // start the host (see below). `release` and `clear-pause` write through the host (see
    // `github_release_and_clear_pause_write_through_the_host`).
    let verbs: Vec<&str> = GITHUB_VERBS
        .into_iter()
        .filter(|verb| {
            !matches!(
                *verb,
                "job"
                    | "dispatch"
                    | "verify-job"
                    | "finish"
                    | "branch"
                    | "cache-key"
                    | "warm"
                    | "cache-budget"
                    | "cache-prune"
                    | "cache-place"
                    | "cache-fit"
                    | "release"
                    | "clear-pause"
            )
        })
        .collect();
    for verb in &verbs {
        let outcome = fake.run(&format!("github {verb}"));
        assert_eq!(outcome.code, EXIT_DONE, "{verb}");
    }
    assert_eq!(
        fake.log(),
        verbs
            .iter()
            .map(|verb| format!("read_mode p1 github {verb}"))
            .collect::<Vec<_>>()
    );
    let fake = Fake::new();
    fake.run("github requirements --json");
    assert_eq!(fake.log(), ["read_mode p1 github requirements --json"]);
}

#[test]
fn github_release_and_clear_pause_write_through_the_host() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("github release t1");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let outcome = fake.run("github clear-pause");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "release");
    assert_eq!(payload["task"], "t1");
    let (namespace, payload) = extension_of(&sent[1]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "clear-pause");
}

#[test]
fn github_clear_pause_sends_its_actor_and_reason() {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.vars = Some(std::collections::BTreeMap::from([(
        bongos_hosted_model::acted::AGENT_VARIABLE.to_string(),
        "helper".to_string(),
    )]));
    let outcome = fake.run("github clear-pause --reason limits-reset");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["actor"], json!({ "by": "agent", "name": "helper" }));
    assert_eq!(payload["reason"], "limits-reset");
    let mut fake = Fake::new().with_writer(host_writer());
    fake.vars = Some(std::collections::BTreeMap::new());
    let bare = fake.run("github clear-pause");
    assert_eq!(bare.code, EXIT_DONE, "{bare:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["actor"], json!({ "by": "command_line" }));
    assert!(payload.get("reason").is_none(), "{payload}");
}

#[test]
fn github_release_sends_its_task_actor_and_reason() {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.vars = Some(std::collections::BTreeMap::from([(
        bongos_hosted_model::acted::AGENT_VARIABLE.to_string(),
        "helper".to_string(),
    )]));
    let outcome = fake.run("github release t1 --reason fixed-by-hand");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["verb"], "release");
    assert_eq!(payload["task"], "t1");
    assert_eq!(payload["actor"], json!({ "by": "agent", "name": "helper" }));
    assert_eq!(payload["reason"], "fixed-by-hand");
    let mut fake = Fake::new().with_writer(host_writer());
    fake.vars = Some(std::collections::BTreeMap::new());
    let bare = fake.run("github release t1");
    assert_eq!(bare.code, EXIT_DONE, "{bare:?}");
    let sent = fake.sent();
    let (_, payload) = extension_of(&sent[0]);
    assert_eq!(payload["task"], "t1");
    assert_eq!(payload["actor"], json!({ "by": "command_line" }));
    assert!(payload.get("reason").is_none(), "{payload}");
}

#[test]
fn a_bare_github_release_is_a_usage_error_that_asks_nothing() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("github release");
    assert_eq!(outcome.code, EXIT_USAGE, "{outcome:?}");
    assert!(fake.sent().is_empty(), "{:?}", fake.sent());
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn a_refusal_of_the_host_to_release_or_clear_exits_one_with_its_text() {
    let fake = Fake::new()
        .with_writer(host_writer())
        .replying(|_| Err(RequestError::Refused("task t1 is not halted".to_string())));
    let outcome = fake.run("github release t1");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert!(
        outcome.stderr.contains("task t1 is not halted"),
        "{outcome:?}"
    );
}

#[test]
fn github_help_lists_release_and_clear_pause() {
    let help = LanesCli::command()
        .find_subcommand_mut("github")
        .unwrap()
        .render_help()
        .to_string();
    assert!(help.contains("release"), "{help}");
    assert!(help.contains("clear-pause"), "{help}");
}

#[test]
fn a_host_that_outlasts_the_drain_is_stopped_at_once_and_a_good_command_stays_good() {
    // A window holds the writer, so the command starts a host and stops it afterwards. The first
    // wait (the drain) runs out; the wait after the immediate stop finds the host gone.
    let fake = Fake::new()
        .with_writer(window_writer())
        .with_gone_answers(&[false, true]);
    let outcome = fake.run("github dispatch");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("warning"), "{}", outcome.stderr);
    assert!(fake.kills.borrow().is_empty());
    let sent = fake.sent().iter().map(Value::to_string).collect::<Vec<_>>();
    let stops = sent.iter().filter(|text| text.contains("\"stop\"")).count();
    assert_eq!(stops, 2, "{sent:?}");
    assert!(sent[2].contains("\"at_job_boundary\":false"), "{sent:?}");
}

#[test]
fn a_host_that_will_not_stop_is_killed_and_a_good_command_stays_good() {
    let fake = Fake::new()
        .with_writer(window_writer())
        .with_gone_answers(&[false, false]);
    let outcome = fake.run("github dispatch");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    assert!(outcome.stderr.contains("killed"), "{}", outcome.stderr);
    assert_eq!(*fake.kills.borrow(), vec![22]);
}

#[test]
fn a_failed_command_keeps_its_own_failure_when_the_host_outlasts_the_drain() {
    let fake = Fake::new()
        .with_writer(window_writer())
        .with_gone_answers(&[false, true])
        .replying(|command| {
            if command.to_string().contains("github") {
                Err(RequestError::Refused("no pass today".to_string()))
            } else {
                Ok(json!({ "message": "ok" }))
            }
        });
    let outcome = fake.run("github dispatch");
    assert_ne!(outcome.code, EXIT_DONE);
    assert!(
        outcome.stderr.contains("no pass today"),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("warning"), "{}", outcome.stderr);
}

#[test]
fn github_requirements_and_status_go_to_the_writer_as_the_github_command() {
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("github requirements --json").code, EXIT_DONE);
    assert_eq!(fake.run("github status").code, EXIT_DONE);
    assert_eq!(fake.run("github prepare").code, EXIT_DONE);
    let sent = fake.sent();
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "requirements");
    assert_eq!(payload["json"], true);
    assert_eq!(extension_of(&sent[1]).1["verb"], "status");
    assert_eq!(extension_of(&sent[2]).1["verb"], "prepare");
}

#[test]
fn github_dispatch_sends_one_pass_to_a_live_writer_and_leaves_it_running() {
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("github dispatch --report").code, EXIT_DONE);
    assert_eq!(fake.run("github dispatch").code, EXIT_DONE);
    let sent = fake.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "dispatch");
    assert_eq!(payload["report"], true);
    assert_eq!(extension_of(&sent[1]).1["report"], false);
    assert!(
        !fake.log().iter().any(|line| line.starts_with("start_host")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_dispatch_with_no_writer_starts_a_host_for_the_pass() {
    let fake = Fake::new();
    fake.run("github dispatch");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github dispatch hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_dispatch_refuses_an_unknown_argument_and_starts_nothing() {
    let fake = Fake::new();
    let outcome = fake.run("github dispatch --now");
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--report"), "{}", outcome.stderr);
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn github_verify_job_needs_a_nonce_and_starts_nothing_without_one() {
    let fake = Fake::new();
    let outcome = fake.run("github verify-job");
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--nonce"), "{}", outcome.stderr);
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn github_verify_job_sends_its_nonce_to_a_live_writer() {
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("github verify-job --nonce n65").code, EXIT_DONE);
    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "verify-job");
    assert_eq!(payload["nonce"], "n65");
}

#[test]
fn github_verify_job_with_no_writer_starts_a_host_for_the_job() {
    let fake = Fake::new();
    fake.run("github verify-job --nonce n65");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github verify-job hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_cache_key_needs_a_profile_and_starts_nothing_without_one() {
    let fake = Fake::new();
    let outcome = fake.run("github cache-key");
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--profile"), "{}", outcome.stderr);
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

const CACHE_TOKEN: &str = "s3cr3t-app-token";

/// The engine host's answer to `cache-key` for one keyed cache over `crates` in `owner/app`.
fn cache_key_answer() -> Value {
    use bongos_hosted::cache_words::{KeyRequest, KeyedCacheRequest, WarmRepository};
    let request = KeyRequest {
        profile: "ci".into(),
        warm: Ok(WarmRepository {
            name: "app".into(),
            url: "https://github.com/owner/app.git".into(),
            token: "APP_TOKEN".into(),
        }),
        caches: vec![KeyedCacheRequest {
            name: "cargo".into(),
            key_files: Vec::new(),
            key_files_in: vec!["crates".into()],
            restore: vec!["bongos.ci.cargo.".into()],
            ..KeyedCacheRequest::default()
        }],
        quota_bytes: 0,
        write_roots: None,
    };
    json!({ "request": serde_json::to_value(request).unwrap() })
}

/// A machine whose writer answers `cache-key` with `answer`, whose environment holds the app
/// token and an output file in `dir`, and whose provider has the `crates` tree.
fn cache_key_fake(dir: &Path, answer: Result<Value, RequestError>) -> Fake {
    let forge = bongos_forge::FakeForge::new();
    forge.default_repo_view(Ok(bongos_forge::RepoInfo {
        default_branch: "trunk".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    forge.set_tree(vec![bongos_forge::TreeBlob {
        path: "crates/a.rs".into(),
        sha: "sha-a".into(),
    }]);
    let mut fake = Fake::new().with_writer(host_writer()).replying(move |_| {
        answer
            .clone()
            .map(|answer| json!({ "message": answer.to_string() }))
    });
    fake.vars = Some(std::collections::BTreeMap::from([
        ("APP_TOKEN".to_string(), CACHE_TOKEN.to_string()),
        (
            "GITHUB_OUTPUT".to_string(),
            dir.join("output").display().to_string(),
        ),
    ]));
    fake.forge = Some(forge);
    fake
}

#[test]
fn github_cache_key_reads_the_tree_and_writes_outputs_with_its_own_environment() {
    let dir = tempfile::tempdir().unwrap();
    let fake = cache_key_fake(dir.path(), Ok(cache_key_answer()));
    let outcome = fake.run("github cache-key --profile ci");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    // The host is asked for the profile only: no token and no output path go to it.
    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "cache-key");
    assert_eq!(payload["profile"], "ci");
    let sent_text = format!("{sent:?}");
    assert!(!sent_text.contains(CACHE_TOKEN), "{sent_text}");
    assert!(!sent_text.contains("output"), "{sent_text}");
    // This process read the tree with the token of its own environment and wrote its own file.
    let forge = fake.forge.as_ref().unwrap();
    let calls = forge.calls();
    let methods: Vec<&str> = calls.iter().map(|call| call.method).collect();
    assert_eq!(methods, ["repo_view", "tree"]);
    assert!(
        calls
            .iter()
            .all(|call| call.had_token && call.args[0] == "owner/app"),
        "{calls:?}"
    );
    let written = std::fs::read_to_string(dir.path().join("output")).unwrap();
    let key = bongos_hosted_model::cache_key::key("ci", "cargo", [("crates/a.rs", "sha-a")]);
    assert!(written.starts_with(&format!("key-0={key}\n")), "{written}");
    assert!(outcome.stdout.contains(&key), "{outcome:?}");
    for text in [&written, &outcome.stdout, &outcome.stderr] {
        assert!(!text.contains(CACHE_TOKEN), "{text}");
    }
}

#[test]
fn github_cache_key_a_plan_that_does_not_load_writes_nothing_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let fake = cache_key_fake(dir.path(), Ok(json!({ "plan_error": "profile.toml: bad" })));
    let outcome = fake.run("github cache-key --profile ci");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert!(
        outcome.stdout.contains("plan could not be loaded"),
        "{outcome:?}"
    );
    assert!(!dir.path().join("output").exists());
    assert!(fake.forge.as_ref().unwrap().calls().is_empty());
}

#[test]
fn github_cache_key_a_refusal_or_an_unreadable_answer_exits_non_zero_with_nothing_written() {
    let dir = tempfile::tempdir().unwrap();
    let refused = cache_key_fake(
        dir.path(),
        Err(RequestError::Refused("refused: in a transaction".into())),
    );
    let outcome = refused.run("github cache-key --profile ci");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert!(refused.forge.as_ref().unwrap().calls().is_empty());
    assert!(!dir.path().join("output").exists());

    let other = Fake::new().with_writer(host_writer());
    let outcome = other.run("github cache-key --profile ci");
    assert_eq!(outcome.code, EXIT_PROTOCOL, "{outcome:?}");
    assert!(outcome.stderr.contains("not JSON"), "{outcome:?}");
}

#[test]
fn github_cache_key_with_no_writer_starts_a_host() {
    let fake = Fake::new();
    fake.run("github cache-key --profile ci");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github cache-key hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_cache_budget_and_prune_need_a_profile_and_start_nothing_without_one() {
    for word in ["cache-budget", "cache-prune"] {
        let fake = Fake::new();
        let outcome = fake.run(&format!("github {word}"));
        assert_eq!(outcome.code, EXIT_USAGE, "{word}");
        assert!(outcome.stderr.contains("--profile"), "{}", outcome.stderr);
        assert!(fake.log().is_empty(), "{:?}", fake.log());
    }
}

#[test]
fn github_cache_budget_and_prune_ask_the_host_for_the_profile_and_exit_zero() {
    for word in ["cache-budget", "cache-prune"] {
        let dir = tempfile::tempdir().unwrap();
        let mut fake = cache_key_fake(dir.path(), Ok(cache_key_answer()));
        fake.vars
            .as_mut()
            .unwrap()
            .insert("GITHUB_REPOSITORY".to_string(), "owner/app".to_string());
        let outcome = fake.run(&format!("github {word} --profile ci"));
        assert_eq!(outcome.code, EXIT_DONE, "{word}: {outcome:?}");
        let sent = fake.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let (_, payload) = extension_of(&sent[0]);
        assert_eq!(payload["verb"], word);
        assert_eq!(payload["profile"], "ci");
        let written = std::fs::read_to_string(dir.path().join("output")).unwrap_or_default();
        if word == "cache-budget" {
            assert_eq!(written, "save-0=true\n");
        } else {
            assert!(written.is_empty(), "{written}");
        }
    }
}

#[test]
fn github_warm_needs_a_profile_and_a_phase_and_starts_nothing_without_them() {
    for words in [
        "github warm",
        "github warm --profile ci",
        "github warm --phase build",
        "github warm --profile ci --phase nap",
    ] {
        let fake = Fake::new();
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_USAGE, "{words}");
        assert!(
            outcome.stderr.contains("--p"),
            "{words}: {}",
            outcome.stderr
        );
        assert!(fake.log().is_empty(), "{words}: {:?}", fake.log());
    }
}

/// A machine whose writer answers `warm` with `answer`, whose environment holds a token and an
/// output file in `dir`.
fn warm_fake(dir: &Path, answer: Result<Value, RequestError>) -> Fake {
    let mut fake = Fake::new().with_writer(host_writer()).replying(move |_| {
        answer
            .clone()
            .map(|answer| json!({ "message": answer.to_string() }))
    });
    fake.vars = Some(std::collections::BTreeMap::from([
        ("APP_TOKEN".to_string(), CACHE_TOKEN.to_string()),
        (
            "GITHUB_OUTPUT".to_string(),
            dir.join("output").display().to_string(),
        ),
    ]));
    fake
}

#[test]
fn github_warm_asks_the_host_for_the_profile_alone_and_fails_on_a_plan_that_does_not_load() {
    let dir = tempfile::tempdir().unwrap();
    let fake = warm_fake(dir.path(), Ok(json!({ "plan_error": "profile.toml: bad" })));
    let outcome = fake.run("github warm --profile ci --phase checkout");
    assert_ne!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert!(
        outcome.stderr.contains("plan could not be loaded"),
        "{outcome:?}"
    );
    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "warm");
    assert_eq!(payload["profile"], "ci");
    let sent_text = format!("{sent:?}");
    assert!(!sent_text.contains(CACHE_TOKEN), "{sent_text}");
    assert!(!sent_text.contains("output"), "{sent_text}");
    assert!(!dir.path().join("output").exists());
}

#[test]
fn github_warm_a_refusal_or_an_unreadable_answer_exits_non_zero_with_nothing_written() {
    let dir = tempfile::tempdir().unwrap();
    let refused = warm_fake(
        dir.path(),
        Err(RequestError::Refused("refused: in a transaction".into())),
    );
    let outcome = refused.run("github warm --profile ci --phase build");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert!(!dir.path().join("output").exists());

    let other = Fake::new().with_writer(host_writer());
    let outcome = other.run("github warm --profile ci --phase checkout");
    assert_eq!(outcome.code, EXIT_PROTOCOL, "{outcome:?}");
    assert!(outcome.stderr.contains("not JSON"), "{outcome:?}");
}

#[test]
fn github_warm_with_no_writer_starts_a_host() {
    let fake = Fake::new();
    fake.run("github warm --profile ci --phase checkout");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github warm hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_warm_parses_with_the_project_profile_and_phase() {
    let args = std::iter::once("bongos")
        .chain("github warm --project /p --profile ci --phase build".split_whitespace());
    let parsed = LanesCli::try_parse_from(args).unwrap();
    assert_eq!(parsed.project.as_deref(), Some("/p"));
    let Word::Github {
        verb: GithubWord::Warm { args },
    } = parsed.word
    else {
        panic!("not a warm word");
    };
    assert_eq!(args, ["--profile", "ci", "--phase", "build"]);
}

#[test]
fn github_cache_key_parses_with_the_project_and_profile() {
    let args = std::iter::once("bongos")
        .chain("github cache-key --project /p --profile ci".split_whitespace());
    let parsed = LanesCli::try_parse_from(args).unwrap();
    assert_eq!(parsed.project.as_deref(), Some("/p"));
    let Word::Github {
        verb: GithubWord::CacheKey { args },
    } = parsed.word
    else {
        panic!("not a cache key");
    };
    assert_eq!(args, ["--profile", "ci"]);
}

#[test]
fn github_finish_sends_the_give_back_to_a_live_writer_and_leaves_it_running() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("github finish --kind build --class usage-limit --until 1700");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (namespace, payload) = extension_of(&sent[0]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["verb"], "give-back");
    assert_eq!(payload["caller"], "finish");
    assert_eq!(payload["kind"], "build");
    assert_eq!(payload["outcome"], "usage-limit");
    assert_eq!(payload["until"], 1700);
    assert!(
        !fake.log().iter().any(|line| line.starts_with("start_host")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn the_give_back_and_prepare_wait_past_the_write_budget_for_their_answer() {
    // A give-back's release waits for a slot of the remote's write budget (a sliding minute)
    // after the job's own writes: the plain answer timeout gave up on it and sent it again.
    let fake = Fake::new().with_writer(host_writer());
    assert_eq!(fake.run("github finish --kind build").code, EXIT_DONE);
    assert_eq!(fake.run("github prepare").code, EXIT_DONE);
    assert_eq!(fake.run("github status").code, EXIT_DONE);
    let timeouts = fake.timeouts();
    assert_eq!(timeouts[0], SLOW_ANSWER_TIMEOUT);
    assert_eq!(timeouts[1], SLOW_ANSWER_TIMEOUT);
    assert_eq!(timeouts[2], ANSWER_TIMEOUT);
    assert!(SLOW_ANSWER_TIMEOUT > std::time::Duration::from_secs(60));
    assert_eq!(
        answer_timeout(&CliCommand::Lanes {
            verb: LanesVerb::Status,
            payload: json!({}),
        }),
        ANSWER_TIMEOUT
    );
}

/// The line the writer reads for the one command `words` sends to a live writer.
fn wire_of(words: &str) -> String {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run(words);
    assert_eq!(outcome.code, EXIT_DONE, "{words}: {outcome:?}");
    let sent = fake.sent();
    assert_eq!(sent.len(), 1, "{words}: {sent:?}");
    serde_json::to_string(&sent[0]).unwrap()
}

#[test]
fn lanes_start_sends_the_bytes_it_always_sent() {
    assert_eq!(
        wire_of("lanes start --max-jobs 3 --unattended on"),
        r#"{"lanes":{"verb":"start","payload":{"until":null,"max_jobs":3,"within":null,"unattended":"on","only_kind":null}}}"#
    );
}

#[test]
fn host_stop_sends_the_bytes_it_always_sent() {
    assert_eq!(
        wire_of("host stop"),
        r#"{"host":{"stop":{"at_job_boundary":true}}}"#
    );
    assert_eq!(
        wire_of("host stop --now"),
        r#"{"host":{"stop":{"at_job_boundary":false}}}"#
    );
    assert_eq!(wire_of("host status"), r#"{"host":"status"}"#);
}

#[test]
fn run_sends_the_bytes_it_always_sent() {
    assert_eq!(
        wire_of("run build --task t1"),
        r#"{"workflow":{"verb":"start","payload":{"task_id":"t1","workflow":"build","queue":false,"unattended":null}}}"#
    );
}

#[test]
fn a_trigger_extension_sends_the_bytes_it_always_sent() {
    assert_eq!(
        wire_of("trigger fire nightly"),
        r#"{"extension":{"namespace":"trigger","payload":{"name":"nightly","scheduled":false,"verb":"fire"}}}"#
    );
}

#[test]
fn each_command_waits_for_its_answer_as_long_as_it_always_did() {
    let extension = |namespace: &str, verb: &str| {
        CliCommand::extension(namespace, json!({ "verb": verb, "caller": "finish" }))
    };
    // A hand over plans and runs against the remote's state, whatever its verb.
    assert_eq!(
        answer_timeout(&extension("authority-handoff", "statement")),
        SLOW_ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&extension("authority-handoff", "run")),
        SLOW_ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&CliCommand::extension("authority-handoff", json!({}))),
        SLOW_ANSWER_TIMEOUT
    );
    // A `github` command waits as long as its request says.
    let give_back = GithubRequest::GiveBack {
        kind: None,
        caller: "finish".to_string(),
        outcome: "runner-lost".to_string(),
        until: None,
        order: Default::default(),
    };
    assert_eq!(give_back.answer_timeout(), SLOW_ANSWER_TIMEOUT);
    assert_eq!(GithubRequest::Prepare.answer_timeout(), SLOW_ANSWER_TIMEOUT);
    let branch = GithubRequest::Branch {
        request: "f0".to_string(),
        round: 1,
        index: 0,
    };
    assert_eq!(
        branch.answer_timeout(),
        github_branch::BRANCH_ANSWER_TIMEOUT
    );
    assert_eq!(
        GithubRequest::Status { json: false }.answer_timeout(),
        ANSWER_TIMEOUT
    );
    // The verb only counts in the namespace that names it.
    assert_eq!(
        answer_timeout(&extension("trigger", "prepare")),
        ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&extension("trigger", "branch")),
        ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&CliCommand::extension("github", json!({}))),
        ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&CliCommand::Workflow {
            verb: CliWorkflowVerb::Start,
            payload: json!({ "verb": "prepare" }),
        }),
        ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&CliCommand::Lanes {
            verb: LanesVerb::Start,
            payload: json!({}),
        }),
        ANSWER_TIMEOUT
    );
    assert_eq!(
        answer_timeout(&CliCommand::Host(HostCtl::Status)),
        ANSWER_TIMEOUT
    );
}

/// The answer timeout of the `github` request of wire verb `verb` (with its other fields
/// filled in), as the command line waits for it.
fn github_verb(verb: &str) -> std::time::Duration {
    let mut payload = match verb {
        "verify-job" => json!({ "nonce": "n0" }),
        "status" => json!({ "json": false }),
        "dispatch" => json!({ "report": false }),
        "progress" | "healing" | "planned-pick" | "evidence-write" => json!({ "kind": "build" }),
        "run-live" => json!({ "run": "1" }),
        "warm" | "cache-key" | "cache-budget" | "cache-prune" | "cache-place" | "cache-fit" => {
            json!({ "profile": "linux" })
        }
        "firing" => json!({ "firing": "f1" }),
        "release" => json!({ "task": "t1" }),
        _ => json!({}),
    };
    payload["verb"] = json!(verb);
    let request: GithubRequest = serde_json::from_value(payload).unwrap();
    assert_eq!(request.verb().as_str(), verb);
    request.answer_timeout()
}

#[test]
fn the_verify_job_and_preflight_wait_as_long_as_a_job_may_run() {
    // `verify-job` runs the profile's install steps inside the one request.
    let limit = std::time::Duration::from_secs(
        u64::from(
            bongos_hosted_model::HostedSettings::default()
                .timing
                .provider_job_limit_minutes,
        ) * 60,
    );
    for verb in ["verify-job", "preflight"] {
        assert!(github_verb(verb) >= limit, "{verb}");
    }
}

#[test]
fn the_quick_github_verbs_keep_the_short_answer_timeout() {
    for verb in [
        "status",
        "progress",
        "cancel-check",
        "healing",
        "run-live",
        "planned-pick",
    ] {
        assert_eq!(github_verb(verb), ANSWER_TIMEOUT, "{verb}");
    }
}

#[test]
fn the_github_verbs_that_do_real_work_wait_past_the_short_timeout() {
    for verb in [
        "dispatch",
        "warm",
        "cache-key",
        "cache-budget",
        "cache-prune",
        "cache-place",
        "cache-fit",
        "evidence-write",
        "firing",
        "release",
        "clear-pause",
    ] {
        assert!(github_verb(verb) > ANSWER_TIMEOUT, "{verb}");
    }
}

/// A host on a unix socket that welcomes every connection, counts the requests it reads, and
/// answers the first one only when released.
#[cfg(unix)]
struct SilentHost {
    requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    seen: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

#[cfg(unix)]
fn silent_host(socket: &Path) -> SilentHost {
    use std::io::{BufRead as _, Write as _};
    use std::sync::atomic::Ordering;
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen_tx, seen) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Arc::new(std::sync::Mutex::new(release_rx));
    let counted = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let counted = counted.clone();
            let seen_tx = seen_tx.clone();
            let release_rx = release_rx.clone();
            std::thread::spawn(move || {
                let mut writer = stream.try_clone().unwrap();
                let mut reader = std::io::BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let welcome = json!({
                    "message": "welcome", "protocol": 1, "bongos_version": "test",
                    "writer_pid": 1, "mode": "host", "generation": 0
                });
                writeln!(writer, "{welcome}").unwrap();
                line.clear();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    counted.fetch_add(1, Ordering::SeqCst);
                    seen_tx.send(()).ok();
                    let released = release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(30));
                    if released.is_err() {
                        return;
                    }
                    let reply = json!({
                        "message": "reply", "id": request["id"], "result": { "ok": {} }
                    });
                    if writeln!(writer, "{reply}").is_err() {
                        return;
                    }
                    line.clear();
                }
            });
        }
    });
    SilentHost {
        requests,
        seen,
        release,
    }
}

#[cfg(unix)]
#[test]
fn a_request_the_host_has_not_answered_is_not_sent_again_and_the_error_names_it() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("host.sock");
    let host = silent_host(&socket);
    let session = crate::lanes_cli::with_answer_timeout(
        bongos_engine_protocol::client::BlockingClient::connect(
            &socket,
            "test",
            std::time::Duration::from_secs(3),
        )
        .unwrap(),
        std::time::Duration::from_secs(1),
    );
    let error = session
        .request(
            &CliCommand::extension("github", json!({ "verb": "verify-job" })),
            std::time::Duration::from_secs(600),
        )
        .unwrap_err();
    host.seen
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    // The host answers only now, after the client's wait has ended.
    host.release.send(()).ok();
    assert_eq!(host.requests.load(Ordering::SeqCst), 1);
    let RequestError::Unreachable(text) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        text,
        "the engine host did not answer github verify-job within 1 s (the request may still be running)"
    );
}

#[test]
fn github_finish_replaces_a_wedged_live_writer_instead_of_attaching_to_it() {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.wedged = true;
    let outcome = fake.run("github finish --kind build");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    assert_eq!(fake.probes.borrow().len(), 1);
    assert!(fake.probes.borrow()[0] < ANSWER_TIMEOUT * 6);
    let stop_now = serde_json::to_value(CliCommand::Host(HostCtl::Stop {
        at_job_boundary: false,
    }))
    .unwrap();
    let sent = fake.sent();
    let forced = sent.iter().position(|command| *command == stop_now);
    let given_back = sent
        .iter()
        .position(|command| command["extension"]["payload"]["verb"] == "give-back");
    assert!(forced.is_some() && given_back > forced, "{sent:?}");
    // The forced stop is not waited out (the fake writer never goes), so it is killed.
    assert_eq!(fake.kills.borrow().first(), Some(&11));
    let started = fake
        .log()
        .iter()
        .position(|line| line.starts_with("start_host p1 bongos github finish hand_over=false"));
    assert!(started.is_some(), "{:?}", fake.log());
}

#[test]
fn a_github_command_other_than_finish_does_not_probe_a_live_writer() {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.wedged = true;
    fake.run("github evidence run-7");
    assert!(fake.probes.borrow().is_empty(), "{:?}", fake.probes);
    assert!(fake.kills.borrow().is_empty());
    assert!(
        !fake.log().iter().any(|line| line.starts_with("start_host")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_finish_attaches_to_a_live_writer_that_answers_its_probe() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("github finish --kind build");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    assert_eq!(fake.probes.borrow().len(), 1);
    assert!(fake.kills.borrow().is_empty());
    assert_eq!(fake.sent().len(), 1, "{:?}", fake.sent());
    assert!(
        !fake.log().iter().any(|line| line.starts_with("start_host")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_finish_with_no_writer_starts_a_host_for_the_give_back() {
    // The job's own host has stopped when the workflow's finish step runs.
    let fake = Fake::new();
    fake.run("github finish");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github finish hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_finish_refuses_an_unknown_class_and_starts_nothing() {
    let fake = Fake::new();
    for args in ["--class lost", "--until soon", "--kind", "--now"] {
        let outcome = fake.run(&format!("github finish {args}"));
        assert_eq!(outcome.code, EXIT_USAGE, "{args}");
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn github_branch_needs_its_three_values_and_starts_nothing_without_them() {
    let fake = Fake::new();
    for args in [
        "",
        "--request f0123456789abcdef0123",
        "--request f0123456789abcdef0123 --round 1",
        "--round 1 --index 0",
    ] {
        let outcome = fake.run(&format!("github branch {args}"));
        assert_eq!(outcome.code, EXIT_USAGE, "{args}");
        assert!(
            outcome.stderr.contains("--index <index>"),
            "{}",
            outcome.stderr
        );
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn github_branch_prepares_the_writer_then_sends_the_branch() {
    let fake = Fake::new().with_writer(host_writer());
    let outcome = fake.run("github branch --request f0123456789abcdef0123 --round 2 --index 3");
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    let sent = fake.sent();
    assert_eq!(sent.len(), 3, "{sent:?}");
    let verbs: Vec<Value> = sent
        .iter()
        .map(|command| extension_of(command).1["verb"].clone())
        .collect();
    assert_eq!(
        verbs,
        [json!("prepare"), json!("preflight"), json!("branch")]
    );
    let (namespace, payload) = extension_of(&sent[2]);
    assert_eq!(namespace, "github");
    assert_eq!(payload["request"], "f0123456789abcdef0123");
    assert_eq!(payload["round"], 2);
    assert_eq!(payload["index"], 3);
    // The answer outlasts the longest branch job, so a node at its full limit is answered.
    let timeouts = fake.timeouts();
    assert!(timeouts[2] > std::time::Duration::from_secs(152 * 60));
    let longest = bongos_hosted_model::HostedSettings::default()
        .timing
        .provider_job_limit_minutes;
    assert_eq!(u64::from(longest), github_branch::BRANCH_JOB_LIMIT_MINUTES);
    assert!(timeouts[2] > std::time::Duration::from_secs(u64::from(longest) * 60));
    assert!(
        !fake.log().iter().any(|line| line.starts_with("start_host")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_branch_with_no_writer_starts_a_host_for_the_branch() {
    let fake = Fake::new();
    fake.run("github branch --request f0123456789abcdef0123 --round 1 --index 0");
    assert!(
        fake.log()[0].starts_with("start_host p1 bongos github branch hand_over=false"),
        "{:?}",
        fake.log()
    );
}

#[test]
fn github_job_needs_a_kind_and_starts_nothing_without_one() {
    let fake = Fake::new();
    let outcome = fake.run("github job");
    assert_eq!(outcome.code, EXIT_USAGE);
    assert!(outcome.stderr.contains("--kind"), "{}", outcome.stderr);
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

/// The shapes the generated workflow files call (`github dispatch --project`, `github job
/// --project --kind [--firing]` and a bare `github finish`) are all accepted by the word.
#[test]
fn the_generated_workflows_command_shapes_parse() {
    let parse = |line: &str| {
        let args = std::iter::once("bongos").chain(line.split_whitespace());
        LanesCli::try_parse_from(args).map_err(|error| error.to_string())
    };
    let job = parse("github job --project /p --kind implement").unwrap();
    assert_eq!(job.project.as_deref(), Some("/p"));
    let fired = parse("github job --project /p --kind implement --firing f1").unwrap();
    let Word::Github {
        verb: GithubWord::Job { kind, firing },
    } = fired.word
    else {
        panic!("not a job");
    };
    assert_eq!(kind.as_deref(), Some("implement"));
    assert_eq!(firing.as_deref(), Some("f1"));
    let dispatch = parse("github dispatch --project /p").unwrap();
    assert_eq!(dispatch.project.as_deref(), Some("/p"));
    let Word::Github {
        verb: GithubWord::Dispatch { args },
    } = dispatch.word
    else {
        panic!("not a dispatch");
    };
    assert!(args.is_empty(), "--project is not swallowed: {args:?}");
    let verify = parse("github verify-job --project /p --nonce n1").unwrap();
    assert_eq!(verify.project.as_deref(), Some("/p"));
    let Word::Github {
        verb: GithubWord::VerifyJob { args },
    } = verify.word
    else {
        panic!("not a verify job");
    };
    assert_eq!(args, ["--nonce", "n1"]);
    // The fan workflow's step, its variables expanded by the shell.
    let branch =
        parse("github branch --project /p --request f0123456789abcdef0123 --round 2 --index 5")
            .unwrap();
    assert_eq!(branch.project.as_deref(), Some("/p"));
    let Word::Github {
        verb:
            GithubWord::Branch {
                request,
                round,
                index,
            },
    } = branch.word
    else {
        panic!("not a branch");
    };
    assert_eq!(request.as_deref(), Some("f0123456789abcdef0123"));
    assert_eq!(round, Some(2));
    assert_eq!(index, Some(5));
    let finish = parse("github finish").unwrap();
    assert!(matches!(
        finish.word,
        Word::Github {
            verb: GithubWord::Finish { .. }
        }
    ));
}

#[test]
fn a_hosted_process_on_a_checkout_under_local_authority_is_refused_before_any_host_starts() {
    for words in [
        "github job --kind build",
        "github dispatch",
        "github verify-job --nonce n",
        "github cache-key --profile ci",
        "github warm --profile ci --phase checkout",
        "github finish",
        "github branch --request f0123456789abcdef0123 --round 1 --index 0",
        "github release t1",
        "github clear-pause",
    ] {
        let mut fake = Fake::new();
        fake.under_github = Some(false);
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}");
        assert_eq!(
            outcome.stderr,
            format!("{}\n", bongos_hosted::github_words::AUTHORITY_REFUSAL),
            "{words}"
        );
        assert!(fake.log().is_empty(), "{words}: {:?}", fake.log());
    }
}

#[test]
fn the_authority_of_a_project_toml_is_read_from_its_authority_table() {
    assert_eq!(
        names_github_authority("schema = 1\n[authority]\nsystem = \"github\"\nhandoff = 1\n"),
        Some(true)
    );
    // A GitHub URL elsewhere in the file is not the authority.
    assert_eq!(
        names_github_authority("[code_repository.demo]\nurl = \"https://github.com/o/r.git\"\n"),
        Some(false)
    );
    assert_eq!(names_github_authority("not = [toml"), None);
}

#[test]
fn github_generate_files_prints_each_written_path_and_needs_no_project() {
    let directory = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let outcome = fake.run(&format!(
        "github generate-files owner/name {}",
        directory.path().display()
    ));
    assert_eq!(outcome.code, EXIT_DONE, "{}", outcome.stderr);
    let paths: Vec<&str> = outcome.stdout.lines().collect();
    assert!(!paths.is_empty());
    for path in paths {
        assert!(std::path::Path::new(path).is_file(), "{path}");
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

/// A fake host answering `github evidence` from `remote`, the records one remote holds by run id.
fn evidence_host(remote: Rc<RefCell<std::collections::BTreeMap<String, String>>>) -> Fake {
    Fake::new()
        .with_writer(host_writer())
        .replying(move |command| {
            let payload = &command["extension"]["payload"];
            let run = payload["run"].as_str().unwrap_or_default();
            let held = remote.borrow().get(run).cloned();
            let answer = json!({ "found": held.is_some(), "record": held });
            Ok(json!({ "message": answer.to_string() }))
        })
}

#[test]
fn github_evidence_prints_a_record_another_engine_wrote() {
    let remote = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let record = "[run]\nid = \"run-7\"\nreason = \"node failed\"\n";
    // One engine's host wrote it; a second engine's host, sharing the remote, serves the read.
    remote
        .borrow_mut()
        .insert("run-7".to_string(), record.to_string());
    let reader = evidence_host(remote);
    let outcome = reader.run("github evidence run-7");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(outcome.stdout, record);
    let sent = reader.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["extension"]["payload"]["verb"], "evidence");
}

#[test]
fn github_evidence_of_a_run_with_no_record_says_so_and_exits_one() {
    let remote = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let fake = evidence_host(remote);
    let outcome = fake.run("github evidence run-8");
    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert_eq!(outcome.stderr, "no evidence was pushed for run run-8\n");
    assert!(outcome.stdout.is_empty());
}

#[test]
fn github_evidence_refuses_a_bad_run_id_without_asking_the_remote() {
    let remote = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    for bad in ["", "a/b", "../x", "a..b", "a\tb", "a b", "a\nb"] {
        let fake = evidence_host(remote.clone());
        let args = [
            "github".to_string(),
            "evidence".to_string(),
            bad.to_string(),
        ];
        let outcome = execute(&args, &fake);
        assert_eq!(outcome.code, EXIT_USAGE, "{bad:?}: {outcome:?}");
        assert!(outcome.stderr.contains("github evidence"), "{outcome:?}");
        assert!(fake.log().is_empty(), "{bad:?}: {:?}", fake.log());
        assert!(fake.sent().is_empty(), "{bad:?}");
    }
}

#[test]
fn github_help_lists_the_evidence_command() {
    let help = LanesCli::command()
        .find_subcommand_mut("github")
        .unwrap()
        .render_help()
        .to_string();
    assert!(help.contains("requirements"), "{help}");
    assert!(help.contains("evidence"), "{help}");
    let outcome = Fake::new().run("github --help");
    assert!(outcome.stdout.contains("evidence"), "{outcome:?}");
}

#[test]
fn github_requirements_prints_the_report_and_exits_with_the_code_the_writer_names() {
    let report = "[fail: missing] token APP_TOKEN\nCheck by hand\n  workflow host billing\n";
    let failing = Fake::new()
        .with_writer(host_writer())
        .replying(move |_| Ok(json!({ "message": report, "exit": 1 })));
    let outcome = failing.run("github requirements");
    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, report);
    assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);

    let passing = Fake::new()
        .with_writer(host_writer())
        .replying(move |_| Ok(json!({ "message": "Check by hand\n" })));
    let outcome = passing.run("github requirements");
    assert_eq!(outcome.code, EXIT_DONE);
    assert_eq!(outcome.stdout, "Check by hand\n");
}

#[test]
fn cli_start_time_is_the_shared_process_start_time() {
    let pid = std::process::id();
    let seen = bongos_core::process::start_time(pid);
    assert!(seen.is_some(), "the cli sees its own start time");
    assert_eq!(seen, bongos_workflow::process::start_time(pid));
}

#[test]
fn cli_process_is_matches_the_recorded_start_time() {
    let pid = std::process::id();
    let started = bongos_workflow::process::start_time(pid).expect("own start time");
    assert!(bongos_core::process::process_is(pid, Some(started)));
    assert!(!bongos_core::process::process_is(
        pid,
        Some(started.wrapping_add(1))
    ));
    assert!(!bongos_core::process::process_is(pid, None));
    assert!(!bongos_core::process::process_is(0, Some(started)));
}

// Each exit constant is the code of its exit class.
#[test]
fn exit_constants_are_the_codes_of_their_exit_classes() {
    for (constant, class) in [
        (EXIT_DONE, ExitClass::Done),
        (EXIT_REFUSED, ExitClass::Refused),
        (EXIT_USAGE, ExitClass::Usage),
        (EXIT_HOST_START, ExitClass::HostStart),
        (EXIT_PROTOCOL, ExitClass::Protocol),
        (EXIT_PENDING, ExitClass::Pending),
    ] {
        assert_eq!(constant, class.code(), "{class:?}");
    }
}

// A read mode child's exit code that is no exit class passes through, with its message.
#[test]
fn a_read_mode_exit_code_of_no_class_passes_through() {
    let mut fake = Fake::new();
    fake.read = Ok(ReadOutput {
        code: 7,
        stdout: String::new(),
        stderr: "child said no\n".to_string(),
    });
    let outcome = fake.run("pool status");
    assert_eq!(
        (outcome.code, outcome.stderr.as_str()),
        (7, "child said no\n")
    );
    assert_eq!(outcome.class(), None);
}

#[path = "lanes_cli/github_tests.rs"]
mod github_tests;

const HOSTILE_CHECKOUT_TEST: &str =
    "lanes_cli::tests::checkout_info_reads_the_named_checkout_despite_hostile_git_variables";

#[test]
fn checkout_info_reads_the_named_checkout_despite_hostile_git_variables() {
    if bongos_git::testing::in_hostile_child() {
        // The child: the hostile variables name the decoy, and the read still gets the id of the
        // checkout it was given.
        let work = PathBuf::from(
            std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("work directory"),
        );
        let info = crate::lanes_cli::real::checkout_info(&work).expect("the work checkout's id");
        assert_eq!(info.id, "work-id");
        assert_eq!(info.path, std::fs::canonicalize(&work).unwrap());
        return;
    }
    let decoy = bongos_test_support::git::TempRepo::new();
    decoy.write("definitions/project.toml", "id = \"decoy-id\"\n");
    decoy.commit_all("decoy commit");
    let work = bongos_test_support::git::TempRepo::new();
    work.write("definitions/project.toml", "id = \"work-id\"\n");
    work.commit_all("work commit");
    let output =
        bongos_git::testing::hostile_child(HOSTILE_CHECKOUT_TEST, decoy.path(), work.path());
    assert!(
        bongos_git::testing::passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
