//! The checks `bongos --engine-host <id>` makes before it starts, run in this process: the probe
//! starts only when work, project repositories, workflows and lanes are on, and `--read <name>`
//! needs only work and project repositories.

use std::path::{Path, PathBuf};

use anyhow::Result;
use bongos_engine_host::ReadModes;
use bongos_project_repo::StateReader;
use gpui::{App, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::engine_host::{
    Exit, Mode, Started, apply_user_settings, init_agent_health, init_network, refusal, start,
};

const SETTINGS: [&str; 4] = ["work", "project_repository", "workflows", "lanes"];

/// Registers the settings the engine host checks and turns each of `SETTINGS` on except `off`.
fn with_settings(off: Option<&str>, cx: &mut App) {
    let store = SettingsStore::test(cx);
    cx.set_global(store);
    bongos_work::WorkSettings::register(cx);
    bongos_project_repo::ProjectRepositorySettings::register(cx);
    bongos_workflow::WorkflowsSettings::register(cx);
    bongos_lanes::LanesSettings::register(cx);
    let text = SETTINGS
        .iter()
        .map(|name| format!("\"{name}\": {{ \"enabled\": {} }}", Some(*name) != off))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!("{{ {text} }}");
    if let Err(exit) = apply_user_settings(&text, Path::new("settings.json"), cx) {
        panic!("the settings load: {exit:?}");
    }
}

/// A stand-in for the `status` mode the lanes register.
fn status(_args: &[String], _reader: &StateReader, _cx: &mut App) -> Result<String> {
    Ok("status".to_string())
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

/// Starts `mode` for `project-1` with each setting on except `off`, against an empty record of
/// project repositories in a fresh temporary directory.
fn started(mode: Mode, off: Option<&str>, cx: &mut TestAppContext) -> Result<Started, Exit> {
    let temp = tempfile::tempdir().expect("a temporary directory");
    let locations: PathBuf = temp.path().join("locations.toml");
    cx.update(|cx| {
        with_settings(off, cx);
        ReadModes::register("status", status, cx);
        start("project-1", mode, Some(locations.as_path()), cx)
    })
}

fn exit_of(result: Result<Started, Exit>) -> Exit {
    match result {
        Err(exit) => exit,
        Ok(Started::Ready) => panic!("started ready"),
        Ok(Started::Host) => panic!("started hosting"),
        Ok(Started::Read(_)) => panic!("started the read mode"),
    }
}

fn assert_refused(off: &str, cx: &mut TestAppContext) {
    let exit = exit_of(started(Mode::Probe, Some(off), cx));
    assert_eq!(exit.code, 1, "{exit:?}");
    assert!(
        exit.message.contains(&format!("({off}.enabled)")),
        "{exit:?}"
    );
}

#[gpui::test]
fn engine_host_probe_is_ready_with_every_setting_on(cx: &mut TestAppContext) {
    assert!(matches!(started(Mode::Probe, None, cx), Ok(Started::Ready)));
}

#[gpui::test]
fn engine_host_probe_refuses_while_work_is_off(cx: &mut TestAppContext) {
    assert_refused("work", cx);
}

#[gpui::test]
fn engine_host_probe_refuses_while_project_repositories_are_off(cx: &mut TestAppContext) {
    assert_refused("project_repository", cx);
}

#[gpui::test]
fn engine_host_probe_refuses_while_workflows_are_off(cx: &mut TestAppContext) {
    assert_refused("workflows", cx);
}

#[gpui::test]
fn engine_host_probe_refuses_while_lanes_are_off(cx: &mut TestAppContext) {
    assert_refused("lanes", cx);
}

#[gpui::test]
fn a_read_of_a_name_nothing_is_registered_under_exits_two(cx: &mut TestAppContext) {
    let exit = exit_of(started(
        Mode::Read(words(&["nosuchmode", "--json"])),
        None,
        cx,
    ));
    assert_eq!(exit.code, 2, "{exit:?}");
    assert!(exit.message.contains("nosuchmode"), "{exit:?}");
}

#[gpui::test]
fn a_read_of_a_registered_name_goes_on_to_the_project(cx: &mut TestAppContext) {
    // `status` is registered, so this gets past the registry and stops at the project, which
    // the empty record of project repositories does not have.
    let exit = exit_of(started(Mode::Read(words(&["status", "--json"])), None, cx));
    assert_eq!(exit.code, 1, "{exit:?}");
    assert!(
        exit.message.contains("no project repository project-1"),
        "{exit:?}"
    );
}

#[gpui::test]
fn a_read_runs_with_lanes_and_workflows_off(cx: &mut TestAppContext) {
    // `profile` is registered by no feature yet: the exit is the unknown name's, not a refused
    // setting's.
    for off in ["lanes", "workflows"] {
        let exit = exit_of(started(
            Mode::Read(words(&["profile", "show"])),
            Some(off),
            cx,
        ));
        assert_eq!(exit.code, 2, "{off}: {exit:?}");
        assert!(exit.message.contains("profile"), "{off}: {exit:?}");
    }
}

#[gpui::test]
fn a_read_refuses_while_work_or_project_repositories_are_off(cx: &mut TestAppContext) {
    for off in ["work", "project_repository"] {
        let exit = exit_of(started(Mode::Read(words(&["status"])), Some(off), cx));
        assert_eq!(exit.code, 1, "{off}: {exit:?}");
        assert!(
            exit.message.contains(&format!("({off}.enabled)")),
            "{off}: {exit:?}"
        );
    }
}

#[gpui::test]
fn the_engine_host_gets_a_real_http_client_and_the_slack_workflow_steps(cx: &mut TestAppContext) {
    const MARKER: &str = "bongos-engine-host-test/0";
    let temp = tempfile::tempdir().expect("a temporary directory");
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        gpui_tokio::init(cx);
        if let Err(exit) = init_network(MARKER, temp.path().join("slack"), cx) {
            panic!("the network starts: {exit:?}");
        }
        let http = cx.http_client();
        assert_eq!(
            http.user_agent().and_then(|agent| agent.to_str().ok()),
            Some(MARKER),
            "the window's client, not gpui's placeholder"
        );
        let builtins = bongos_workflow::BuiltinNodes::global(cx);
        assert!(builtins.get("slack-read").is_some());
        assert!(builtins.get("slack-post").is_some());
        assert!(bongos_slack_engine::SlackService::global(cx).is_some());
    });
}

