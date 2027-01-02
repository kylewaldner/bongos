use crate::alerts::*;

const PROJECT: &str = "project-7";
const SECRET: &str = "hunter2-token-value";
/// A fixed `now`; every other time in these tests is relative to it.
const NOW: u64 = 1_766_400_000;

fn keep(text: &str) -> String {
    text.to_string()
}

fn scrub_secret(text: &str) -> String {
    text.replace(SECRET, "<secret>")
}

/// Replaces every other whitespace-separated word with `<x>`.
fn scrub_every_other_word(text: &str) -> String {
    text.split(' ')
        .enumerate()
        .map(|(index, word)| if index % 2 == 1 { "<x>" } else { word })
        .collect::<Vec<_>>()
        .join(" ")
}

fn need(kind: NeedKind, subject: &str) -> Need {
    Need::new(
        kind,
        subject,
        "the task halted on a missing secret",
        vec!["line one".into(), "line two".into()],
        "bongos github release t-12",
    )
}

fn every_need() -> Vec<Need> {
    vec![
        need(NeedKind::NeedsYou, "t-12"),
        need(NeedKind::NeedsYou, "t-13"),
        need(NeedKind::RepairExhausted, "fixes#3"),
        need(NeedKind::RepairExhausted, "fixes#4"),
        need(NeedKind::VerifyFailed, "verify"),
        need(NeedKind::DispatchHeld, "verify"),
        need(NeedKind::DispatchHeld, "pause-over-limit"),
        need(NeedKind::WatcherAlert, "slow-tests:991"),
        need(NeedKind::WatcherAlert, "slow-tests:992"),
        need(NeedKind::WatcherAlert, "silence:991"),
        need(NeedKind::TimeLimit, "fixes#5"),
        need(NeedKind::StaleClaim, "fixes#6"),
    ]
}

#[test]
fn kind_words_round_trip() {
    let words: Vec<_> = NeedKind::ALL.iter().map(|kind| kind.word()).collect();
    assert_eq!(
        words,
        [
            "needs-you",
            "repair-exhausted",
            "verify-failed",
            "dispatch-held",
            "watcher",
            "time-limit",
            "stale-claim"
        ]
    );
    for kind in NeedKind::ALL {
        assert_eq!(NeedKind::from_word(kind.word()), Some(kind));
    }
    assert_eq!(NeedKind::from_word("needs_you"), None);
}

#[test]
fn the_same_need_gives_the_same_title_and_key_every_call() {
    for need in every_need() {
        let again = need.clone();
        assert_eq!(need.key(), again.key());
        assert_eq!(need.title(), again.title());
        assert_eq!(need.title(), need.title());
        let mut other_evidence = need.clone();
        other_evidence.evidence = vec!["something else".into()];
        other_evidence.reason = "another reason".into();
        assert_eq!(need.title(), other_evidence.title());
        assert_eq!(need.key(), other_evidence.key());
    }
}

#[test]
fn keys_and_titles_are_as_written() {
    let cases = [
        (
            NeedKind::NeedsYou,
            "t-12",
            "needs-you/t-12",
            "Needs you: task t-12",
        ),
        (
            NeedKind::RepairExhausted,
            "fixes#3",
            "repair-exhausted/fixes#3",
            "Repair out of attempts: fixes#3",
        ),
        (
            NeedKind::VerifyFailed,
            "verify",
            "verify-failed/verify",
            "Verify failed",
        ),
        (
            NeedKind::DispatchHeld,
            "verify",
            "dispatch-held/verify",
            "Dispatch held: verify not passed",
        ),
        (
            NeedKind::DispatchHeld,
            "pause-over-limit",
            "dispatch-held/pause-over-limit",
            "Pause longer than its limit",
        ),
        (
            NeedKind::WatcherAlert,
            "slow-tests:991",
            "watcher/slow-tests:991",
            "Watcher slow-tests: run 991",
        ),
        (
            NeedKind::TimeLimit,
            "fixes#5",
            "time-limit/fixes#5",
            "Job time limit: fixes#5",
        ),
        (
            NeedKind::StaleClaim,
            "fixes#6",
            "stale-claim/fixes#6",
            "Claimed too long: fixes#6",
        ),
    ];
    for (kind, subject, key, title) in cases {
        let need = need(kind, subject);
        assert_eq!(need.key(), key);
        assert_eq!(need.title(), title);
    }
}

