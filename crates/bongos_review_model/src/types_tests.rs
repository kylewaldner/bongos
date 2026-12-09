use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::key::{RefName, parse_pr_ref};
use crate::types::{
    Checks, ChecksState, Comment, FileStatus, PrFile, PrState, PullRequest, Side, StackEntry,
    Thread, ThreadState, Verdict,
};

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
    let json = serde_json::to_string(value).unwrap();
    let back: T = serde_json::from_str(&json).unwrap();
    assert_eq!(&back, value, "{json}");
}

fn ref_name(name: &str) -> RefName {
    RefName::new(name).unwrap()
}

fn pull_request() -> PullRequest {
    PullRequest {
        key: parse_pr_ref("acme/billing#418").unwrap(),
        title: "Round invoices half-even".to_string(),
        state: PrState::Open,
        is_draft: false,
        author: "alice".to_string(),
        body: "Fixes rounding.\n\n- one\n- two".to_string(),
        base_ref: ref_name("invoice-rounding-1"),
        head_ref: ref_name("invoice-rounding-2"),
        head_oid: "9f3c2ab1".repeat(5),
        is_cross_repository: true,
        labels: vec!["billing".to_string()],
        reviewers: vec!["kyle".to_string()],
        linked_issues: vec![12, 40],
        checks: Checks {
            passed: 3,
            failed: 0,
            pending: 1,
        },
    }
}

fn thread() -> Thread {
    Thread {
        id: "PRRT_kwDO".to_string(),
        path: "src/money.rs".to_string(),
        line: None,
        start_line: Some(40),
        original_line: Some(42),
        side: Side::Left,
        state: ThreadState::Resolved,
        outdated: true,
        diff_hunk: "@@ -40,3 +40,3 @@\n-let a = 1;\n+let a = 2;".to_string(),
        comments: vec![Comment {
            id: "PRRC_kwDO".to_string(),
            author: "alice".to_string(),
            body: "Why \"half-up\"?".to_string(),
            created_at: "2026-01-02T03:04:05Z".to_string(),
            url: "https://github.com/acme/billing/pull/418#discussion_r1".to_string(),
            by_viewer: false,
        }],
    }
}

#[test]
fn pull_request_round_trips() {
    round_trip(&pull_request());
}

#[test]
fn files_round_trip() {
    for (status, old_path, binary) in [
        (FileStatus::Added, None, false),
        (FileStatus::Modified, None, false),
        (FileStatus::Deleted, None, false),
        (FileStatus::Renamed, Some("src/old.rs".to_string()), false),
        (FileStatus::Copied, Some("src/base.rs".to_string()), false),
        (FileStatus::TypeChanged, None, true),
    ] {
        round_trip(&PrFile {
            path: "src/new.rs".to_string(),
            old_path,
            status,
            added: 12,
            removed: 3,
            old_oid: "a".repeat(40),
            new_oid: "b".repeat(40),
            binary,
        });
    }
}

#[test]
fn threads_and_comments_round_trip() {
    round_trip(&thread());
    let mut open = thread();
    open.line = Some(42);
    open.side = Side::Right;
    open.state = ThreadState::Open;
    open.outdated = false;
    open.comments.clear();
    round_trip(&open);
}

#[test]
fn stack_entries_round_trip() {
    for state in [PrState::Open, PrState::Closed, PrState::Merged] {
        round_trip(&StackEntry {
            key: parse_pr_ref("acme/billing#412").unwrap(),
            title: "Parent".to_string(),
            state,
            base_ref: ref_name("main"),
            head_ref: ref_name("invoice-rounding-1"),
        });
    }
}

#[test]
fn enums_use_their_wire_words() {
    assert_eq!(word(&Side::Left), r#""LEFT""#);
    assert_eq!(word(&Side::Right), r#""RIGHT""#);
    assert_eq!(word(&Verdict::Comment), r#""COMMENT""#);
    assert_eq!(word(&Verdict::Approve), r#""APPROVE""#);
    assert_eq!(word(&Verdict::RequestChanges), r#""REQUEST_CHANGES""#);
    assert_eq!(word(&PrState::Merged), r#""merged""#);
    assert_eq!(word(&ThreadState::Resolved), r#""resolved""#);
    assert_eq!(word(&FileStatus::TypeChanged), r#""type_changed""#);
    assert_eq!(word(&ChecksState::Passed), r#""passed""#);
    for side in [Side::Left, Side::Right] {
        assert_eq!(word(&side), format!("\"{}\"", side.as_github()));
        round_trip(&side);
    }
    for verdict in [Verdict::Comment, Verdict::Approve, Verdict::RequestChanges] {
        assert_eq!(word(&verdict), format!("\"{}\"", verdict.as_event()));
        round_trip(&verdict);
    }
}

fn word<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap()
}

#[test]
fn a_cached_pull_request_with_an_unsafe_ref_does_not_load() {
    let mut json = serde_json::to_value(pull_request()).unwrap();
    json["base_ref"] = serde_json::Value::String("--upload-pack=touch".to_string());
    assert!(serde_json::from_value::<PullRequest>(json).is_err());

    let mut json = serde_json::to_value(pull_request()).unwrap();
    json["key"]["repo"] = serde_json::Value::String("..".to_string());
    assert!(serde_json::from_value::<PullRequest>(json).is_err());
}

#[test]
fn checks_state_follows_the_counts() {
    let checks = |passed, failed, pending| Checks {
        passed,
        failed,
        pending,
    };
    assert_eq!(checks(0, 0, 0).state(), ChecksState::None);
    assert_eq!(checks(4, 0, 0).state(), ChecksState::Passed);
    assert_eq!(checks(4, 0, 1).state(), ChecksState::Pending);
    assert_eq!(checks(4, 1, 1).state(), ChecksState::Failed);
    assert_eq!(Checks::default().state(), ChecksState::None);
    round_trip(&checks(4, 1, 1));
}
