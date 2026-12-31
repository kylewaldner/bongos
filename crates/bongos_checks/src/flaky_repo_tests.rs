//! Tests of the registry writer's repository in the app: which of the writer's changes are
//! leftovers, and the time its working copies are made at. Pure functions, no git.

use crate::flaky_repo::{copy_time, leftovers};

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

#[test]
fn a_change_waiting_for_its_pull_request_is_not_a_leftover() {
    let found = leftovers(
        ids(&["open", "landing", "sent", "abandoned-request"]),
        |id| id == "landing",
        |id| Ok::<_, String>(id == "sent"),
    );
    assert_eq!(found, ["open", "abandoned-request"]);
}

#[test]
fn a_change_whose_wait_cannot_be_read_is_kept() {
    let found = leftovers(
        ids(&["open", "unknown"]),
        |_| false,
        |id| {
            if id == "unknown" {
                Err("the state store is busy".to_string())
            } else {
                Ok(false)
            }
        },
    );
    assert_eq!(found, ["open"]);
}

#[test]
fn a_working_copy_is_made_at_the_injected_time() {
    let at = copy_time("2026-12-20T10:31:00Z").unwrap();
    assert_eq!(at.to_rfc3339(), "2026-12-20T10:31:00+00:00");
    let offset = copy_time("2026-12-20T12:31:00+02:00").unwrap();
    assert_eq!(offset, at);
    let error = copy_time("yesterday").unwrap_err();
    assert!(error.contains("not RFC 3339"), "{error}");
}