#[test]
fn different_keys_give_different_titles() {
    let needs = every_need();
    for first in &needs {
        for second in &needs {
            assert_eq!(
                first.key() == second.key(),
                first.title() == second.title(),
                "{} and {}",
                first.key(),
                second.key()
            );
        }
    }
}

#[test]
fn the_marker_has_its_format_and_parses_back() {
    let key = "needs-you/t-12";
    let line = marker(PROJECT, key);
    assert!(line.starts_with("<!-- bongos-alert v1 project="));
    assert!(line.ends_with(" -->"));
    assert!(!line.contains(PROJECT));
    assert!(!line.contains("t-12"));
    assert!(
        line.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || " =-<!>".contains(c))
    );
    let parsed = parse_marker(&line).unwrap();
    assert_eq!(parsed, Marker::of(PROJECT, key));
    assert_eq!(parsed.project.len(), 16);
    assert_eq!(parsed.need.len(), 16);
    assert_ne!(parsed, Marker::of("other-project", key));
    assert_ne!(parsed, Marker::of(PROJECT, "needs-you/t-13"));
}

#[test]
fn the_marker_survives_a_scrub_that_replaces_every_other_word() {
    for need in every_need() {
        let body = render_body(PROJECT, &need, 3, NOW, &scrub_every_other_word).unwrap();
        assert!(body.ends_with(&marker(PROJECT, &need.key())));
        assert_eq!(parse_marker(&body), Some(Marker::of(PROJECT, &need.key())));
    }
}

#[test]
fn a_planted_secret_is_absent_from_every_text() {
    let need = Need::new(
        NeedKind::NeedsYou,
        "t-12",
        format!("the token {SECRET} was refused"),
        vec![format!("Authorization: {SECRET}"), "plain line".into()],
        "bongos github release t-12",
    );
    let body = render_body(PROJECT, &need, 1, NOW, &scrub_secret).unwrap();
    let comment = render_comment(&need, &scrub_secret);
    let closing = render_closing(&format!("released with {SECRET}"), &scrub_secret);
    for text in [&body, &comment, &closing] {
        assert!(!text.contains(SECRET), "{text}");
        assert!(text.contains("<secret>"), "{text}");
    }
    // The texts do carry what the secret was planted in, so the scrub was the one to cut it.
    assert!(
        render_body(PROJECT, &need, 1, NOW, &keep)
            .unwrap()
            .contains(SECRET)
    );
    assert!(render_comment(&need, &keep).contains(SECRET));
}

#[test]
fn the_body_has_status_reason_evidence_and_command() {
    let need = need(NeedKind::NeedsYou, "t-12");
    let body = render_body(PROJECT, &need, 4, NOW, &keep).unwrap();
    assert!(body.starts_with("the task halted on a missing secret\n"));
    assert!(body.contains("Seen on 4 passes, last at 2025-12-22 10:40 UTC."));
    assert!(body.contains("line one\nline two\n"));
    assert!(body.contains("bongos github release t-12"));
    let once = render_body(PROJECT, &need, 1, NOW, &keep).unwrap();
    assert!(once.contains("Seen on 1 pass, last at"));
    assert_eq!(body, render_body(PROJECT, &need, 4, NOW, &keep).unwrap());
}

const ROUTES: [&str; 5] = [
    "`github: release task` (C-c f G l)",
    "`github: clear pause` (C-c f G p)",
    "`queue: close`",
    "`github: set up`",
    "`github: cancel run`",
];

#[test]
fn a_need_without_a_window_renders_the_plain_body() {
    let need = need(NeedKind::NeedsYou, "t-12");
    assert_eq!(need.window, None);
    let body = render_body(PROJECT, &need, 4, NOW, &keep).unwrap();
    let expected = format!(
        "the task halted on a missing secret\n\nSeen on 4 passes, last at 2025-12-22 10:40 UTC.\n\nEvidence:\n\n```text\nline one\nline two\n```\n\nTo clear it, run:\n\n```text\nbongos github release t-12\n```\n\n{}",
        marker(PROJECT, "needs-you/t-12")
    );
    assert_eq!(body, expected);
}

