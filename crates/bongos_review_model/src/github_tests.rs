use crate::github::{
    ERROR_TEXT_MAX, FIX_LOGGED_OUT, FIX_MISSING, GH_HOST, GhError, GhRequest, GhStatus, GitHub,
    NewThread, RESOLVE_MUTATION, THREADS_QUERY, UNRESOLVE_MUTATION, auth_status_request, classify,
    classify_spawn_error, fetch_pr_request, fetch_stack_requests, fetch_threads_request,
    new_thread_request, percent_encode_query_value, pr_comment_request, reply_request,
    set_resolved_request, submit_review_request,
};
use crate::key::{PrKey, RefName, parse_pr_ref};
use crate::types::{Side, Verdict};

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

fn ref_name(name: &str) -> RefName {
    RefName::new(name).unwrap()
}

/// Bodies chosen to look like options, file reads, query syntax and shell commands.
const BODIES: &[&str] = &[
    "--paginate-body --hostname evil.example",
    "@/etc/shadow",
    "a&state=all?x=1&body=@-",
    "line one\nline two\n-X DELETE",
    "$(rm -rf ~) `whoami` ; | && > /tmp/out",
    "",
];

/// Thread ids and commits that look like options or file reads.
const IDS: &[&str] = &[
    "-XDELETE",
    "--method=DELETE",
    "@/etc/passwd",
    "PRRT_kwDOabc123",
];

/// Refs that `RefName` accepts but that look like file reads or query syntax.
const REFS: &[&str] = &["@/etc/passwd", "a&state=all", "x-=--y", "feature/one"];

fn all_requests(body: &str, id: &str, base: &RefName, head: &RefName) -> Vec<GhRequest> {
    let key = key();
    let mut requests = vec![
        auth_status_request(),
        fetch_pr_request(&key),
        fetch_threads_request(&key),
        reply_request(id, body),
        set_resolved_request(id, true),
        set_resolved_request(id, false),
        new_thread_request(
            &key,
            &NewThread {
                commit: id.to_string(),
                path: id.to_string(),
                line: 12,
                side: Side::Right,
                start_line: Some(10),
                body: body.to_string(),
            },
        ),
        new_thread_request(
            &key,
            &NewThread {
                commit: id.to_string(),
                path: "src/main.rs".to_string(),
                line: 3,
                side: Side::Left,
                start_line: None,
                body: body.to_string(),
            },
        ),
        pr_comment_request(&key, body),
        submit_review_request(&key, id, Verdict::RequestChanges, body),
    ];
    requests.extend(fetch_stack_requests(&key, base, head));
    requests
}

fn is_field_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Checks the argument rules every request keeps.
fn assert_args_safe(request: &GhRequest, body: &str) {
    let args = &request.args;
    assert!(
        args[0] == "api" || args[0] == "auth",
        "starts with a command: {args:?}"
    );
    if !body.is_empty() {
        for arg in args {
            assert!(!arg.contains(body), "body in args: {args:?}");
        }
    }
    let mut index = 1;
    let mut endpoints = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-F" => {
                let value = &args[index + 1];
                let (key, rest) = value.split_once('=').expect("-F takes key=value");
                assert!(is_field_key(key), "bad -F key: {value}");
                let is_int = !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit());
                assert!(
                    value == "body=@-" || is_int,
                    "-F carries only body=@- or integers: {value}"
                );
                if value == "body=@-" {
                    assert_eq!(request.stdin.as_deref(), Some(body), "body goes to stdin");
                }
                index += 2;
            }
            "-f" => {
                let value = &args[index + 1];
                let (key, _) = value.split_once('=').expect("-f takes key=value");
                assert!(is_field_key(key), "bad -f key: {value}");
                index += 2;
            }
            "-X" => {
                assert_eq!(args[index + 1], "POST");
                index += 2;
            }
            "--hostname" => {
                assert_eq!(args[index + 1], GH_HOST);
                index += 2;
            }
            "--paginate" | "status" => index += 1,
            _ => {
                assert!(
                    arg == "graphql" || arg.starts_with("repos/acme/billing/"),
                    "unexpected positional argument: {arg}"
                );
                assert!(
                    arg.bytes().all(|byte| byte.is_ascii_alphanumeric()
                        || matches!(
                            byte,
                            b'/' | b'?' | b'&' | b'=' | b'%' | b'-' | b'.' | b'_' | b'~'
                        )),
                    "endpoint holds only safe characters: {arg}"
                );
                endpoints += 1;
                index += 1;
            }
        }
    }
    assert!(endpoints <= 1, "one endpoint at most: {args:?}");
    if !args.iter().any(|arg| arg == "body=@-") {
        assert_eq!(request.stdin, None, "stdin only with body=@-: {args:?}");
    }
}

