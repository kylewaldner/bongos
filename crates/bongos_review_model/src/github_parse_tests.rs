use crate::github::GhError;
use crate::github_parse::{
    GHOST, Operation, ParseCause, ParseError, graphql_data, parse_comment_url, parse_pr,
    parse_reply, parse_set_resolved, parse_stack, parse_threads,
};
use crate::key::{PrKey, parse_pr_ref};
use crate::types::{Checks, PrState, Side, ThreadState};

const PR: &str = include_str!("../test-fixtures/pr.json");
const PR_FORK: &str = include_str!("../test-fixtures/pr_fork.json");
const PR_NO_CHECKS: &str = include_str!("../test-fixtures/pr_no_checks.json");
const PR_RENAMED_FIELD: &str = include_str!("../test-fixtures/pr_renamed_field.json");
const THREADS_PAGE1: &str = include_str!("../test-fixtures/threads_page1.json");
const THREADS_PAGE2: &str = include_str!("../test-fixtures/threads_page2.json");
const STACK_BELOW: &str = include_str!("../test-fixtures/stack_below.json");
const STACK_ABOVE: &str = include_str!("../test-fixtures/stack_above.json");
const REPLY_OK: &str = include_str!("../test-fixtures/reply_ok.json");
const RESOLVE_OK: &str = include_str!("../test-fixtures/resolve_ok.json");
const GRAPHQL_ERRORS: &str = include_str!("../test-fixtures/graphql_errors.json");

const TRICKY_BODY: &str = "--flag @/etc/passwd";

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

/// The two pages as `gh api graphql --paginate` prints them, one document after the other.
fn both_pages() -> String {
    format!("{THREADS_PAGE1}\n{THREADS_PAGE2}")
}

#[test]
fn pr_reads_metadata_and_counts_checks() {
    let pr = parse_pr(key(), PR).unwrap();
    assert_eq!(pr.key, key());
    assert_eq!(pr.title, "Retry failed invoice exports");
    assert_eq!(pr.state, PrState::Open);
    assert!(!pr.is_draft);
    assert_eq!(pr.author, "octo-dev");
    assert_eq!(pr.base_ref.as_str(), "main");
    assert_eq!(pr.head_ref.as_str(), "feature/retry-exports");
    assert_eq!(pr.head_oid, "3f2c1a9b8e7d6c5b4a39281706f5e4d3c2b1a090");
    assert!(!pr.is_cross_repository);
    assert_eq!(pr.labels, ["billing", "needs review"]);
    assert_eq!(pr.reviewers, ["mona", "payments-team"]);
    assert_eq!(pr.linked_issues, [17, 23]);
    assert_eq!(
        pr.checks,
        Checks {
            passed: 4,
            failed: 2,
            pending: 2
        }
    );
}

#[test]
fn pr_fork_head_with_deleted_author_and_failed_checks() {
    let pr = parse_pr(key(), PR_FORK).unwrap();
    assert!(pr.is_cross_repository);
    assert_eq!(pr.state, PrState::Merged);
    assert_eq!(pr.author, GHOST);
    assert_eq!(pr.head_ref.as_str(), "main");
    assert_eq!(
        pr.checks,
        Checks {
            passed: 0,
            failed: 5,
            pending: 2
        }
    );
}

#[test]
fn pr_null_rollup_has_no_checks() {
    let pr = parse_pr(key(), PR_NO_CHECKS).unwrap();
    assert_eq!(pr.state, PrState::Closed);
    assert!(pr.is_draft);
    assert_eq!(pr.checks, Checks::default());
}

#[test]
fn pr_renamed_field_names_the_operation_and_field() {
    let error = parse_pr(key(), PR_RENAMED_FIELD).unwrap_err();
    assert_eq!(
        error,
        ParseError {
            operation: Operation::FetchPr,
            cause: ParseCause::Missing("headRefName".to_string()),
        }
    );
    assert!(error.to_string().contains("fetch_pr"), "{error}");
}

#[test]
fn pr_invalid_ref_name_is_an_error() {
    let json = PR.replace("\"feature/retry-exports\"", "\"bad..ref\"");
    let error = parse_pr(key(), &json).unwrap_err();
    assert_eq!(error.operation, Operation::FetchPr);
    assert!(
        matches!(&error.cause, ParseCause::BadRef { field, .. } if field == "headRefName"),
        "{error:?}"
    );
}