// A host runs agent nodes with no window: it keeps the agent CLI health a window would, which the
// workflow engine reads its Claude check from. Chats are off here, so nothing is probed.
#[gpui::test]
fn the_engine_host_keeps_the_agent_cli_health(cx: &mut TestAppContext) {
    cx.update(|cx| {
        with_settings(None, cx);
        assert!(bongos_chat_engine::ChatHealth::global(cx).is_none());
        init_agent_health(cx);
        let health = bongos_chat_engine::ChatHealth::global(cx).expect("the health is kept");
        init_agent_health(cx);
        assert_eq!(
            bongos_chat_engine::ChatHealth::global(cx).map(|again| again.entity_id()),
            Some(health.entity_id())
        );
    });
}

/// A project whose `state.db` is stamped with a newer schema than this bongos knows: only the
/// stamp matters, so the file is a bare header.
fn project_of_a_newer_schema(root: &Path) -> bongos_project_repo::Location {
    let folder = root.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let mut header = vec![0u8; 100];
    header[60..64].copy_from_slice(&2u32.to_be_bytes());
    std::fs::write(state.join("state.db"), header).unwrap();
    bongos_project_repo::Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

// A host given a project written by a newer bongos says so in one line and exits 1 at once, with
// no wait for the open timeout, also when started from a checkout (which otherwise exits 3).
#[test]
fn a_host_of_a_project_of_a_newer_schema_exits_one_with_one_line() {
    let temp = tempfile::tempdir().unwrap();
    let location = project_of_a_newer_schema(temp.path());
    let message = match bongos_engine_host::open_host_writer(
        &location,
        &bongos_project_repo::StateApplyHooks::new(),
    ) {
        Err(message) => message,
        Ok(_) => panic!("the host took the writer of a newer project"),
    };
    assert!(bongos_engine_host::is_newer_schema_refusal(&message));
    for from_checkout in [false, true] {
        let exit = refusal(from_checkout, message.clone());
        assert_eq!(exit.code, 1);
        assert!(exit.message.ends_with(
            "the project's state was written by a newer bongos (schema 2; this bongos knows \
             schema 1); install a newer release"
        ));
        assert_eq!(exit.message.lines().count(), 1);
    }
    // Another refusal keeps its code.
    let other = refusal(true, "an engine host for p is already running".to_string());
    assert_eq!(
        other.code,
        bongos_engine_host::checkout::NOT_READY_EXIT_CODE
    );
    assert_eq!(refusal(false, "held".to_string()).code, 1);
}

#[test]
fn first_line_names_the_program_and_label() {
    let lines = crate::engine_host::start_lines("bongos-headless", "0.4.7", None, "0.4.7");
    assert_eq!(lines, ["starting bongos-headless 0.4.7"]);
}

#[test]
fn pin_line_only_when_the_pin_differs() {
    let same = crate::engine_host::start_lines("bongos", "0.4.7", Some("0.4.7"), "0.4.7");
    assert_eq!(same.len(), 1);
    let differs = crate::engine_host::start_lines("bongos", "0.4.7", Some("0.4.6"), "0.4.7");
    assert_eq!(
        differs,
        [
            "starting bongos 0.4.7",
            "this project pins 0.4.6; this is 0.4.7"
        ]
    );
}

#[test]
fn pin_of_ignores_missing_and_malformed_pins() {
    use crate::engine_host::pin_of;
    assert_eq!(
        pin_of("[release]\nversion = \"0.4.6\"\n").as_deref(),
        Some("0.4.6")
    );
    assert_eq!(pin_of(""), None);
    assert_eq!(pin_of("[release]\nversion = \"v1\"\n"), None);
    assert_eq!(pin_of("not = toml = at all"), None);
}

/// A runner engine's user settings layer is the profile's table: a settings file of the machine
/// that would turn lanes off is not read (here it is not even readable), and one engine without
/// a label reads it.
#[gpui::test]
fn a_runner_engine_reads_the_profile_table_and_never_the_user_settings_file(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("a temporary directory");
    let user_file = temp.path().join("settings.json");
    std::fs::write(&user_file, r#"{ "lanes": { "enabled": false } }"#).unwrap();
    let runner = bongos_engine_host::checkout::RunnerProfile {
        name: "mac".to_string(),
        settings_json: r#"{ "lanes": { "enabled": true } }"#.to_string(),
    };
    let lanes_on = |cx: &mut App| bongos_lanes::LanesSettings::get_global(cx).enabled;
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        bongos_lanes::LanesSettings::register(cx);

        // Without a label the machine's file is the layer.
        crate::engine_host::load_user_settings_from(&user_file, cx).unwrap();
        assert!(!lanes_on(cx));

        // With one the table is, even when the machine's file cannot be read at all.
        let unreadable = temp.path().join("a-directory");
        std::fs::create_dir(&unreadable).unwrap();
        let slack =
            crate::engine_host::load_settings_layer(Some(&runner), &unreadable, temp.path(), cx)
                .unwrap();
        assert_eq!(
            std::fs::read_to_string(slack).unwrap(),
            runner.settings_json
        );
        assert!(lanes_on(cx));
    });
}

