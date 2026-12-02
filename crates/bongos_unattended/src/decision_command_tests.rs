//! The `decision` and `wait` host commands through a real socket: a project's writer in one test
//! app serves the socket of a project in a temporary folder (real git, real SQLite), and a client
//! window and a command line peer in another app send `Accept`, `Overturn` and `Answer`. The
//! client app also serves both namespaces with recording handlers, which must never run: a
//! client writes nothing.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_engine_host::{
    ClientOptions, EngineAccess, HostClient, HostCommands, HostHandler, HostMode, WriterHost,
    WriterOptions, live_host,
};
use bongos_project_repo::{ClientKind, LandingEvent, LoadedProject, MAIN_BRANCH};
use bongos_unattended_model::decisions::DecisionStatus;
use bongos_work::OpenProjectRepos;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::lifecycle::{Lifecycle, RunWorktrees};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout, WorktreeError};
use bongos_workflow::{EngineRunner, WorkflowsSettings};
use bongos_workflow_model::LayerDirs;
use futures::StreamExt as _;
use gpui::{App, TestAppContext};
use serde_json::Value;
use settings::Settings as _;
use tempfile::TempDir;

use crate::decision_command::{
    DECISION_NAMESPACE, DecisionCommand, register_host_command as register_decisions, send,
};
use crate::decisions_tests::{Project, decision, now, project};
use crate::wait_command::{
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
    enable(cx);
    cx.update(|cx| {
        WorkflowsSettings::register(cx);
        let lifecycle = Lifecycle::new(
            Box::new(FakeRunner::new()) as EngineRunner,
            Box::new(NoWorktrees),
            WorkflowsSettings::default(),
        );
        cx.set_global(WorkflowEngine::with_lifecycle(
            LayerDirs::default(),
            lifecycle,
        ));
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
        reason.contains("overturned-decision: overturns decision d-1; a person approves it"),
        "{reason}"
    );
    assert_eq!(main(&project), before);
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

#[test]
fn only_a_peer_that_may_attest_a_person_is_believed() {
    let ours = bongos_engine_host::local_identity().unwrap();
    assert!(ours.may_attest_person());
    assert_eq!(
        crate::wait_command::attested_name(Some("ana"), &ours),
        "ana"
    );
    assert_eq!(
        crate::wait_command::attested_name(None, &ours),
        BY_COMMAND_LINE
    );
}