#[test]
fn pr_unknown_state_or_conclusion_is_an_error() {
    let json = PR.replace("\"OPEN\"", "\"ARCHIVED\"");
    assert_eq!(
        parse_pr(key(), &json).unwrap_err().cause,
        ParseCause::Unexpected("state".to_string())
    );
    let json = PR.replace("\"NEUTRAL\"", "\"SOMETHING_NEW\"");
    assert_eq!(
        parse_pr(key(), &json).unwrap_err().cause,
        ParseCause::Unexpected("conclusion".to_string())
    );
    let json = PR.replace("\"isDraft\": false", "\"isDraft\": \"no\"");
    assert_eq!(
        parse_pr(key(), &json).unwrap_err().cause,
        ParseCause::Unexpected("isDraft".to_string())
    );
}

#[test]
fn pr_carries_option_like_body_unchanged() {
    let pr = parse_pr(key(), PR).unwrap();
    assert!(pr.body.contains(TRICKY_BODY), "{}", pr.body);
}

#[test]
fn threads_join_pages_in_order() {
    let threads = parse_threads(&both_pages()).unwrap();
    let ids: Vec<&str> = threads.iter().map(|thread| thread.id.as_str()).collect();
    assert_eq!(
        ids,
        ["PRRT_kwDOAAABc1", "PRRT_kwDOAAABc2", "PRRT_kwDOAAABc3"]
    );
}

#[test]
fn threads_pages_without_separator_still_join() {
    let stream = format!("{}{}", THREADS_PAGE1.trim(), THREADS_PAGE2.trim());
    assert_eq!(parse_threads(&stream).unwrap().len(), 3);
}

#[test]
fn threads_read_open_outdated_resolved_and_multi_line() {
    let threads = parse_threads(&both_pages()).unwrap();

    let open = &threads[0];
    assert_eq!(open.path, "src/export.rs");
    assert_eq!(open.line, Some(42));
    assert_eq!(open.start_line, None);
    assert_eq!(open.original_line, Some(40));
    assert_eq!(open.side, Side::Right);
    assert_eq!(open.state, ThreadState::Open);
    assert!(!open.outdated);
    assert!(open.diff_hunk.starts_with("@@ -38,6 +38,9 @@"));
    assert_eq!(open.comments.len(), 2);
    assert_eq!(open.comments[0].author, "mona");
    assert!(!open.comments[0].by_viewer);
    assert!(open.comments[1].by_viewer);
    assert_eq!(open.comments[1].created_at, "2026-03-02T11:00:00Z");

    let outdated = &threads[1];
    assert_eq!(outdated.line, None);
    assert_eq!(outdated.original_line, Some(7));
    assert!(outdated.outdated);
    assert_eq!(outdated.side, Side::Left);
    assert_eq!(outdated.comments[0].author, GHOST);

    let resolved = &threads[2];
    assert_eq!(resolved.state, ThreadState::Resolved);
    assert_eq!(resolved.start_line, Some(12));
    assert_eq!(resolved.line, Some(18));
}

#[test]
fn threads_carry_option_like_body_unchanged() {
    let threads = parse_threads(&both_pages()).unwrap();
    assert_eq!(threads[0].comments[1].body, TRICKY_BODY);
}

#[test]
fn threads_empty_input_is_an_error() {
    for input in ["", "  \n"] {
        assert_eq!(
            parse_threads(input).unwrap_err(),
            ParseError {
                operation: Operation::FetchThreads,
                cause: ParseCause::Empty,
            }
        );
    }
}

#[test]
fn threads_missing_last_page_is_an_error() {
    assert_eq!(
        parse_threads(THREADS_PAGE1).unwrap_err().cause,
        ParseCause::Truncated
    );
}

#[test]
fn threads_renamed_field_names_the_operation() {
    let stream = both_pages().replacen("\"isResolved\"", "\"resolved\"", 1);
    let error = parse_threads(&stream).unwrap_err();
    assert_eq!(error.operation, Operation::FetchThreads);
    assert_eq!(error.cause, ParseCause::Missing("isResolved".to_string()));
}

