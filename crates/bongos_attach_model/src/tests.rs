use std::collections::HashSet;
use std::ffi::OsStr;

use bongos_mcp_model::{
    Dispatch, DispatchFlags, SessionIdentity, SessionKind, TOOLS, dispatch, dispatch_in,
};
use serde_json::{Value, json};

use super::*;

#[test]
fn env_value_is_on_only_for_exactly_one() {
    assert!(env_value_is_on(Some(OsStr::new("1"))));
    for value in ["1 ", " 1", "true", "01", "0", "", "11"] {
        assert!(!env_value_is_on(Some(OsStr::new(value))), "{value:?}");
    }
    assert!(!env_value_is_on(None));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(!env_value_is_on(Some(OsStr::from_bytes(b"\xff"))));
        assert!(!env_value_is_on(Some(OsStr::from_bytes(b"1\xff"))));
    }
}

#[test]
fn attach_requested_follows_the_flag_and_the_switch() {
    let on = Some(OsStr::new("1"));
    assert!(attach_requested(true, None));
    assert!(attach_requested(true, on));
    assert!(!attach_requested(false, None));
    assert_eq!(attach_requested(false, on), ATTACH_ENV_ON);
    assert!(!attach_requested(false, Some(OsStr::new("true"))));
    assert_eq!(AttachMode::from_requested(true), AttachMode::On);
    assert_eq!(AttachMode::from_requested(false), AttachMode::Off);
}

#[test]
fn fit_to_cap_never_upscales() {
    assert_eq!(fit_to_cap(800, 600, None), (800, 600));
    assert_eq!(fit_to_cap(800, 600, Some(2576)), (800, 600));
    assert_eq!(fit_to_cap(1568, 1000, None), (1568, 1000));
}

#[test]
fn fit_to_cap_default_and_aspect() {
    assert_eq!(fit_to_cap(3136, 1568, None), (1568, 784));
    assert_eq!(fit_to_cap(1000, 4000, Some(1000)), (250, 1000));
}

#[test]
fn fit_to_cap_clamps_the_cap() {
    assert_eq!(fit_to_cap(10_000, 5000, Some(10)), (256, 128));
    assert_eq!(fit_to_cap(10_000, 5000, Some(100_000)), (2576, 1288));
    assert_eq!(fit_to_cap(10_000, 5000, Some(0)), (256, 128));
}

#[test]
fn fit_to_cap_keeps_one_pixel() {
    assert_eq!(fit_to_cap(10_000, 1, None), (1568, 1));
    assert_eq!(fit_to_cap(0, 0, None), (1, 1));
}

#[test]
fn redaction_drops_image_data() {
    let result = json!({"content": [
        {"type": "image", "data": "QUJDREVGRw==", "mimeType": "image/png"},
        {"type": "text", "text": "{\"window\":3,\"width\":10,\"height\":20,\"scale\":2.0}"},
    ]});
    let out = redact_for_log("attach_screenshot", &result);
    assert_eq!(out, json!({"window": 3, "width": 10, "height": 20}));
    assert!(!out.to_string().contains("QUJDREVGRw"));

    let nested = json!({"shot": {"type": "image", "data": "SECRETDATA", "mimeType": "image/png"}});
    assert!(
        !redact_for_log("x", &nested)
            .to_string()
            .contains("SECRETDATA")
    );
}

#[test]
fn redaction_never_logs_a_token() {
    let secret = "tok-s3cr3t-value";
    let result = json!({"ok": true, "token": secret, "inner": [{"token": secret, "a": 1}]});
    let out = redact_for_log("attach_windows", &result);
    assert!(!out.to_string().contains(secret));
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["inner"][0]["a"], json!(1));
}

#[test]
fn attach_tools_are_ten_unique_names() {
    assert_eq!(ATTACH_TOOLS.len(), 10);
    let unique: HashSet<_> = ATTACH_TOOLS.iter().collect();
    assert_eq!(unique.len(), 10);
    assert!(ATTACH_TOOLS.iter().all(|name| name.starts_with("attach_")));
}

