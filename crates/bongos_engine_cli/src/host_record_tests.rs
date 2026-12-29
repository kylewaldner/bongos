use std::path::PathBuf;

use chrono::{TimeZone as _, Utc};

use super::*;

/// `host.json` of a host process in the middle of a move, as the engine host writes it.
const HOST_MOVING: &str = r#"{
  "pid": 4242,
  "start_time": 987654,
  "socket": "/state/hosts/0123456789ab.sock",
  "bongos_version": "0.1.0",
  "mode": "host",
  "started": "2026-01-02T03:04:05Z",
  "moving": {
    "to_pid": 4343,
    "to_start_time": 987700
  }
}"#;

/// `host.json` of a window serving no socket, with no start time and no move.
const WINDOW: &str = r#"{
  "pid": 17,
  "start_time": null,
  "socket": null,
  "bongos_version": "0.1.0",
  "mode": "window",
  "started": "2026-01-02T03:04:05Z"
}"#;

/// A move whose target reports no start time.
const MOVING_NO_START: &str = r#"{
  "pid": 4242,
  "start_time": 987654,
  "socket": "/state/hosts/0123456789ab.sock",
  "bongos_version": "0.1.0",
  "mode": "window",
  "started": "2026-01-02T03:04:05Z",
  "moving": {
    "to_pid": 4343
  }
}"#;

fn started() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
}

#[test]
fn host_record_reads_the_host_json_the_engine_host_writes() {
    let host: HostInfo = serde_json::from_str(HOST_MOVING).unwrap();
    assert_eq!(
        host,
        HostInfo {
            pid: 4242,
            start_time: Some(987654),
            socket: Some(PathBuf::from("/state/hosts/0123456789ab.sock")),
            bongos_version: "0.1.0".to_string(),
            mode: HostMode::Host,
            started: started(),
            moving: Some(Moving {
                to_pid: 4343,
                to_start_time: Some(987700),
            }),
        }
    );
    assert_eq!(serde_json::to_string_pretty(&host).unwrap(), HOST_MOVING);

    let window: HostInfo = serde_json::from_str(WINDOW).unwrap();
    assert_eq!(window.mode, HostMode::Window);
    assert_eq!(window.start_time, None);
    assert_eq!(window.socket, None);
    assert_eq!(window.moving, None);
    assert_eq!(serde_json::to_string_pretty(&window).unwrap(), WINDOW);

    let moving: HostInfo = serde_json::from_str(MOVING_NO_START).unwrap();
    assert_eq!(
        moving.moving,
        Some(Moving {
            to_pid: 4343,
            to_start_time: None,
        })
    );
    assert_eq!(
        serde_json::to_string_pretty(&moving).unwrap(),
        MOVING_NO_START
    );
}

#[test]
fn host_record_liveness_follows_the_check_it_is_given() {
    let host: HostInfo = serde_json::from_str(HOST_MOVING).unwrap();
    let writer_only = |pid: u32, start: Option<u64>| pid == 4242 && start == Some(987654);
    let nobody = |_: u32, _: Option<u64>| false;
    assert!(host.is_live_by(&writer_only));
    assert!(!host.moving.as_ref().unwrap().is_live_by(&writer_only));
    assert!(move_in_progress_by(&host, &writer_only).is_some());
    assert!(move_in_progress_by(&host, &nobody).is_none());
}

#[test]
fn host_record_of_this_process_is_live() {
    let info = HostInfo::this_process(HostMode::Window, None, "0.1.0", started());
    assert_eq!(info.pid, std::process::id());
    assert!(info.is_live());
    assert!(Moving::to(std::process::id()).is_live());
}