#[test]
fn each_window_route_renders_before_the_command() {
    for route in ROUTES {
        let need = need(NeedKind::NeedsYou, "t-12").with_window(route);
        let body = render_body(PROJECT, &need, 1, NOW, &keep).unwrap();
        assert!(
            body.contains(&format!(
                "\nTo clear it, in the window run {route}, or run:\n\n```text\nbongos github release t-12\n```\n"
            )),
            "{body}"
        );
        assert!(!body.contains("\nTo clear it, run:"), "{body}");
        assert!(body.ends_with(&marker(PROJECT, &need.key())));
        assert_eq!(parse_marker(&body), Some(Marker::of(PROJECT, &need.key())));
        let scrubbed = render_body(PROJECT, &need, 1, NOW, &|text: &str| {
            text.replace("github:", "<x>")
        })
        .unwrap();
        assert!(!scrubbed.contains("`github:"), "{scrubbed}");
        assert_eq!(
            parse_marker(&scrubbed),
            Some(Marker::of(PROJECT, &need.key()))
        );
    }
    // A route on several lines is told on one.
    let need = need(NeedKind::NeedsYou, "t-12").with_window("`queue:\n   close`");
    let body = render_body(PROJECT, &need, 1, NOW, &keep).unwrap();
    assert!(body.contains("in the window run `queue: close`, or run:"));
}

#[test]
fn a_window_changes_no_key_title_marker_or_hash() {
    for plain in every_need() {
        let routed = plain.clone().with_window(ROUTES[0]);
        assert_eq!(routed.window.as_deref(), Some(ROUTES[0]));
        assert_eq!(routed.key(), plain.key());
        assert_eq!(routed.title(), plain.title());
        assert_eq!(render_title(&routed, &keep), render_title(&plain, &keep));
        let routed_body = render_body(PROJECT, &routed, 2, NOW, &keep).unwrap();
        let plain_body = render_body(PROJECT, &plain, 2, NOW, &keep).unwrap();
        assert_ne!(routed_body, plain_body);
        assert_eq!(parse_marker(&routed_body), parse_marker(&plain_body));
        assert_eq!(
            evidence_hash(&routed.evidence),
            evidence_hash(&plain.evidence)
        );
        assert_eq!(
            render_comment(&routed, &keep),
            render_comment(&plain, &keep)
        );
    }
}

#[test]
fn utc_times_are_formatted_without_the_clock() {
    assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
    assert_eq!(format_utc(951_782_400), "2000-02-29 00:00 UTC");
    assert_eq!(format_utc(1_766_400_000), "2025-12-22 10:40 UTC");
    assert_eq!(format_utc(4_102_444_799), "2099-12-31 23:59 UTC");
}

#[test]
fn a_body_without_a_marker_parses_as_none() {
    assert_eq!(parse_marker(""), None);
    assert_eq!(
        parse_marker("A person's own issue.\n\nNo marker here."),
        None
    );
}

#[test]
fn of_two_markers_the_last_wins() {
    let first = marker(PROJECT, "needs-you/t-12");
    let second = marker(PROJECT, "needs-you/t-13");
    let body = format!("text\n{first}\nmore text\n{second}\n");
    assert_eq!(
        parse_marker(&body),
        Some(Marker::of(PROJECT, "needs-you/t-13"))
    );
}

