use super::*;

/// The identity of a child that has run and been reaped, and its pid.
#[cfg(unix)]
#[allow(clippy::disallowed_methods)]
fn reaped_child() -> (ProcessIdentity, u32) {
    use std::process::Command;
    let mut child = Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    let identity = ProcessIdentity::of(pid);
    child.wait().expect("wait for true");
    (identity, pid)
}

#[test]
fn this_process_is_running() {
    let identity = ProcessIdentity::this();
    assert_eq!(identity.pid, std::process::id());
    assert!(identity.is_running());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn this_process_has_a_start_time() {
    let identity = ProcessIdentity::this();
    assert!(identity.start.is_some());
    assert_eq!(identity.start, start_time(std::process::id()));
    assert_eq!(identity, ProcessIdentity::of(std::process::id()));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn identity_with_another_start_is_not_running() {
    let this = ProcessIdentity::this();
    let start = this.start.expect("start time");
    for wrong in [Some(start + 1), Some(u64::MAX), None] {
        let identity = ProcessIdentity {
            pid: this.pid,
            start: wrong,
        };
        assert!(!identity.is_running(), "{identity}");
        assert!(!process_is(this.pid, wrong));
    }
    assert!(process_is(this.pid, Some(start)));
}

#[test]
fn pid_zero_is_not_running() {
    for start in [None, Some(0), Some(1)] {
        assert!(!process_is(0, start));
        assert!(!ProcessIdentity { pid: 0, start }.is_running());
    }
}

#[cfg(unix)]
#[test]
fn reaped_child_is_not_running() {
    let (identity, pid) = reaped_child();
    assert_eq!(identity.pid, pid);
    assert!(!identity.is_running());
    assert!(!ProcessIdentity::of(pid).is_running());
    assert_eq!(start_time(pid), None);
    assert!(!pid_exists(pid));
    assert!(!pid_alive(pid as i32));
}

#[test]
fn identity_displays_as_pid_and_start() {
    let with_start = ProcessIdentity {
        pid: 123,
        start: Some(456),
    };
    let without_start = ProcessIdentity {
        pid: 123,
        start: None,
    };
    assert_eq!(with_start.to_string(), "123-456");
    assert_eq!(without_start.to_string(), "123");
    assert_eq!("123-456".parse(), Ok(with_start));
    assert_eq!("123".parse(), Ok(without_start));
    for identity in [with_start, without_start, ProcessIdentity::this()] {
        assert_eq!(identity.to_string().parse(), Ok(identity));
    }
}

#[test]
fn identity_parse_rejects_bad_text() {
    for text in [
        "",
        "x",
        "-",
        "-5",
        "5-",
        "1-2-3",
        "1--2",
        "+1",
        "1-+2",
        " 1",
        "1 ",
        "1-x",
        "x-1",
        "1.5",
        "-1-2",
        // One more than `u32::MAX`, and than `u64::MAX`.
        "4294967296",
        "1-18446744073709551616",
    ] {
        let error = text.parse::<ProcessIdentity>().unwrap_err();
        assert!(error.to_string().contains(&format!("`{text}`")), "{error}");
    }
    assert_eq!(
        "4294967295-18446744073709551615".parse(),
        Ok(ProcessIdentity {
            pid: u32::MAX,
            start: Some(u64::MAX),
        })
    );
}

#[cfg(unix)]
#[test]
fn pid_exists_rules() {
    assert!(pid_exists(std::process::id()));
    assert!(!pid_exists(i32::MAX as u32 + 1));
    assert!(!pid_exists(u32::MAX));
}

#[cfg(not(unix))]
#[test]
fn pid_exists_is_false_without_kill() {
    assert!(!pid_exists(std::process::id()));
}

#[cfg(unix)]
#[test]
fn pid_alive_rules() {
    assert!(pid_alive(std::process::id() as i32));
    // Pids that name a group, not a process, are dead and never reach `kill`.
    assert!(!pid_alive(0));
    assert!(!pid_alive(-1));
    assert!(!pid_alive(i32::MIN));
    // No system gives out a pid this large (the limit is far lower), so `kill` answers `ESRCH`.
    assert!(!pid_alive(i32::MAX));
}

#[cfg(target_os = "linux")]
#[test]
fn parse_start_time_counts_after_the_last_parenthesis() {
    let tail = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 20 21";
    for name in ["bash", "a b", "a) b", "(x) (y)", ")", ""] {
        let text = format!("77 ({name}) {tail}\n");
        assert_eq!(linux::parse_start_time(&text), Some(424242), "{name:?}");
    }
    assert_eq!(linux::parse_start_time("77 (bash) S 1 2 3"), None);
    assert_eq!(linux::parse_start_time("no parenthesis"), None);
    assert_eq!(linux::parse_start_time(""), None);
    let garbled = "77 (bash) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 x 20";
    assert_eq!(linux::parse_start_time(garbled), None);
}

#[cfg(target_os = "linux")]
#[test]
fn start_time_of_this_process_matches_proc() {
    let text = std::fs::read_to_string("/proc/self/stat").expect("read /proc/self/stat");
    assert_eq!(
        start_time(std::process::id()),
        linux::parse_start_time(&text)
    );
}