#[test]
fn threads_broken_page_is_an_error() {
    let stream = format!("{THREADS_PAGE1}\n{{\"data\": ");
    let error = parse_threads(&stream).unwrap_err();
    assert_eq!(error.operation, Operation::FetchThreads);
    assert!(
        matches!(error.cause, ParseCause::NotJson { .. }),
        "{error:?}"
    );
}

#[test]
fn stack_below_reads_merged_and_closed_with_deleted_fork() {
    let stack = parse_stack(STACK_BELOW).unwrap();
    assert_eq!(stack.len(), 2);
    assert_eq!(stack[0].key, parse_pr_ref("acme/billing#412").unwrap());
    assert_eq!(stack[0].state, PrState::Merged);
    assert_eq!(stack[0].head_ref.as_str(), "feature/export-queue");
    assert_eq!(stack[0].base_ref.as_str(), "main");
    assert_eq!(stack[1].state, PrState::Closed);
    assert_eq!(stack[1].head_ref.as_str(), "feature/export-queue");
}

#[test]
fn stack_above_reads_fork_head_by_its_ref() {
    let stack = parse_stack(STACK_ABOVE).unwrap();
    assert_eq!(stack.len(), 1);
    assert_eq!(stack[0].key, parse_pr_ref("acme/billing#421").unwrap());
    assert_eq!(stack[0].state, PrState::Open);
    assert_eq!(stack[0].title, "Show export retries in the dashboard");
    assert_eq!(stack[0].base_ref.as_str(), "feature/retry-exports");
    assert_eq!(stack[0].head_ref.as_str(), "feature/retry-dashboard");
}

#[test]
fn stack_errors_name_the_operation() {
    let error = parse_stack("{}").unwrap_err();
    assert_eq!(error.operation, Operation::FetchStack);
    let json = STACK_ABOVE.replace("\"merged_at\"", "\"mergedAt\"");
    assert_eq!(
        parse_stack(&json).unwrap_err(),
        ParseError {
            operation: Operation::FetchStack,
            cause: ParseCause::Missing("merged_at".to_string()),
        }
    );
    assert_eq!(parse_stack("[]").unwrap(), []);
}

#[test]
fn reply_returns_the_comment_with_body_unchanged() {
    let comment = parse_reply(REPLY_OK).unwrap();
    assert_eq!(comment.id, "PRRC_kwDOAAABd9");
    assert_eq!(comment.author, "octo-dev");
    assert_eq!(comment.body, TRICKY_BODY);
    assert!(comment.by_viewer);
}

#[test]
fn resolve_returns_thread_and_state() {
    let thread = parse_set_resolved(RESOLVE_OK, true).unwrap();
    assert_eq!(thread.id, "PRRT_kwDOAAABc1");
    assert!(thread.resolved);
    // The unresolve answer has another field name.
    let error = parse_set_resolved(RESOLVE_OK, false).unwrap_err();
    assert_eq!(error.operation, Operation::SetResolved);
    assert_eq!(
        error.cause,
        ParseCause::Missing("unresolveReviewThread.thread".to_string())
    );
}

#[test]
fn graphql_errors_fail_every_graphql_reader() {
    let expected = ParseCause::GraphQl("NOT_FOUND".to_string());
    assert_eq!(parse_reply(GRAPHQL_ERRORS).unwrap_err().cause, expected);
    assert_eq!(
        parse_set_resolved(GRAPHQL_ERRORS, true).unwrap_err(),
        ParseError {
            operation: Operation::SetResolved,
            cause: expected.clone(),
        }
    );
    assert_eq!(parse_pr(key(), GRAPHQL_ERRORS).unwrap_err().cause, expected);
    assert_eq!(parse_threads(GRAPHQL_ERRORS).unwrap_err().cause, expected);
    assert_eq!(
        graphql_data(Operation::NewThread, GRAPHQL_ERRORS)
            .unwrap_err()
            .operation,
        Operation::NewThread
    );
}

#[test]
fn graphql_errors_on_a_later_page_fail_the_read() {
    let stream = format!("{THREADS_PAGE1}\n{GRAPHQL_ERRORS}");
    assert_eq!(
        parse_threads(&stream).unwrap_err().cause,
        ParseCause::GraphQl("NOT_FOUND".to_string())
    );
}

