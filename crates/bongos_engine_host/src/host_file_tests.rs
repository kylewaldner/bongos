//! `host.json` as the engine host writes and reads it: the same bytes as before the record moved
//! to the command line's crate, an atomic write that leaves no temporary file behind, and the
//! system's liveness check through the host's own path.

use std::path::{Path, PathBuf};

use bongos_project_repo::Location;
use chrono::{TimeZone as _, Utc};
use tempfile::TempDir;

use crate::{HOST_FILE, HostInfo, HostMode, Moving, process_is, read_host_file, write_host_file};

/// `host.json` of a host process in the middle of a move, as the writer writes it.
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

fn location(root: &Path) -> Location {
    let folder = root.join("project");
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
    location
}

fn host_moving() -> HostInfo {
    HostInfo {
        pid: 4242,
        start_time: Some(987654),
        socket: Some(PathBuf::from("/state/hosts/0123456789ab.sock")),
        bongos_version: "0.1.0".to_string(),
        mode: HostMode::Host,
        started: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
        moving: Some(Moving {
            to_pid: 4343,
            to_start_time: Some(987700),
        }),
    }
}

fn temporary_files(state: &Path) -> Vec<String> {
    std::fs::read_dir(state)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&format!(".{HOST_FILE}")))
        .collect()
}

#[test]
fn host_file_reads_the_host_json_written_before() {
    let root = TempDir::new().unwrap();
    let location = location(root.path());
    let path = location.state.join(HOST_FILE);

    std::fs::write(&path, HOST_MOVING).unwrap();
    assert_eq!(read_host_file(&location), Some(host_moving()));

    std::fs::write(&path, WINDOW).unwrap();
    let window = read_host_file(&location).expect("a window record");
    assert_eq!(window.mode, HostMode::Window);
    assert_eq!(window.pid, 17);
    assert_eq!(window.start_time, None);
    assert_eq!(window.socket, None);
    assert_eq!(window.moving, None);
}

#[test]
fn host_file_writes_the_same_bytes_as_before() {
    let root = TempDir::new().unwrap();
    let location = location(root.path());
    let path = location.state.join(HOST_FILE);

    write_host_file(&location, &host_moving()).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), HOST_MOVING);

    let window: HostInfo = serde_json::from_str(WINDOW).unwrap();
    write_host_file(&location, &window).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), WINDOW);
    assert!(temporary_files(&location.state).is_empty());
}

#[test]
fn host_file_failed_write_leaves_no_temporary_file() {
    let root = TempDir::new().unwrap();
    let location = location(root.path());
    // A non-empty directory where `host.json` goes: the rename over it fails.
    let blocker = location.state.join(HOST_FILE);
    std::fs::create_dir_all(blocker.join("inside")).unwrap();

    assert!(write_host_file(&location, &host_moving()).is_err());
    assert!(blocker.join("inside").is_dir());
    assert_eq!(temporary_files(&location.state), Vec::<String>::new());
}

#[test]
fn host_file_start_time_is_the_workflow_start_time() {
    let pid = std::process::id();
    let core = bongos_core::process::start_time(pid);
    assert!(core.is_some(), "this process has a start time");
    assert_eq!(core, bongos_workflow::process::start_time(pid));
}

#[test]
fn host_file_window_id_is_live_through_the_host_check() {
    // Formed as the lanes form a window's id: `window-<pid>-<start>`.
    let pid = std::process::id();
    let start = bongos_workflow::process::start_time(pid).expect("own start time");
    let id = format!("window-{pid}-{start}");

    let rest = id.strip_prefix("window-").unwrap();
    let (pid_text, start_text) = rest.split_once('-').unwrap();
    let pid: u32 = pid_text.parse().unwrap();
    let start: u64 = start_text.parse().unwrap();

    assert!(process_is(pid, Some(start)));
    assert!(!process_is(pid, Some(start.wrapping_add(1))));
    assert!(!process_is(0, Some(start)));
}