// The engine host initializes the workflows, the lanes, the graph edits and the pools in the
// order `init_engine` does; with `workflows.project_writes` and `pools.enabled` on, both sinks a
// hosted job's writes land through are set: the documents sink (graph edits, whatever
// `graph_edits.enabled` says) and the queue push sink (the pools).
#[gpui::test]
fn the_engine_host_sets_the_document_and_queue_push_sinks(cx: &mut TestAppContext) {
    use bongos_workflow::project_writes::{document_sink, queue_push_sink};
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        bongos_work::WorkSettings::register(cx);
        bongos_project_repo::ProjectRepositorySettings::register(cx);
        let text = r#"{
            "work": { "enabled": true },
            "project_repository": { "enabled": true },
            "workflows": { "enabled": true, "project_writes": true },
            "lanes": { "enabled": true },
            "pools": { "enabled": true }
        }"#;
        if let Err(exit) = apply_user_settings(text, Path::new("settings.json"), cx) {
            panic!("the settings load: {exit:?}");
        }
        bongos_workflow::init(cx);
        bongos_lanes::init(cx);
        bongos_graph::init(cx);
        bongos_pools::init(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(document_sink(cx).is_some(), "the documents sink is set");
        assert!(queue_push_sink(cx).is_some(), "the queue push sink is set");
    });
}

// The nodes a host launches reach the host's own MCP server, whose socket is named after the host
// process. A test app cannot start that server (it binds a socket and fills the process-wide node
// seam), so this checks the options the host's MCP part builds it from: the host's inputs name
// this process's own `mcp-host-<pid>.sock` under the data directory, with no chat seam and a
// memory-only log.
#[cfg(unix)]
#[test]
fn the_host_mcp_options_name_a_socket_after_the_host_process() {
    use bongos_mcp::{LogChoice, McpDirs, ServerOptions};
    use bongos_mcp_model::host_socket_file_name;

    let temp = tempfile::tempdir().expect("a temporary directory");
    let dirs = McpDirs {
        data_dir: temp.path().to_path_buf(),
        custom_data_dir: true,
    };
    let options = ServerOptions::from_env(dirs.clone(), true, Default::default());
    assert!(options.socket.host);
    assert_eq!(options.socket.pid, std::process::id());
    assert!(!options.chat_seam);
    assert_eq!(options.log, LogChoice::Memory);
    let socket_dir = options.socket.candidates().remove(0).expect("a directory");
    assert_eq!(socket_dir, temp.path().join("run"));
    assert_eq!(
        options.socket.kind().file_name(options.socket.pid),
        host_socket_file_name(std::process::id())
    );
    // A window's options are not the host's.
    let window = ServerOptions::from_env(dirs, false, Default::default());
    assert!(!window.socket.host);
    assert!(window.chat_seam);
}