#[test]
fn graphql_missing_data_is_an_error() {
    assert_eq!(
        parse_reply("{}").unwrap_err().cause,
        ParseCause::Missing("data".to_string())
    );
    assert_eq!(
        parse_reply("{\"data\": null}").unwrap_err().cause,
        ParseCause::Unexpected("data".to_string())
    );
    assert_eq!(
        parse_reply("{\"data\": {}, \"errors\": []}")
            .unwrap_err()
            .cause,
        ParseCause::Missing("addPullRequestReviewThreadReply.comment".to_string())
    );
}

#[test]
fn graphql_error_message_is_shortened_and_cleaned() {
    let kind = format!("BAD\n\u{202E}{}", "x".repeat(1000));
    let json =
        serde_json::json!({ "errors": [{ "type": kind }, { "type": "second" }] }).to_string();
    let ParseCause::GraphQl(text) = parse_reply(&json).unwrap_err().cause else {
        panic!("expected a GraphQL error");
    };
    assert!(!text.contains('\n'));
    assert!(!text.contains('\u{202E}'));
    assert!(text.len() < 260, "{}", text.len());
    assert!(text.ends_with("(and 1 more)"), "{text}");
}

#[test]
fn graphql_error_message_is_never_kept() {
    let json = serde_json::json!({ "errors": [{ "message": "SECRET-TEXT" }] }).to_string();
    assert_eq!(
        parse_reply(&json).unwrap_err().cause,
        ParseCause::GraphQl("unspecified error".to_string())
    );
}

#[test]
fn stack_owner_that_is_a_url_is_rejected() {
    let mut document: serde_json::Value = serde_json::from_str(STACK_ABOVE).unwrap();
    document[0]["base"]["repo"]["owner"]["login"] =
        serde_json::json!("https://github.com/evil/x/pull/7?");
    let json = document.to_string();
    let error = parse_stack(&json).unwrap_err();
    assert_eq!(error.operation, Operation::FetchStack);
    assert_eq!(error.cause, ParseCause::Unexpected("base.repo".to_string()));
}

#[test]
fn not_json_and_empty_are_errors() {
    assert_eq!(parse_pr(key(), "").unwrap_err().cause, ParseCause::Empty);
    assert!(matches!(
        parse_stack("not json").unwrap_err().cause,
        ParseCause::NotJson { .. }
    ));
}

#[test]
fn errors_never_hold_values() {
    // A body where a boolean belongs: the error names the field, not the text.
    let json = REPLY_OK.replace(
        "\"viewerDidAuthor\": true",
        "\"viewerDidAuthor\": \"SECRET-TEXT\"",
    );
    let error = parse_reply(&json).unwrap_err();
    assert!(!error.to_string().contains("SECRET-TEXT"), "{error}");
    let gh: GhError = error.into();
    let GhError::Other(text) = gh else {
        panic!("expected GhError::Other");
    };
    assert!(text.contains("reply"), "{text}");
    assert!(text.contains("viewerDidAuthor"), "{text}");
    assert!(!text.contains("SECRET-TEXT"), "{text}");
}

#[test]
fn comment_url_reads_html_url_of_a_rest_answer() {
    let json = r#"{"id": 7, "body": "--flag @/etc/passwd", "html_url": "https://github.com/acme/billing/pull/418#discussion_r7"}"#;
    assert_eq!(
        parse_comment_url(Operation::NewThread, json).unwrap(),
        "https://github.com/acme/billing/pull/418#discussion_r7"
    );
    let missing = parse_comment_url(Operation::PrComment, r#"{"id": 7}"#).unwrap_err();
    assert_eq!(missing.operation, Operation::PrComment);
    assert_eq!(missing.cause, ParseCause::Missing("html_url".to_string()));
    let empty = parse_comment_url(Operation::PrComment, r#"{"html_url": ""}"#).unwrap_err();
    assert_eq!(empty.cause, ParseCause::Unexpected("html_url".to_string()));
    assert_eq!(
        parse_comment_url(Operation::PrComment, "")
            .unwrap_err()
            .cause,
        ParseCause::Empty
    );
}
