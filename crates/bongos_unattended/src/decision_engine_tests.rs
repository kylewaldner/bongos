//! The `decision` and `wait` host commands through a real socket: a project's writer in one test
//! app serves the socket of a project in a temporary folder (real git, real SQLite), and a client
//! window and a command line peer in another app send `Accept`, `Overturn` and `Answer`. The
//! client app also serves both namespaces with recording handlers, which must never run: a
//! client writes nothing.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use bongos_engine_host::{
    ClientOptions, EngineAccess, HostClient, HostCommands, HostHandler, HostMode, WriterHost,
    WriterOptions, live_host,
};
use bongos_project_repo::{ClientKind, LandingEvent, LoadedProject, MAIN_BRANCH};
use bongos_unattended_model::decisions::DecisionStatus;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_work_model::store::{Project as WorkProject, Task, WorkTree};
use bongos_work_model::{Kind, TaskFile, Todo, TodoState};
use bongos_workflow::lifecycle::{Lifecycle, RunWorktrees, StartChecks, StartContext};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout, WorktreeError};
use bongos_workflow::{
    EngineRunner, JUDGE_HALT_NEEDS_PERSON, JudgePass, StartRequest, WorkflowEngine,
    WorkflowsSettings,
};
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{
    Event, JudgeVerdict, LayerDirs, NodeKey, PrereqCleared, ResumeWhy, UnattendedChoice,
    UnattendedSource, VerifyOutcome, VerifyPhase,
};
use futures::StreamExt as _;
use gpui::{App, TestAppContext};
use serde_json::Value;
use settings::Settings as _;
use tempfile::TempDir;

use crate::decision_engine::{
    DECISION_NAMESPACE, DecisionCommand, register_host_command as register_decisions, send,
};
use crate::decisions_tests::{Project, decision, now, project};
use crate::wait_engine::{
    BY_COMMAND_LINE, WAIT_NAMESPACE, WaitCommand, register_host_command as register_wait,
};
use crate::wait_participant_tests::enable;

const VERSION: &str = "1.2.3";

/// No run here is started, so no worktree is ever made.
struct NoWorktrees;

impl RunWorktrees for NoWorktrees {
    fn create(
        &mut self,
        _: &TaskCheckout,
        _: &str,
        _: u32,
        _: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        Err(WorktreeError::NotStarted)
    }
}

/// The writer's process: the project open with its writer, an engine, and the host commands.
fn start_writer(project: &Project, hosts: &TempDir, cx: &mut TestAppContext) -> WriterHost {
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(NoWorktrees),
        WorkflowsSettings::default(),
    );
    start_writer_with(project, hosts, LayerDirs::default(), lifecycle, cx)
}

/// [`start_writer`] with the engine over `lifecycle` and the definitions of `dirs`.
fn start_writer_with(
    project: &Project,
    hosts: &TempDir,
    dirs: LayerDirs,
    lifecycle: Lifecycle<EngineRunner>,
    cx: &mut TestAppContext,
) -> WriterHost {
    enable(cx);
    cx.update(|cx| {
        WorkflowsSettings::register(cx);
        cx.set_global(WorkflowEngine::with_lifecycle(dirs, lifecycle));
        OpenProjectRepos::list_for_test(LoadedProject::new(project.repo.clone()), cx);
        register_decisions(cx);
        register_wait(cx);
    });
    let options = WriterOptions {
        mode: HostMode::Host,
        bongos_version: VERSION.to_string(),
        hosts_dir: hosts.path().join("hosts"),
        serve_socket: true,
    };
    cx.update(|cx| WriterHost::start(project.repo.clone(), options, cx))
        .unwrap()
}

/// The client's process: its own handlers of both namespaces only record that they ran.
fn start_client(cx: &mut TestAppContext) -> Rc<RefCell<Vec<Value>>> {
    enable(cx);
    let ran = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        for namespace in [DECISION_NAMESPACE, WAIT_NAMESPACE] {
            let ran = ran.clone();
            let handler: HostHandler = Rc::new(move |payload, _, _: &mut App| {
                ran.borrow_mut().push(payload);
                gpui::Task::ready(Ok(Value::Null))
            });
            HostCommands::register(namespace, handler, cx);
        }
    });
    ran
}