#[test]
fn malformed_marker_lines_are_rejected() {
    let good = "0123456789abcdef";
    let malformed = [
        format!("<!-- bongos-alert v2 project={good} need={good} -->"),
        format!("<!-- bongos-alert v1 project={good} need={good}-->"),
        format!("<!-- bongos-alert v1 project={good}  need={good} -->"),
        format!("<!-- bongos-alert v1 project=0123456789ABCDEF need={good} -->"),
        format!("<!-- bongos-alert v1 project=0123456789abcde need={good} -->"),
        format!("<!-- bongos-alert v1 project={good} need=0123456789abcdef0 -->"),
        format!("<!-- bongos-alert v1 project={good} need=0123456789abcdeg -->"),
        format!("<!-- bongos-alert v1 need={good} project={good} -->"),
        format!("text <!-- bongos-alert v1 project={good} need={good} -->"),
        format!("<!-- bongos-alert v1 project={good} need={good} --> text"),
        "<!-- bongos-alert v1 project= need= -->".to_string(),
    ];
    for line in &malformed {
        assert_eq!(parse_marker(line), None, "{line}");
    }
    let wellformed = format!("  <!-- bongos-alert v1 project={good} need={good} -->\r");
    assert_eq!(
        parse_marker(&wellformed),
        Some(Marker {
            project: good.into(),
            need: good.into()
        })
    );
}

#[test]
fn comment_due_on_a_changed_hash() {
    let last = NOW - 60;
    assert!(comment_due(last, "aaa", "bbb", NOW, 24));
    assert!(!comment_due(last, "aaa", "aaa", NOW, 24));
}

#[test]
fn comment_due_after_every_hours_by_moved_now() {
    let last = NOW;
    let every = 24;
    let period = every * 3600;
    assert!(!comment_due(last, "aaa", "aaa", last + period - 1, every));
    assert!(comment_due(last, "aaa", "aaa", last + period, every));
    assert!(comment_due(last, "aaa", "aaa", last + period + 1, every));
    // A `now` before the last comment saturates to no time passed.
    assert!(!comment_due(last, "aaa", "aaa", last - 10, every));
    assert!(!comment_due(0, "aaa", "aaa", NOW, u64::MAX));
}

#[test]
fn evidence_hash_is_stable_and_tells_lines_apart() {
    let lines = vec!["a".to_string(), "b".to_string()];
    let hash = evidence_hash(&lines);
    assert_eq!(hash.len(), 64);
    assert_eq!(hash, evidence_hash(&lines));
    assert_ne!(hash, evidence_hash(&["a\0b".to_string()]));
    assert_ne!(hash, evidence_hash(&["ab".to_string()]));
    assert_ne!(evidence_hash(&[]), evidence_hash(&[String::new()]));
}

#[test]
fn evidence_is_cut_to_eight_lines_of_two_hundred_characters() {
    let long = "é".repeat(300);
    let evidence: Vec<String> = (0..12).map(|_| long.clone()).collect();
    let need = Need::new(NeedKind::VerifyFailed, "verify", "failed", evidence, "x");
    assert_eq!(need.evidence.len(), 8);
    for line in &need.evidence {
        assert_eq!(line.chars().count(), 200);
    }
    // A need built by hand is bounded when it is rendered.
    let by_hand = Need {
        evidence: (0..12).map(|index| format!("{index}{long}")).collect(),
        ..need
    };
    let body = render_body(PROJECT, &by_hand, 1, NOW, &keep).unwrap();
    let comment = render_comment(&by_hand, &keep);
    for text in [&body, &comment] {
        assert!(text.contains("7é"));
        assert!(!text.contains("8é"));
        assert!(!text.contains(&"é".repeat(200)));
        assert!(text.contains(&"é".repeat(199)));
    }
}

#[test]
fn empty_evidence_renders_no_evidence() {
    let need = Need::new(NeedKind::VerifyFailed, "verify", "failed", vec![], "x");
    assert!(
        render_body(PROJECT, &need, 1, NOW, &keep)
            .unwrap()
            .contains("no evidence")
    );
    assert!(render_comment(&need, &keep).contains("no evidence"));
}

#[test]
fn the_small_texts_are_as_written() {
    assert_eq!(
        render_closing("the task was released.", &keep),
        "Cleared: the task was released. Closed by bongos."
    );
    assert_eq!(render_duplicate(41), "Duplicate of #41.");
    let need = need(NeedKind::NeedsYou, "t-12");
    assert!(render_comment(&need, &keep).starts_with("Still open: the task halted"));
    assert_eq!(
        render_title(&need, &|text: &str| text.replace("t-12", "<task>")),
        "Needs you: task <task>"
    );
}