#[test]
fn every_request_keeps_bodies_in_stdin_and_values_in_raw_fields() {
    for body in BODIES {
        for id in IDS {
            for base in REFS {
                for head in REFS {
                    for request in all_requests(body, id, &ref_name(base), &ref_name(head)) {
                        assert_args_safe(&request, body);
                    }
                }
            }
        }
    }
}

#[test]
fn ids_and_commits_only_appear_attached_to_a_raw_field_key() {
    for id in IDS {
        for request in all_requests("hi", id, &ref_name("main"), &ref_name("topic")) {
            for (index, arg) in request.args.iter().enumerate() {
                if arg.contains(id) {
                    assert_eq!(request.args[index - 1], "-f", "{:?}", request.args);
                    let (_, value) = arg.split_once('=').unwrap();
                    assert_eq!(value, *id);
                }
            }
        }
    }
}

#[test]
fn bodies_are_sent_on_stdin_as_given() {
    for body in BODIES {
        let key = key();
        assert_eq!(reply_request("T", body).stdin.as_deref(), Some(*body));
        assert_eq!(pr_comment_request(&key, body).stdin.as_deref(), Some(*body));
        assert_eq!(
            submit_review_request(&key, "abc", Verdict::Approve, body)
                .stdin
                .as_deref(),
            Some(*body)
        );
    }
}

#[test]
fn stack_query_values_are_percent_encoded() {
    let [below, above] =
        fetch_stack_requests(&key(), &ref_name("a&state=all"), &ref_name("@/etc/passwd"));
    assert_eq!(
        below.args,
        [
            "api",
            "repos/acme/billing/pulls?head=acme%3Aa%26state%3Dall&state=all&per_page=100"
        ]
    );
    assert_eq!(
        above.args,
        [
            "api",
            "repos/acme/billing/pulls?base=%40%2Fetc%2Fpasswd&state=all&per_page=100"
        ]
    );
}

#[test]
fn percent_encoding_keeps_only_unreserved_characters() {
    assert_eq!(percent_encode_query_value("aZ09-._~"), "aZ09-._~");
    assert_eq!(percent_encode_query_value("a/b c+é"), "a%2Fb%20c%2B%C3%A9");
    assert_eq!(percent_encode_query_value(""), "");
}

#[test]
fn submit_review_sends_the_verdict_event_and_no_comments() {
    for verdict in [Verdict::Comment, Verdict::Approve, Verdict::RequestChanges] {
        let request = submit_review_request(&key(), "abc123", verdict, "looks good");
        assert_eq!(
            request.args,
            [
                "api",
                "-X",
                "POST",
                "repos/acme/billing/pulls/418/reviews",
                "-f",
                &format!("event={}", verdict.as_event()),
                "-f",
                "commit_id=abc123",
                "-F",
                "body=@-",
            ]
        );
        assert!(!request.args.iter().any(|arg| arg.contains("comments")));
    }
}