fn connect(project: &Project, client: ClientKind, cx: &TestAppContext) -> EngineAccess {
    let info = live_host(project.repo.location()).expect("a live writer");
    let log = project.repo.location().folder.join("host.log");
    let options = ClientOptions::new(client, VERSION, log);
    EngineAccess::Remote(
        HostClient::connect(&info.socket.expect("a socket"), options, cx.executor()).unwrap(),
    )
}

fn status(project: &Project, id: &str) -> DecisionStatus {
    project.store.get(id).unwrap().unwrap().status
}

// `decision: accept` from a client window and `bongos decision accept` from a shell reach the
// writer, which records who accepted: the window's person (a peer that may attest one) and the
// command line (which never names a person, and could not be trusted to).
#[gpui::test]
async fn accept_from_a_client_window_and_the_command_line_reaches_the_writer(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    project.store.record(decision("d-1", now())).unwrap();
    project.store.record(decision("d-2", now())).unwrap();
    let _host = start_writer(&project, &hosts, cx);
    let ran = start_client(client_cx);

    let window = connect(&project, ClientKind::Window, client_cx);
    let accept = DecisionCommand::Accept {
        id: "d-1".to_string(),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| send(&window, &accept, cx))
        .await
        .unwrap();
    assert_eq!(answer, "Accepted decision d-1: sqlite stays");
    assert!(matches!(status(&project, "d-1"), DecisionStatus::Accepted { by, .. } if by == "ana"));

    // A shell that claims a person is not believed.
    let shell = connect(&project, ClientKind::Cli, client_cx);
    let claimed = DecisionCommand::Accept {
        id: "d-2".to_string(),
        person: Some("ana".to_string()),
    };
    client_cx
        .update(|cx| send(&shell, &claimed, cx))
        .await
        .unwrap();
    assert!(matches!(
        status(&project, "d-2"),
        DecisionStatus::Accepted { by, .. } if by == BY_COMMAND_LINE
    ));
    let text = std::fs::read_to_string(project.store.file()).unwrap();
    assert!(text.contains("- status: accepted by ana at "), "{text}");

    // Accepting again is refused by the writer, and the refusal comes back.
    let again = client_cx
        .update(|cx| send(&window, &accept, cx))
        .await
        .unwrap_err();
    assert!(
        format!("{again:#}").contains("decision d-1 is accepted"),
        "{again:#}"
    );
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

// `bongos decision overturn` from a shell makes the rework change in the writer, whose landing
// then waits for `project: approve` even though every automatic rule approves; main is
// unchanged. The client writes nothing.
#[gpui::test]
async fn an_overturn_from_the_command_line_waits_for_a_person(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    project.store.record(decision("d-1", now())).unwrap();
    let main = |project: &Project| {
        futures::executor::block_on(
            project
                .repo
                .git()
                .rev_parse(&project.repo.location().repository, MAIN_BRANCH),
        )
        .unwrap()
    };
    let before = main(&project);
    let mut events = project.repo.landing_events();
    let _host = start_writer(&project, &hosts, cx);
    let ran = start_client(client_cx);

    let shell = connect(&project, ClientKind::Cli, client_cx);
    let overturn = DecisionCommand::Overturn {
        id: "d-1".to_string(),
        option: "postgres".to_string(),
        person: None,
    };
    let answer = client_cx
        .update(|cx| send(&shell, &overturn, cx))
        .await
        .unwrap();
    assert!(
        answer.ends_with("waits for a person to run project: approve"),
        "{answer}"
    );
    let DecisionStatus::Overturned { change_id, by, .. } = status(&project, "d-1") else {
        panic!("not overturned: {:?}", status(&project, "d-1"));
    };
    assert_eq!(by, BY_COMMAND_LINE);
    let reason = loop {
        let (id, event) = events.next().await.expect("the landing events");
        assert!(
            !matches!(event, LandingEvent::Landed { .. }),
            "{id} landed with no person"
        );
        if id == change_id
            && let LandingEvent::Waiting { reason, .. } = event
        {
            break reason;
        }
    };
    assert!(
        reason
            .to_string()
            .contains("overturned-decision: overturns decision d-1; a person approves it"),
        "{reason}"
    );
    assert_eq!(main(&project), before);
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

// `decision: overturn` from a client window (a peer that may attest a person) reaches the writer,
// which records the window's person, but the claim carries no signed approval (the host never
// signs), so the landing waits for `project: approve` and main stays. A shell that claims the
// same person is not a peer that may attest one, so its overturn is recorded as the command line
// and waits too. The client writes nothing.
#[gpui::test]
async fn an_overturn_from_a_client_window_waits_for_its_persons_signed_approval(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    project.store.record(decision("d-1", now())).unwrap();
    project.store.record(decision("d-2", now())).unwrap();
    let main = |project: &Project| {
        futures::executor::block_on(
            project
                .repo
                .git()
                .rev_parse(&project.repo.location().repository, MAIN_BRANCH),
        )
        .unwrap()
    };
    let before = main(&project);
    let mut events = project.repo.landing_events();
    let _host = start_writer(&project, &hosts, cx);
    let ran = start_client(client_cx);

    let window = connect(&project, ClientKind::Window, client_cx);
    let overturn = DecisionCommand::Overturn {
        id: "d-1".to_string(),
        option: "postgres".to_string(),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| send(&window, &overturn, cx))
        .await
        .unwrap();
    assert!(
        answer.ends_with("waits for a person to run project: approve"),
        "{answer}"
    );
    let DecisionStatus::Overturned { change_id, by, .. } = status(&project, "d-1") else {
        panic!("not overturned: {:?}", status(&project, "d-1"));
    };
    assert_eq!(by, "ana");
    let reason = loop {
        let (id, event) = events.next().await.expect("the landing events");
        assert!(
            !(id == change_id && matches!(event, LandingEvent::Landed { .. })),
            "an unsigned claim must not land"
        );
        if id == change_id
            && let LandingEvent::Waiting { reason, .. } = event
        {
            break reason;
        }
    };
    assert!(
        reason
            .to_string()
            .contains("overturned-decision: overturns decision d-1; a person approves it"),
        "{reason}"
    );
    assert_eq!(main(&project), before);

    // A shell claiming the same person is unattested: recorded as the command line, held.
    let landed = main(&project);
    let shell = connect(&project, ClientKind::Cli, client_cx);
    let claimed = DecisionCommand::Overturn {
        id: "d-2".to_string(),
        option: "postgres".to_string(),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| send(&shell, &claimed, cx))
        .await
        .unwrap();
    assert!(
        answer.ends_with("waits for a person to run project: approve"),
        "{answer}"
    );
    let DecisionStatus::Overturned { change_id, by, .. } = status(&project, "d-2") else {
        panic!("not overturned: {:?}", status(&project, "d-2"));
    };
    assert_eq!(by, BY_COMMAND_LINE);
    let reason = loop {
        let (id, event) = events.next().await.expect("the landing events");
        assert!(
            !(id == change_id && matches!(event, LandingEvent::Landed { .. })),
            "{id} landed with no person"
        );
        if id == change_id
            && let LandingEvent::Waiting { reason, .. } = event
        {
            break reason;
        }
    };
    assert!(
        reason
            .to_string()
            .contains("overturned-decision: overturns decision d-2; a person approves it"),
        "{reason}"
    );
    assert_eq!(main(&project), landed);
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

// An answer from a client window and from a shell reaches the writer's engine, which says what
// it has: here no run holds a question, so both are refused there. The client answers nothing
// itself.
#[gpui::test]
async fn an_answer_from_a_client_window_and_the_command_line_reaches_the_writer(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    let _host = start_writer(&project, &hosts, cx);
    let ran = start_client(client_cx);
    for kind in [ClientKind::Window, ClientKind::Cli] {
        let access = connect(&project, kind, client_cx);
        let command = WaitCommand::Answer {
            run: "run-1".to_string(),
            key: None,
            text: "use postgres".to_string(),
            person: None,
        };
        let refused = client_cx
            .update(|cx| access.extension(WAIT_NAMESPACE, command.payload(), cx))
            .await
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("run run-1 has no held question"),
            "{refused:#}"
        );
    }
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const LEAF: &str = "leaf-id";
const SESSION: &str = "sess-work-0001";

/// The start checks: everything is there.
struct AllThere;

impl StartChecks for AllThere {
    fn agent(&self, _: AgentKind) -> Result<(), String> {
        Ok(())
    }

    fn interpreter(&self) -> Result<(), String> {
        Ok(())
    }

    fn mcp_servers(&self, _: AgentKind) -> Option<BTreeSet<String>> {
        None
    }
}

/// Run worktrees as plain directories under `root`.
struct DirWorktrees {
    root: PathBuf,
}

impl RunWorktrees for DirWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        _: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let run_dir = self.root.join(format!("{}-{run_id}-{attempt}", task.slug));
        let path = run_dir.join("run");
        std::fs::create_dir_all(&path).unwrap();
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path,
            branch: format!("task/login-run-{attempt}"),
        })
    }
}

