//! The command line's copies of the protocol (in `bongos_engine_protocol`) speak with the host.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

use bongos_engine_protocol::client::{BlockingClient, RequestError};
use bongos_engine_protocol::command::{CliCommand, CliWorkflowVerb};
use bongos_engine_protocol::locations::read_entries;
use bongos_engine_protocol::wire::{
    ClientMessage, HostCtl, HostResult, LanesVerb, MOVING_REFUSAL, ServerMessage, encode_line,
};
use bongos_project_repo::{Location, RepositoryLocations};
use gpui::TestAppContext;
use serde_json::json;
use tempfile::TempDir;

use crate::engine_host_tests::{VERSION, fixture, start_writer};
use crate::protocol::HostCommand;

const DEADLINE: Duration = Duration::from_secs(30);

/// Runs `work` on its own thread, so the test's executor keeps serving while it blocks.
async fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        sender.send(work()).ok();
    });
    receiver.await.expect("the thread finished")
}

#[test]
fn every_cli_command_is_byte_for_byte_a_host_command() {
    let mut commands = vec![
        CliCommand::Workflow {
            verb: CliWorkflowVerb::Start,
            payload: json!({"task_id": "l1", "fresh": true}),
        },
        CliCommand::Workflow {
            verb: CliWorkflowVerb::Cancel,
            payload: json!({"run": "r1"}),
        },
        CliCommand::extension("checks", json!({"all": [1, 2]})),
        CliCommand::Host(HostCtl::Status),
        CliCommand::Host(HostCtl::Stop {
            at_job_boundary: true,
        }),
        CliCommand::Host(HostCtl::Stop {
            at_job_boundary: false,
        }),
        CliCommand::Host(HostCtl::Handover),
    ];
    for verb in [
        LanesVerb::Start,
        LanesVerb::Stop,
        LanesVerb::Pause,
        LanesVerb::Resume,
        LanesVerb::Adopt,
        LanesVerb::DryRun,
        LanesVerb::Pick,
        LanesVerb::Status,
        LanesVerb::AcceptGraph,
        LanesVerb::ResolveParentChange,
    ] {
        commands.push(CliCommand::Lanes {
            verb,
            payload: json!({"a": 1, "b": "two"}),
        });
    }
    for command in commands {
        let text = serde_json::to_string(&command).unwrap();
        let host: HostCommand = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{text} is not a host command: {error}"));
        assert_eq!(serde_json::to_string(&host).unwrap(), text);
    }
}

#[gpui::test]
async fn a_blocking_client_completes_hello_and_a_request_against_an_engine_server(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let socket = host.server().unwrap().socket().to_path_buf();
    let answer = on_thread(move || {
        let client = BlockingClient::connect(&socket, VERSION, DEADLINE).unwrap();
        client.request(&CliCommand::Host(HostCtl::Status), DEADLINE)
    })
    .await
    .unwrap();
    assert_eq!(answer["pid"], std::process::id());
}

#[gpui::test]
async fn a_server_of_another_version_gives_a_protocol_error_with_its_refusal_text(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let socket = host.server().unwrap().socket().to_path_buf();
    let error = on_thread(move || BlockingClient::connect(&socket, "9.9.9", DEADLINE).err())
        .await
        .expect("refused");
    assert_eq!(
        error,
        RequestError::Protocol(crate::protocol::version_refusal(VERSION))
    );
}

#[test]
fn a_moving_refusal_is_tried_again_on_a_new_connection_until_an_answer() {
    let directory = TempDir::new().unwrap();
    let socket = directory.path().join("host.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        for (index, result) in [
            HostResult::Refused(MOVING_REFUSAL.to_string()),
            HostResult::Ok(json!({"done": true})),
        ]
        .into_iter()
        .enumerate()
        {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(DEADLINE)).unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(matches!(
                serde_json::from_str::<ClientMessage<serde_json::Value>>(&line).unwrap(),
                ClientMessage::Hello { .. }
            ));
            let welcome = ServerMessage::Welcome {
                protocol: bongos_engine_protocol::wire::PROTOCOL_VERSION,
                bongos_version: VERSION.to_string(),
                writer_pid: 1,
                mode: bongos_engine_protocol::wire::HostMode::Host,
                generation: 0,
            };
            writer.write_all(&encode_line(&welcome).unwrap()).unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            let ClientMessage::<serde_json::Value>::Request { id, .. } =
                serde_json::from_str(&line).unwrap()
            else {
                panic!("expected a request on connection {index}");
            };
            let reply = ServerMessage::Reply { id, result };
            writer.write_all(&encode_line(&reply).unwrap()).unwrap();
        }
    });
    let client = BlockingClient::connect(&socket, VERSION, DEADLINE).unwrap();
    let answer = client
        .request(&CliCommand::Host(HostCtl::Status), DEADLINE)
        .unwrap();
    assert_eq!(answer, json!({"done": true}));
    server.join().unwrap();
}

fn location(root: &std::path::Path, id: &str) -> Location {
    let folder = root.join(id);
    Location {
        id: id.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    }
}

#[test]
fn a_record_saved_by_repository_locations_reads_back_through_read_entries() {
    let directory = TempDir::new().unwrap();
    let path = directory
        .path()
        .join("state")
        .join("project-repositories.toml");
    let mut locations = RepositoryLocations::load(path.clone()).unwrap();
    let first = location(directory.path(), "one");
    let second = location(directory.path(), "two");
    locations.record(first.clone()).unwrap();
    locations.record(second.clone()).unwrap();
    let entries = read_entries(&path).unwrap();
    let seen: Vec<_> = entries
        .iter()
        .map(|entry| (entry.id.clone(), entry.folder.clone(), entry.state.clone()))
        .collect();
    assert_eq!(
        seen,
        [
            (first.id, first.folder, first.state),
            (second.id, second.folder, second.state)
        ]
    );
}

#[test]
fn a_missing_locations_file_is_empty_and_a_malformed_one_is_an_error_naming_it() {
    let directory = TempDir::new().unwrap();
    let missing: PathBuf = directory.path().join("missing.toml");
    assert_eq!(read_entries(&missing).unwrap(), []);
    let malformed = directory.path().join("malformed.toml");
    std::fs::write(&malformed, "[[project]\nid = ").unwrap();
    let error = read_entries(&malformed).unwrap_err();
    assert!(
        error.starts_with(&format!("reading {}:", malformed.display())),
        "{error}"
    );
}