#[test]
fn set_resolved_picks_the_resolve_or_unresolve_mutation() {
    let resolve = set_resolved_request("T1", true);
    assert!(resolve.args.contains(&format!("query={RESOLVE_MUTATION}")));
    let unresolve = set_resolved_request("T1", false);
    assert!(
        unresolve
            .args
            .contains(&format!("query={UNRESOLVE_MUTATION}"))
    );
    assert!(resolve.args.contains(&"threadId=T1".to_string()));
}

#[test]
fn fetch_threads_follows_pages() {
    let request = fetch_threads_request(&key());
    assert!(request.args.contains(&"--paginate".to_string()));
    assert!(THREADS_QUERY.contains("pageInfo"));
    assert!(THREADS_QUERY.contains("$endCursor"));
    assert!(request.args.contains(&"owner=acme".to_string()));
    assert!(request.args.contains(&"name=billing".to_string()));
    assert!(request.args.contains(&"number=418".to_string()));
}

#[test]
fn new_thread_sends_the_range_on_one_side() {
    let request = new_thread_request(
        &key(),
        &NewThread {
            commit: "abc".to_string(),
            path: "src/lib.rs".to_string(),
            line: 12,
            side: Side::Left,
            start_line: Some(10),
            body: "why?".to_string(),
        },
    );
    assert_eq!(
        request.args,
        [
            "api",
            "-X",
            "POST",
            "repos/acme/billing/pulls/418/comments",
            "-f",
            "commit_id=abc",
            "-f",
            "path=src/lib.rs",
            "-F",
            "line=12",
            "-f",
            "side=LEFT",
            "-F",
            "start_line=10",
            "-f",
            "start_side=LEFT",
            "-F",
            "body=@-",
        ]
    );
    assert_eq!(request.stdin.as_deref(), Some("why?"));
}

#[test]
fn pr_comment_and_auth_status_use_fixed_endpoints() {
    assert_eq!(
        pr_comment_request(&key(), "x").args,
        [
            "api",
            "-X",
            "POST",
            "repos/acme/billing/issues/418/comments",
            "-F",
            "body=@-"
        ]
    );
    assert_eq!(
        auth_status_request().args,
        ["auth", "status", "--hostname", "github.com"]
    );
}

#[test]
fn classifies_a_missing_cli() {
    assert_eq!(
        classify(Some(127), "gh: command not found"),
        GhError::Missing
    );
    assert_eq!(
        classify(
            Some(127),
            "exec: \"gh\": executable file not found in $PATH"
        ),
        GhError::Missing
    );
    assert_eq!(classify(Some(127), ""), GhError::Missing);
    assert_eq!(
        classify_spawn_error(std::io::ErrorKind::NotFound),
        GhError::Missing
    );
    assert!(matches!(
        classify_spawn_error(std::io::ErrorKind::PermissionDenied),
        GhError::Other(_)
    ));
}

#[test]
fn classifies_a_logged_out_cli_with_the_fix_in_its_message() {
    for stderr in [
        "To get started with GitHub CLI, please run:  gh auth login",
        "You are not logged into any GitHub hosts. Run gh auth login to authenticate.",
        "HTTP 401: Bad credentials (https://api.github.com/graphql)",
    ] {
        assert_eq!(classify(Some(4), stderr), GhError::LoggedOut, "{stderr}");
    }
    assert!(GhError::LoggedOut.to_string().contains(FIX_LOGGED_OUT));
    assert!(GhError::Missing.to_string().contains(FIX_MISSING));
}

#[test]
fn classifies_network_failures_as_offline() {
    for stderr in [
        "error connecting to api.github.com",
        "Post \"https://api.github.com/graphql\": dial tcp: lookup api.github.com: Temporary failure in name resolution",
        "net/http: TLS handshake timeout",
        "read: connection reset by peer",
        "dial tcp 140.82.112.6:443: connect: network is unreachable",
    ] {
        assert_eq!(classify(Some(1), stderr), GhError::Offline, "{stderr}");
    }
}