/// A temporary work tree whose one leaf runs `single`, with the definition in a profile layer.
struct RunWorld {
    temp: TempDir,
    dirs: LayerDirs,
    tree: WorkTree,
}

impl RunWorld {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = root.join("workflows");
        let definition = profile.join("single");
        std::fs::create_dir_all(&definition).unwrap();
        std::fs::write(definition.join(DEFINITION_FILE), SINGLE).unwrap();
        std::fs::write(definition.join("work.md"), "Do the work\n").unwrap();
        let task_worktree = root.join("task-worktree");
        std::fs::create_dir_all(&task_worktree).unwrap();

        let task = |dir: PathBuf, file: TaskFile, children: Vec<Task>| Task {
            slug: dir.file_name().unwrap().to_string_lossy().into_owned(),
            dir,
            file: Some(file),
            artifacts: None,
            errors: Vec::new(),
            definition: None,
            pending: None,
            needs_conversion: false,
            done_hold: None,
            broken_edges: Vec::new(),
            files: BTreeMap::new(),
            hashes: BTreeMap::new(),
            children,
        };
        let mut leaf = TaskFile::new("Add login", Kind::PrShip);
        leaf.id = LEAF.to_string();
        leaf.branch = Some("task/login".to_string());
        leaf.worktree = Some(task_worktree.to_string_lossy().into_owned());
        leaf.todos = vec![Todo {
            id: None,
            name: "implement".to_string(),
            role: None,
            workflow: Some("single".to_string()),
            state: TodoState::Open,
            started: None,
            extra: Default::default(),
        }];
        let project_dir = root.join("work").join("app");
        let leaf = task(project_dir.join("tasks").join("login"), leaf, Vec::new());
        let group = task(project_dir, TaskFile::new("App", Kind::Other), vec![leaf]);
        let tree = WorkTree {
            root: root.join("work"),
            projects: vec![WorkProject {
                slug: "app".to_string(),
                file: None,
                task: group,
            }],
            ..WorkTree::default()
        };
        Self {
            dirs: LayerDirs {
                profile: Some(profile),
                ..LayerDirs::default()
            },
            tree,
            temp,
        }
    }

    /// A lifecycle over `runner` with unattended runs on and no free space needed.
    fn lifecycle(&self, runner: FakeRunner) -> Lifecycle<EngineRunner> {
        let mut settings = WorkflowsSettings {
            enabled: true,
            min_free_disk_mb: 0,
            env_waits: true,
            ..WorkflowsSettings::default()
        };
        settings.limits.retries = 0;
        Lifecycle::new(
            Box::new(runner) as EngineRunner,
            Box::new(DirWorktrees {
                root: self.temp.path().join("runs"),
            }),
            settings,
        )
    }

    /// Starts the leaf's run in the writer's engine and ticks until it settles.
    fn start(&self, unattended: bool, cx: &mut TestAppContext) -> String {
        let engine = cx.update(|cx| cx.global::<WorkflowEngine>().clone());
        let mut request = StartRequest::new(LEAF);
        request.unattended = Some(UnattendedChoice {
            value: unattended,
            source: UnattendedSource::Start,
        });
        let context = StartContext {
            tree: &self.tree,
            active_run: None,
            checks: &AllThere,
            definition_commit: None,
            definitions: None,
            repos: Vec::new(),
        };
        let run = engine
            .lifecycle()
            .start(request, &self.dirs, &context)
            .unwrap();
        for _ in 0..20 {
            if !engine.lifecycle().tick() {
                break;
            }
        }
        run
    }
}