fn full_record() -> AlertsRecord {
    AlertsRecord {
        repository: "owner/alerts".into(),
        sync: SyncFacts {
            at: NOW,
            outcome: SyncOutcome::Refused,
            reason: "token broader than issues: contents write on <repository 1>".into(),
            failed_passes: 2,
        },
        visibility: Visibility {
            checked_at: NOW - 3600,
            alert_public: true,
            project_private: true,
        },
        token: TokenCheck {
            checked_at: NOW - 3600,
            ok: false,
            reason: "contents write on <repository 1>".into(),
            probed: evidence_hash(&["owner/alerts".into()]),
        },
        open: vec![
            OpenIssue {
                key: "needs-you/t-12".into(),
                number: 41,
                url: "https://github.com/owner/alerts/issues/41".into(),
                title: "Needs you: task t-12".into(),
                clear: "bongos github release t-12".into(),
                opened_at: NOW - 10_000,
                seen: 4,
                last_comment_at: NOW - 10_000,
                evidence_hash: evidence_hash(&["a".into()]),
            },
            OpenIssue {
                key: "verify-failed/verify".into(),
                number: 42,
                ..OpenIssue::default()
            },
        ],
    }
}

#[test]
fn the_record_round_trips() {
    let record = full_record();
    let body = record.to_toml().unwrap();
    assert_eq!(AlertsRecord::parse(&body).unwrap(), record);
    assert!(body.contains("outcome = \"refused\""));
    assert!(body.contains("[[open]]"));
    assert_eq!(
        record.open_issue("verify-failed/verify").unwrap().number,
        42
    );
    assert!(record.open_issue("needs-you/t-99").is_none());
}

#[test]
fn a_record_missing_optional_tables_parses() {
    let record = AlertsRecord::parse(
        "repository = \"owner/alerts\"\n[sync]\nat = 5\noutcome = \"unreachable\"\nfuture = 1\n",
    )
    .unwrap();
    assert_eq!(record.repository, "owner/alerts");
    assert_eq!(record.sync.at, 5);
    assert_eq!(record.sync.outcome, SyncOutcome::Unreachable);
    assert_eq!(record.sync.reason, "");
    assert_eq!(record.visibility, Visibility::default());
    assert_eq!(record.token, TokenCheck::default());
    assert!(record.open.is_empty());

    let entry = AlertsRecord::parse("[[open]]\nkey = \"needs-you/t-1\"\nnumber = 7\n").unwrap();
    assert_eq!(entry.open[0].number, 7);
    assert_eq!(entry.open[0].seen, 0);
    assert!(AlertsRecord::parse("[[open]]\nnumber = 7\n").is_err());
    assert!(AlertsRecord::parse("[sync]\noutcome = \"maybe\"\n").is_err());
}

#[test]
fn the_sync_fails_the_pass_only_after_enough_failed_passes() {
    // A record written before the counter existed reads as no failed pass.
    let old = AlertsRecord::parse("[sync]\nat = 5\noutcome = \"unreachable\"\n").unwrap();
    assert_eq!(old.sync.failed_passes, 0);
    assert_eq!(failing_reason(&old), None);

    let mut record = AlertsRecord::default();
    record.sync = SyncFacts {
        at: NOW,
        outcome: SyncOutcome::Unreachable,
        reason: "offline".into(),
        failed_passes: ALERT_FAIL_AFTER - 1,
    };
    assert_eq!(failing_reason(&record), None);
    record.sync.failed_passes = ALERT_FAIL_AFTER;
    assert_eq!(
        failing_reason(&record).as_deref(),
        Some("the alert sync failed 3 passes in a row (unreachable): offline")
    );
    record.sync.outcome = SyncOutcome::Ok;
    assert_eq!(failing_reason(&record), None);
}

#[test]
fn an_empty_record_has_no_open_issues() {
    let record = AlertsRecord::parse("").unwrap();
    assert_eq!(record, AlertsRecord::default());
    assert!(record.open.is_empty());
    assert_eq!(
        AlertsRecord::parse(&record.to_toml().unwrap()).unwrap(),
        record
    );
}

#[test]
fn the_names_are_as_written() {
    assert_eq!(ALERTS_RECORD, "alerts");
    assert_eq!(ALERT_LABEL, "bongos-alert");
}