fn attach_agent() -> SessionIdentity {
    SessionIdentity {
        id: "attach".into(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: "attach agent".into(),
    }
}

const READY: DispatchFlags = DispatchFlags {
    writes_disabled: false,
    project_writes: false,
    records: false,
    initialized: true,
};

fn reply(dispatch: Dispatch) -> Value {
    match dispatch {
        Dispatch::Reply(line) | Dispatch::Initialized(line) => serde_json::from_str(&line).unwrap(),
        other => panic!("expected a reply, got {other:?}"),
    }
}

fn call(name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
    .to_string()
}

fn unknown_tool_text(dispatch: Dispatch) -> String {
    let reply = reply(dispatch);
    assert_eq!(reply["result"]["isError"], json!(true), "{reply}");
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn attach_catalog_lists_exactly_the_attach_tools() {
    let names: Vec<&str> = ATTACH_CATALOG.tools.iter().map(|tool| tool.name).collect();
    assert_eq!(names, ATTACH_TOOLS);
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    let listed = reply(dispatch_in(&ATTACH_CATALOG, &list, &attach_agent(), &READY));
    let listed: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ATTACH_TOOLS);
    let initialize = json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize" }).to_string();
    let fresh = DispatchFlags::default();
    let answer = reply(dispatch_in(
        &ATTACH_CATALOG,
        &initialize,
        &attach_agent(),
        &fresh,
    ));
    assert_eq!(answer["result"]["serverInfo"]["name"], json!("bongos-app"));
    assert_ne!(ATTACH_SERVER_NAME, "bongos");
}

#[test]
fn attach_catalog_refuses_mcp_tools_and_mcp_catalog_has_no_attach_tool() {
    for tool in &TOOLS {
        let text = unknown_tool_text(dispatch_in(
            &ATTACH_CATALOG,
            &call(tool.name, json!({})),
            &attach_agent(),
            &READY,
        ));
        assert!(text.contains("unknown tool"), "{}: {text}", tool.name);
    }
    assert!(TOOLS.iter().all(|tool| !tool.name.starts_with("attach_")));
    for name in ATTACH_TOOLS {
        let text = unknown_tool_text(dispatch(&call(name, json!({})), &attach_agent(), &READY));
        assert!(text.contains("unknown tool"), "{name}: {text}");
    }
}

#[test]
fn attach_calls_are_validated_against_their_types() {
    match dispatch_in(
        &ATTACH_CATALOG,
        &call("attach_press_keys", json!({ "keys": "ctrl-x ctrl-f" })),
        &attach_agent(),
        &READY,
    ) {
        Dispatch::Call { tool, input, .. } => {
            assert_eq!(tool.name, "attach_press_keys");
            assert_eq!(input, json!({ "keys": "ctrl-x ctrl-f" }));
        }
        other => panic!("expected a call, got {other:?}"),
    }
    let text = unknown_tool_text(dispatch_in(
        &ATTACH_CATALOG,
        &call("attach_click", json!({ "x": 1.0 })),
        &attach_agent(),
        &READY,
    ));
    assert!(
        text.contains("invalid arguments for attach_click"),
        "{text}"
    );
}

#[cfg(unix)]
mod unix {
    use std::os::unix::net::UnixListener;
    use std::path::Path;

    use bongos_mcp_model::SocketDirInputs;

    use super::super::*;

    fn inputs(data_dir: &Path) -> SocketDirInputs {
        SocketDirInputs {
            xdg_runtime_dir: None,
            data_dir: data_dir.to_path_buf(),
            custom_data_dir: true,
            uid: 0,
            pid: 1,
            host: false,
        }
    }

    #[test]
    fn attach_discovery_ignores_the_mcp_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let inputs = inputs(dir.path());
        assert!(!ATTACH_DISCOVERY.env_overrides);
        assert_eq!(
            ATTACH_DISCOVERY.socket_prefix,
            bongos_mcp_model::SocketKind::Attach.prefix()
        );
        let mcp = run.join("mcp-100.sock");
        std::fs::write(&mcp, b"").unwrap();
        let socket_env = || Some(mcp.clone().into_os_string());
        let token_env = || Some("chat-token".to_string());
        assert!(
            ATTACH_DISCOVERY
                .discover(socket_env(), token_env(), &inputs, &|_| true)
                .is_err()
        );
        std::fs::write(run.join(attach_socket_name(100)), b"").unwrap();
        std::fs::write(run.join(attach_token_name(100)), b"attach-token\n").unwrap();
        let found = ATTACH_DISCOVERY
            .discover(socket_env(), token_env(), &inputs, &|_| true)
            .unwrap();
        assert_eq!(
            found,
            (
                run.join(attach_socket_name(100)),
                "attach-token".to_string()
            )
        );
    }

    #[test]
    fn socket_names_round_trip() {
        assert_eq!(attach_socket_name(42), "attach-42.sock");
        assert_eq!(attach_token_name(42), "attach-42.token");
        assert_eq!(attach_socket_pid("attach-42.sock"), Some(42));
        for bad in [
            "attach-.sock",
            "attach-4x.sock",
            "mcp-42.sock",
            "attach-42.token",
            "attach--1.sock",
        ] {
            assert_eq!(attach_socket_pid(bad), None, "{bad}");
        }
    }

    #[test]
    fn live_attach_socket_finds_only_live_sockets_of_that_pid() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir_all(&run).unwrap();
        let inputs = inputs(dir.path());

        let live = run.join(attach_socket_name(100));
        let _listener = UnixListener::bind(&live).unwrap();
        assert_eq!(live_attach_socket(&inputs, 100), Some(live));
        assert_eq!(live_attach_socket(&inputs, 101), None);

        // A regular file with the right name is not a socket.
        std::fs::write(run.join(attach_socket_name(102)), b"").unwrap();
        assert_eq!(live_attach_socket(&inputs, 102), None);

        // A socket file nothing listens on is stale.
        let stale = run.join(attach_socket_name(103));
        drop(UnixListener::bind(&stale).unwrap());
        assert!(stale.exists());
        assert_eq!(live_attach_socket(&inputs, 103), None);
    }
}