/// A runner whose `work` node first finishes with `first`, then with a plain summary.
fn runner_first(first: Value) -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.resumable = true;
    runner.session("work", SESSION);
    runner
        .script_next("work", first)
        .script("work", serde_json::json!({ "summary": "done" }));
    runner
}

fn events(run: &str, cx: &mut TestAppContext) -> Vec<Event> {
    let engine = cx.update(|cx| cx.global::<WorkflowEngine>().clone());
    let lifecycle = engine.lifecycle();
    lifecycle.runtime().events(run).unwrap().to_vec()
}

// `bongos wait answer` from a shell answers a question an attended run really holds: the writer's
// engine records the answer as the command line's, the question is no longer held, and the
// client writes nothing.
#[gpui::test]
async fn a_held_question_is_answered_over_the_host_command(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    let world = RunWorld::new();
    let lifecycle = world.lifecycle(runner_first(serde_json::json!({
        "summary": "asked",
        "bongos_question": {
            "question": "Which parser?",
            "options": ["nom", "pest"],
            "recommended": "pest",
            "why": "both fit",
        },
    })));
    let _host = start_writer_with(&project, &hosts, world.dirs.clone(), lifecycle, cx);
    let ran = start_client(client_cx);
    let run = world.start(false, cx);
    let work = NodeKey::new("work", 1);
    let held = cx.update(|cx| cx.global::<WorkflowEngine>().held_questions(&run));
    assert_eq!(held, std::slice::from_ref(&work));

    let shell = connect(&project, ClientKind::Cli, client_cx);
    let command = WaitCommand::Answer {
        run: run.clone(),
        key: None,
        text: "pest".to_string(),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| crate::wait_engine::send(&shell, &command, cx))
        .await
        .unwrap();
    assert_eq!(
        answer,
        format!("Answered the question of run {run} at work#1")
    );
    let held = cx.update(|cx| cx.global::<WorkflowEngine>().held_questions(&run));
    assert!(held.is_empty(), "{held:?}");
    assert!(events(&run, cx).iter().any(|event| matches!(
        event,
        Event::QuestionAnswered { key, answer, by }
            if *key == work && answer == "pest" && by == BY_COMMAND_LINE
    )));
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

// `bongos wait unblock` (here from a client window, whose person is believed) lets a step an
// unattended run really blocked on the stop list go on, with the answer it is given.
#[gpui::test]
async fn a_blocked_step_is_unblocked_over_the_host_command(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    let world = RunWorld::new();
    let lifecycle = world.lifecycle(runner_first(serde_json::json!({
        "summary": "stuck",
        "bongos_stop": { "item": "secret", "detail": "DEPLOY_TOKEN is not set" },
    })));
    let _host = start_writer_with(&project, &hosts, world.dirs.clone(), lifecycle, cx);
    let ran = start_client(client_cx);
    let run = world.start(true, cx);
    let work = NodeKey::new("work", 1);
    let blocked = cx.update(|cx| cx.global::<WorkflowEngine>().blocked_steps(&run));
    assert_eq!(blocked, std::slice::from_ref(&work));

    let window = connect(&project, ClientKind::Window, client_cx);
    let command = WaitCommand::Unblock {
        run: run.clone(),
        key: Some("work#1".to_string()),
        text: Some("the token is set now".to_string()),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| crate::wait_engine::send(&window, &command, cx))
        .await
        .unwrap();
    assert_eq!(answer, format!("Let the step work#1 of run {run} go on"));
    let blocked = cx.update(|cx| cx.global::<WorkflowEngine>().blocked_steps(&run));
    assert!(blocked.is_empty(), "{blocked:?}");
    assert!(events(&run, cx).iter().any(|event| matches!(
        event,
        Event::Unblocked { key, by, answer, .. }
            if *key == work && by == "ana" && answer.as_deref() == Some("the token is set now")
    )));
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

// `a` in a client window (`wait` `Unblock`) answers a step parked on a prerequisite: the writer
// clears the wait by the window's person, the step resumes its session told their text, and the
// client writes nothing. An answer with no text is refused and changes nothing.
#[gpui::test]
async fn a_prerequisite_wait_is_answered_over_the_host_command(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    let world = RunWorld::new();
    let lifecycle = world.lifecycle(runner_first(serde_json::json!({
        "summary": "needs the parser",
        "bongos_prerequisite": {
            "target": "00000000-0000-7000-8000-0000000000ff",
            "needs": "the parser module",
            "why": "the step calls it",
        },
    })));
    let _host = start_writer_with(&project, &hosts, world.dirs.clone(), lifecycle, cx);
    let ran = start_client(client_cx);
    let run = world.start(true, cx);
    let work = NodeKey::new("work", 1);
    let engine = cx.update(|cx| cx.global::<WorkflowEngine>().clone());
    engine
        .lifecycle()
        .record_prereq_waits(&|_, _| String::new());
    let parked = || engine.prereq_waits(&run).into_iter().map(|(key, _)| key);
    assert_eq!(parked().collect::<Vec<_>>(), std::slice::from_ref(&work));

    let window = connect(&project, ClientKind::Window, client_cx);
    let refused = client_cx
        .update(|cx| {
            crate::wait_engine::send(
                &window,
                &WaitCommand::Unblock {
                    run: run.clone(),
                    key: None,
                    text: None,
                    person: Some("ana".to_string()),
                },
                cx,
            )
        })
        .await;
    assert!(refused.is_err());
    assert_eq!(parked().count(), 1);

    let command = WaitCommand::Unblock {
        run: run.clone(),
        key: None,
        text: Some("use the parser in the old module".to_string()),
        person: Some("ana".to_string()),
    };
    let answer = client_cx
        .update(|cx| crate::wait_engine::send(&window, &command, cx))
        .await
        .unwrap();
    assert_eq!(
        answer,
        format!("Answered the prerequisite wait of run {run} at work#1")
    );
    assert_eq!(parked().count(), 0);
    assert!(events(&run, cx).iter().any(|event| matches!(
        event,
        Event::PrereqWaitCleared { key, by: PrereqCleared::Person { by, answer }, text }
            if *key == work
                && by == "ana"
                && answer == "use the parser in the old module"
                && text == "use the parser in the old module"
    )));
    for _ in 0..20 {
        if !engine.lifecycle().tick() {
            break;
        }
    }
    assert!(events(&run, cx).iter().any(|event| matches!(
        event,
        Event::SessionResumed { key, why: ResumeWhy::Answer, .. } if *key == work
    )));
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

/// The leaf's run, finished and halted by its judge in the writer's engine.
fn judge_halted_run(world: &RunWorld, cx: &mut TestAppContext) -> String {
    let run = world.start(true, cx);
    let engine = cx.update(|cx| cx.global::<WorkflowEngine>().clone());
    let mut lifecycle = engine.lifecycle();
    lifecycle
        .record_end_marker(
            &run,
            Event::Verifying {
                phase: VerifyPhase::Pre,
            },
        )
        .unwrap();
    lifecycle
        .record_judged(&run, JudgeVerdict::Halt, "the tests never ran".to_string())
        .unwrap();
    assert!(lifecycle.state(&run).unwrap().judge_halt().is_some());
    run
}

fn passes(run: &str, cx: &mut TestAppContext) -> Vec<String> {
    events(run, cx)
        .into_iter()
        .filter_map(|event| match event {
            Event::Verified {
                phase: VerifyPhase::Pre,
                outcome: VerifyOutcome::PassedByPerson { by },
            } => Some(by),
            _ => None,
        })
        .collect()
}

// A client window's `workflow: resume` of a run its judge halted travels as `wait` `PassJudge`
// with the window's person: the writer records the person's pass and resumes the run. A shell
// claiming the same person cannot attest one, so it is refused with the judge halt's text and
// the run stays halted. The client writes nothing.
#[gpui::test]
async fn a_judge_halt_is_passed_over_the_host_command_only_for_an_attested_person(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = project();
    let hosts = TempDir::new().unwrap();
    let world = RunWorld::new();
    let lifecycle = world.lifecycle(runner_first(serde_json::json!({ "summary": "done" })));
    let _host = start_writer_with(&project, &hosts, world.dirs.clone(), lifecycle, cx);
    let ran = start_client(client_cx);
    let run = judge_halted_run(&world, cx);
    let pass = JudgePass {
        run: run.clone(),
        task_id: Some(LEAF.to_string()),
        person: "ana".to_string(),
    };
    let command = WaitCommand::pass_judge(pass);
    assert_eq!(
        command.payload(),
        serde_json::json!({ "verb": "pass_judge", "run": run, "person": "ana" })
    );

    let shell = connect(&project, ClientKind::Cli, client_cx);
    let refused = client_cx
        .update(|cx| crate::wait_engine::send(&shell, &command, cx))
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains(JUDGE_HALT_NEEDS_PERSON),
        "{refused:#}"
    );
    assert!(passes(&run, cx).is_empty());
    let engine = cx.update(|cx| cx.global::<WorkflowEngine>().clone());
    let halted = |engine: &WorkflowEngine| {
        engine
            .lifecycle()
            .state(&run)
            .is_some_and(|state| state.judge_halt().is_some())
    };
    assert!(halted(&engine), "the run stays halted by its judge");

    let window = connect(&project, ClientKind::Window, client_cx);
    let answer = client_cx
        .update(|cx| crate::wait_engine::send(&window, &command, cx))
        .await
        .unwrap();
    assert_eq!(answer, crate::wait_engine::passed_text(&run));
    assert_eq!(passes(&run, cx), ["ana"]);
    let state = engine.lifecycle().state(&run).unwrap();
    assert!(state.pre_passed);
    assert!(!state.halted, "the run goes on");
    assert!(
        events(&run, cx)
            .iter()
            .any(|event| matches!(event, Event::Resumed))
    );

    // Passed once: a second pass finds no judge halt.
    let again = client_cx
        .update(|cx| crate::wait_engine::send(&window, &command, cx))
        .await
        .unwrap_err();
    assert!(
        format!("{again:#}").contains(bongos_workflow::NOT_JUDGE_HALTED),
        "{again:#}"
    );
    assert_eq!(passes(&run, cx), ["ana"]);
    assert!(ran.borrow().is_empty(), "the client's handlers never ran");
}

#[test]
fn only_a_peer_that_may_attest_a_person_is_believed() {
    let ours = bongos_engine_host::local_identity().unwrap();
    assert!(ours.may_attest_person());
    assert_eq!(crate::wait_engine::attested_name(Some("ana"), &ours), "ana");
    assert_eq!(
        crate::wait_engine::attested_name(None, &ours),
        BY_COMMAND_LINE
    );
}