#[test]
fn classifies_missing_pull_requests_as_not_found() {
    assert_eq!(
        classify(Some(1), "gh: Not Found (HTTP 404)"),
        GhError::NotFound
    );
    assert_eq!(
        classify(
            Some(1),
            "GraphQL: Could not resolve to a Repository with the name 'acme/nope'. (repository)"
        ),
        GhError::NotFound
    );
}

#[test]
fn classifies_other_failures_with_trimmed_text() {
    assert_eq!(
        classify(Some(1), "  something odd happened\n"),
        GhError::Other("something odd happened".to_string())
    );
    assert!(matches!(classify(None, "something odd"), GhError::Other(_)));
    // A server error is no offline GitHub here.
    assert_eq!(
        classify(Some(1), "HTTP 502: Bad Gateway\n"),
        GhError::Other("HTTP 502: Bad Gateway".to_string())
    );
}

#[test]
fn classify_never_panics_on_empty_or_huge_output() {
    assert!(matches!(classify(Some(1), ""), GhError::Other(_)));
    assert!(matches!(classify(None, ""), GhError::Other(_)));
    assert!(matches!(classify(Some(1), "  \n\t"), GhError::Other(_)));
    let huge = "é".repeat(10_000);
    match classify(Some(1), &huge) {
        GhError::Other(text) => assert!(text.len() <= ERROR_TEXT_MAX + '…'.len_utf8()),
        other => panic!("expected Other, got {other:?}"),
    }
}

#[test]
fn errors_map_to_cli_statuses() {
    assert_eq!(GhError::Missing.status(), Some(GhStatus::Missing));
    assert_eq!(GhError::LoggedOut.status(), Some(GhStatus::LoggedOut));
    assert_eq!(GhError::Offline.status(), Some(GhStatus::Offline));
    assert_eq!(GhError::NotFound.status(), None);
    assert_eq!(GhError::Other("x".to_string()).status(), None);
    assert_eq!(GhStatus::Ready.fix_text(), None);
    assert_eq!(GhStatus::Missing.fix_text(), Some(FIX_MISSING));
    assert_eq!(GhStatus::LoggedOut.fix_text(), Some(FIX_LOGGED_OUT));
    assert!(GhStatus::Offline.fix_text().is_some());
}

#[test]
fn the_github_trait_is_object_safe() {
    fn _assert(_: &dyn GitHub) {}
}

#[test]
fn every_phrase_of_a_class_gives_that_error() {
    let missing = [
        "executable file not found",
        "command not found",
        "no such file or directory",
    ];
    let logged_out = [
        "gh auth login",
        "not logged in",
        "authentication required",
        "bad credentials",
        "http 401",
    ];
    let offline = [
        "could not resolve host",
        "dial tcp",
        "timeout",
        "timed out",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "tls handshake",
        "connection reset",
        "temporary failure in name resolution",
        "error connecting to",
        "no such host",
        "i/o timeout",
    ];
    let not_found = ["http 404", "not found", "could not resolve to a"];
    for phrase in missing {
        assert_eq!(classify(Some(127), phrase), GhError::Missing, "{phrase}");
        assert_eq!(
            classify(Some(127), &phrase.to_uppercase()),
            GhError::Missing,
            "{phrase}"
        );
    }
    for phrase in logged_out {
        assert_eq!(classify(Some(1), phrase), GhError::LoggedOut, "{phrase}");
    }
    for phrase in offline {
        assert_eq!(classify(Some(1), phrase), GhError::Offline, "{phrase}");
    }
    for phrase in not_found {
        assert_eq!(classify(Some(1), phrase), GhError::NotFound, "{phrase}");
    }
    assert_eq!(
        classify(
            Some(1),
            "dial tcp: lookup api.github.com: no such host: not found"
        ),
        GhError::Offline
    );
    assert_eq!(
        classify(Some(1), "no such host, repository not found"),
        GhError::Offline
    );
}
