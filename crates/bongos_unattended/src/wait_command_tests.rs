//! The `wait` host command through a real socket: a project's writer in one test app serves the
//! socket of a project in a temporary folder, and a client window and a command line peer in
//! another app send `ProbeNow` through `EngineAccess::extension`. The probes are recording fakes.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_engine_host::{
    ClientOptions, EngineAccess, HostClient, HostMode, WriterHost, WriterOptions, live_host,
};
use bongos_project_repo::{
    ClientKind, Git, Location, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::json;
use settings::SettingsStore;
use tempfile::TempDir;

use crate::participant::{ProbeTarget, UnattendedParticipant};
use crate::wait_command::{OFF_MESSAGE, WAIT_NAMESPACE, WaitCommand, register_host_command, send};
use crate::wait_participant_tests::{FakeProbes, enable};
use crate::{RECHECK_INTERVAL, register_participant};

const VERSION: &str = "1.2.3";

struct Fixture {
    root: TempDir,
    repo: ProjectRepo,
}

/// A project in a new temporary folder with its writer open in this process. Nothing here runs
/// git.
fn fixture() -> Fixture {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("project");
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    };
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    let writer = StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap();
    let repo = ProjectRepo::new(location, Git::at(PathBuf::from("git")))
        .with_state(StateHandle::Writer(Arc::new(writer)));
    Fixture { root, repo }
}

fn connect(fixture: &Fixture, client: ClientKind, cx: &TestAppContext) -> EngineAccess {
    let info = live_host(fixture.repo.location()).expect("a live writer");
    let options = ClientOptions::new(client, VERSION, fixture.root.path().join("host.log"));
    EngineAccess::Remote(
        HostClient::connect(&info.socket.expect("a socket"), options, cx.executor()).unwrap(),
    )
}

fn probe(run: &str) -> WaitCommand {
    WaitCommand::ProbeNow {
        target: ProbeTarget::Run(run.to_string()),
    }
}

// `wait: probe now` in a client window and `bongos wait probe` from a shell both reach the
// writer, whose participant rechecks the run and answers; the client's own participant, never
// started, rechecks nothing and runs no timer.
#[gpui::test]
async fn probe_now_from_a_client_window_and_the_command_line_reaches_the_writer(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    enable(cx);
    enable(client_cx);
    let fixture = fixture();
    let log = Rc::new(RefCell::new(Vec::new()));
    let writer_probes = FakeProbes::new("writer", &log, &[]);
    let client_probes = FakeProbes::new("client", &log, &[]);
    let writer = UnattendedParticipant::new(writer_probes, RECHECK_INTERVAL);
    let client = UnattendedParticipant::new(client_probes, RECHECK_INTERVAL);
    cx.update(|cx| {
        register_participant(writer.clone(), cx);
        register_host_command(cx);
    });
    client_cx.update(|cx| {
        register_participant(client.clone(), cx);
        register_host_command(cx);
    });
    let options = WriterOptions {
        mode: HostMode::Host,
        bongos_version: VERSION.to_string(),
        hosts_dir: fixture.root.path().join("hosts"),
        serve_socket: true,
    };
    let _host = cx
        .update(|cx| WriterHost::start(fixture.repo.clone(), options, cx))
        .unwrap();
    assert!(writer.is_running("project-1"), "the writer's timers run");

    let window = connect(&fixture, ClientKind::Window, client_cx);
    let answer = client_cx
        .update(|cx| send(&window, &probe("run-1"), cx))
        .await
        .unwrap();
    assert_eq!(answer, "writer rechecked run run-1");

    let shell = connect(&fixture, ClientKind::Cli, client_cx);
    let answer = client_cx
        .update(|cx| {
            shell.extension(
                WAIT_NAMESPACE,
                json!({ "verb": "probe_now", "target": { "lane": "build-1" } }),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(
        answer,
        json!({ "message": "writer rechecked lane build-1" })
    );

    assert_eq!(
        *log.borrow(),
        ["writer run run-1 Command", "writer lane build-1 Command"],
        "only the writer probed"
    );
    assert!(
        client.running_projects().is_empty(),
        "the client runs no timer"
    );
}

// While `unattended_runs.enabled` is off the writer refuses the command and probes nothing.
#[gpui::test]
async fn the_wait_command_is_refused_while_unattended_runs_are_off(cx: &mut TestAppContext) {
    enable(cx);
    let fixture = fixture();
    let log = Rc::new(RefCell::new(Vec::new()));
    let probes = FakeProbes::new("writer", &log, &[]);
    cx.update(|cx| {
        register_participant(UnattendedParticipant::new(probes, RECHECK_INTERVAL), cx);
        register_host_command(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let local = EngineAccess::Local(fixture.repo.clone());
    let refused = cx
        .update(|cx| send(&local, &probe("run-1"), cx))
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), OFF_MESSAGE);
    assert!(log.borrow().is_empty());
}

// `explain` round-trips as the payload, and its reply carries the text as the message and the
// structured answer, for `bongos wait explain --json`. The snapshot is built by hand and `now` is
// fixed.
#[test]
fn explain_replies_with_the_text_and_the_structure() {
    use bongos_wait_graph_model::{
        Chain, ChainEnd, Classified, EdgeKind, GraphSnapshot, ItemRef, Link, WaitArrival,
    };

    let command = WaitCommand::Explain {
        item: "task:t1".to_string(),
    };
    assert_eq!(
        command.payload(),
        json!({ "verb": "explain", "item": "task:t1" })
    );
    assert_eq!(
        serde_json::from_value::<WaitCommand>(command.payload()).unwrap(),
        command
    );

    let item = ItemRef::Task("t1".to_string());
    let snapshot = GraphSnapshot {
        at: 1_000,
        items: vec![(
            item.clone(),
            Classified {
                arrival: WaitArrival::NeedsYou {
                    who: String::new(),
                    what: "an answer".to_string(),
                },
                chain: Chain {
                    links: vec![Link {
                        item,
                        kind: EdgeKind::Question,
                        why: "which store".to_string(),
                        label: "Task one".to_string(),
                    }],
                    end: ChainEnd::Person,
                    more: 0,
                },
                since: 1_000,
            },
        )],
        ..GraphSnapshot::default()
    };
    let reply = crate::wait_command::explain_reply(Some(&snapshot), "task:t1", 31_000);
    let message = reply["message"].as_str().unwrap();
    assert!(message.starts_with("Task one\n"), "{message}");
    assert!(message.contains("Ends at: a person"), "{message}");
    let explain = &reply["explain"];
    assert_eq!(explain["item"], "task:t1");
    assert_eq!(explain["waiting"], true);
    assert_eq!(explain["end"], json!("Person"));
    assert_eq!(explain["age_ms"], 30_000);
    assert_eq!(explain["chain"][0]["label"], "Task one");
    assert_eq!(explain["cycle_breakers"], json!([]));

    let off = crate::wait_command::explain_reply(None, "task:t1", 31_000);
    assert_eq!(off["explain"]["off"], true);
}
