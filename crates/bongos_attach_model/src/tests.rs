use std::collections::HashSet;
use std::ffi::OsStr;

use serde_json::json;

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
