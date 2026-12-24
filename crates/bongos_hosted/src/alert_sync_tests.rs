//! Tests of the alert sync over `FakeForge`'s issue host. Every time is passed in; nothing here
//! reads the clock.

use std::sync::Arc;

use bongos_forge::{
    CallOptions, FakeForge, Forge, ForgeError, IssueInfo, IssueRequest, IssueState, RepoRef,
};
use bongos_hosted_model::Alerts;
use bongos_hosted_model::alerts::{
    ALERT_LABEL, AlertsRecord, Need, NeedKind, SyncOutcome as Outcome, evidence_hash, marker,
    render_body,
};

use crate::alert_sync::{
    ALERT_CALLS_PER_PASS, ALERT_LIST_LIMIT, CallBudget, Collected, SyncInput, SyncOutcome, sync,
};

const REPO: &str = "owner/alerts";
const PROJECT: &str = "project-one";
const SECRET: &str = "hunter2-planted-secret";
const HOUR: u64 = 3600;
const T0: u64 = 1_766_400_000;

fn repo() -> RepoRef {
    RepoRef::parse(REPO).expect("a slug")
}

fn scrub(text: &str) -> String {
    text.replace(SECRET, "<secret>")
}

/// An issue host with the alert label made.
fn host() -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge
        .label_ensure(&CallOptions::default(), &repo(), ALERT_LABEL)
        .expect("the label");
    forge
}

fn need(subject: &str, evidence: &[&str]) -> Need {
    Need::new(
        NeedKind::NeedsYou,
        subject,
        format!("task {subject} halted"),
        evidence.iter().map(|line| line.to_string()).collect(),
        format!("bongos github release {subject}"),
    )
}

fn collected(needs: Vec<Need>) -> Collected {
    Collected {
        needs,
        complete: NeedKind::ALL.into_iter().collect(),
    }
}

fn settings() -> Alerts {
    Alerts::on_for_tests(REPO)
}

fn pass(
    forge: &FakeForge,
    collected: &Collected,
    record: Option<&AlertsRecord>,
    settings: &Alerts,
    now: u64,
) -> SyncOutcome {
    let repo = repo();
    let call = CallOptions::default();
    sync(&SyncInput {
        forge,
        call: &call,
        repo: &repo,
        project_id: PROJECT,
        collected,
        record,
        settings,
        scrub: &scrub,
        now,
    })
}

fn open_issues(forge: &FakeForge) -> Vec<IssueInfo> {
    forge
        .issues(&repo())
        .into_iter()
        .filter(|issue| issue.state == IssueState::Open)
        .collect()
}

fn calls_since(forge: &FakeForge, mark: usize, method: &str) -> usize {
    forge.calls()[mark..]
        .iter()
        .filter(|call| call.method == method)
        .count()
}

/// Opens an issue on the host as someone else would.
fn seed(forge: &FakeForge, title: &str, body: &str) -> u64 {
    forge
        .issue_open(
            &CallOptions::default(),
            &repo(),
            &IssueRequest {
                title: title.to_string(),
                body: body.to_string(),
                labels: vec![ALERT_LABEL.to_string()],
                assignees: Vec::new(),
            },
        )
        .expect("a seeded issue")
        .number
}

#[test]
fn one_need_over_four_passes_is_one_issue_with_silent_updates() {
    let forge = host();
    let settings = settings();
    let quiet = collected(vec![need("t-12", &["line one"])]);
    let mut record = pass(&forge, &quiet, None, &settings, T0).record;
    for hour in 1..4 {
        let mark = forge.calls().len();
        record = pass(&forge, &quiet, Some(&record), &settings, T0 + hour * HOUR).record;
        assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 1);
        assert_eq!(calls_since(&forge, mark, "issue_comment"), 0);
        assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    }
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert!(
        issues[0].body.contains("Seen on 4 passes"),
        "{}",
        issues[0].body
    );
    assert!(forge.issue_comments(&repo(), issues[0].number).is_empty());
    assert_eq!(record.open.len(), 1);
    assert_eq!(record.open[0].seen, 4);

    // Changed evidence is told in a comment.
    let changed = collected(vec![need("t-12", &["line two"])]);
    record = pass(&forge, &changed, Some(&record), &settings, T0 + 4 * HOUR).record;
    let comments = forge.issue_comments(&repo(), issues[0].number);
    assert_eq!(comments.len(), 1);
    assert!(comments[0].starts_with("Still open: task t-12 halted"));
    assert!(comments[0].contains("line two"));

    // The same evidence stays quiet until `update_every_hours` passed since the last comment.
    record = pass(&forge, &changed, Some(&record), &settings, T0 + 27 * HOUR).record;
    assert_eq!(forge.issue_comments(&repo(), issues[0].number).len(), 1);
    pass(&forge, &changed, Some(&record), &settings, T0 + 28 * HOUR);
    assert_eq!(forge.issue_comments(&repo(), issues[0].number).len(), 2);
    assert_eq!(forge.issues(&repo()).len(), 1);
}

#[test]
fn an_unchanged_body_is_not_written() {
    let forge = host();
    let settings = settings();
    let needs = collected(vec![need("t-1", &[])]);
    let record = pass(&forge, &needs, None, &settings, T0).record;
    // The same pass seen again renders a different count, so drop the count back by hand.
    let mut replay = record;
    replay.open[0].seen = 0;
    let mark = forge.calls().len();
    pass(&forge, &needs, Some(&replay), &settings, T0);
    assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 0);
    assert_eq!(forge.calls().len() - mark, 1);
}

#[test]
fn two_needs_are_two_issues() {
    let forge = host();
    let settings = settings();
    let needs = collected(vec![need("t-1", &["a"]), need("t-2", &["b"])]);
    let record = pass(&forge, &needs, None, &settings, T0).record;
    let record = pass(&forge, &needs, Some(&record), &settings, T0 + HOUR).record;
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].title, "Needs you: task t-1");
    assert_eq!(issues[1].title, "Needs you: task t-2");
    let keys: Vec<&str> = record.open.iter().map(|issue| issue.key.as_str()).collect();
    assert_eq!(keys, ["needs-you/t-1", "needs-you/t-2"]);
}

#[test]
fn clearing_one_need_closes_its_issue_with_a_note_and_leaves_the_other() {
    let forge = host();
    let settings = settings();
    let both = collected(vec![need("t-1", &["a"]), need("t-2", &["b"])]);
    let record = pass(&forge, &both, None, &settings, T0).record;
    let one = collected(vec![need("t-2", &["b"])]);
    let outcome = pass(&forge, &one, Some(&record), &settings, T0 + HOUR);
    let issues = forge.issues(&repo());
    assert_eq!(issues[0].state, IssueState::Closed);
    assert_eq!(issues[1].state, IssueState::Open);
    let note = forge.issue_comments(&repo(), issues[0].number);
    assert_eq!(note.len(), 1);
    assert!(note[0].starts_with("Cleared: "), "{}", note[0]);
    assert!(note[0].ends_with("Closed by bongos."), "{}", note[0]);
    assert!(forge.issue_comments(&repo(), issues[1].number).is_empty());
    assert_eq!(outcome.record.open.len(), 1);
    assert_eq!(outcome.record.open[0].key, "needs-you/t-2");
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
}

#[test]
fn a_need_that_returns_gets_a_fresh_issue() {
    let forge = host();
    let settings = settings();
    let present = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &present, None, &settings, T0).record;
    let record = pass(
        &forge,
        &collected(Vec::new()),
        Some(&record),
        &settings,
        T0 + HOUR,
    )
    .record;
    assert!(record.open.is_empty());
    let record = pass(&forge, &present, Some(&record), &settings, T0 + 2 * HOUR).record;
    let issues = forge.issues(&repo());
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].state, IssueState::Closed);
    assert_eq!(issues[1].state, IssueState::Open);
    assert_eq!(record.open[0].number, issues[1].number);
}

#[test]
fn a_need_whose_issue_a_person_closed_gets_a_fresh_issue() {
    let forge = host();
    let settings = settings();
    let present = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &present, None, &settings, T0).record;
    forge
        .issue_close(&CallOptions::default(), &repo(), 1, None)
        .expect("closed");
    let record = pass(&forge, &present, Some(&record), &settings, T0 + HOUR).record;
    assert_eq!(open_issues(&forge).len(), 1);
    assert_eq!(record.open[0].number, 2);
}

#[test]
fn an_incomplete_kind_closes_nothing() {
    let forge = host();
    let settings = settings();
    let present = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &present, None, &settings, T0).record;
    let mut unread = collected(Vec::new());
    unread.complete.remove(&NeedKind::NeedsYou);
    let mark = forge.calls().len();
    let outcome = pass(&forge, &unread, Some(&record), &settings, T0 + HOUR);
    assert_eq!(forge.calls().len() - mark, 1, "only the listing");
    assert_eq!(open_issues(&forge).len(), 1);
    assert_eq!(outcome.record.open, record.open);
}

#[test]
fn an_issue_without_a_marker_or_of_another_project_is_untouched() {
    let forge = host();
    let settings = settings();
    let present = need("t-1", &["a"]);
    let own = seed(&forge, "A person's own issue", "Please look at this.");
    let other_body = render_body("project-two", &present, 1, T0, &scrub).expect("a body");
    let other = seed(&forge, "Needs you: task t-1", &other_body);
    let before = forge.issues(&repo());

    let record = pass(&forge, &collected(vec![present]), None, &settings, T0).record;
    assert_eq!(open_issues(&forge).len(), 3, "its own issue is opened");
    let record = pass(
        &forge,
        &collected(vec![need("t-1", &["b"])]),
        Some(&record),
        &settings,
        T0 + HOUR,
    )
    .record;
    pass(
        &forge,
        &collected(Vec::new()),
        Some(&record),
        &settings,
        T0 + 2 * HOUR,
    );

    let after = forge.issues(&repo());
    for number in [own, other] {
        let index = (number - 1) as usize;
        assert_eq!(after[index], before[index]);
        assert!(forge.issue_comments(&repo(), number).is_empty());
    }
    assert_eq!(after[2].state, IssueState::Closed);
}

#[test]
fn an_issue_opened_before_the_record_was_saved_is_adopted() {
    let forge = host();
    let settings = settings();
    let present = collected(vec![need("t-1", &["a"])]);
    // The first sync opened the issue, then its record was lost.
    pass(&forge, &present, None, &settings, T0);
    let mark = forge.calls().len();
    let outcome = pass(&forge, &present, None, &settings, T0 + HOUR);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_comment"), 0);
    assert_eq!(forge.issues(&repo()).len(), 1);
    assert_eq!(outcome.record.open.len(), 1);
    assert_eq!(outcome.record.open[0].number, 1);
    assert_eq!(outcome.record.open[0].key, "needs-you/t-1");
    assert_eq!(outcome.record.open[0].seen, 1);
    assert_eq!(
        outcome.record.open[0].evidence_hash,
        evidence_hash(&["a".to_string()])
    );
}

#[test]
fn an_unknown_issue_is_closed_only_when_every_kind_was_read() {
    let forge = host();
    let settings = settings();
    let body = render_body(PROJECT, &need("t-9", &["a"]), 1, T0, &scrub).expect("a body");
    let number = seed(&forge, "Needs you: task t-9", &body);

    // A kind left unread may still hold its need: the issue is left open with a note.
    let mut partial = collected(Vec::new());
    partial.complete.remove(&NeedKind::VerifyFailed);
    let mark = forge.calls().len();
    let outcome = pass(&forge, &partial, None, &settings, T0 + HOUR);
    assert_eq!(calls_since(&forge, mark, "issue_close"), 0);
    assert_eq!(open_issues(&forge).len(), 1);
    assert!(forge.issue_comments(&repo(), number).is_empty());
    assert!(outcome.notes.iter().any(|note| note.contains("left open")));

    // With every kind read and no need of its hash, it is closed with the closing note.
    let outcome = pass(
        &forge,
        &collected(Vec::new()),
        None,
        &settings,
        T0 + 2 * HOUR,
    );
    assert!(open_issues(&forge).is_empty());
    let note = forge.issue_comments(&repo(), number);
    assert_eq!(note.len(), 1);
    assert!(note[0].starts_with("Cleared: "), "{}", note[0]);
    assert!(outcome.record.open.is_empty());
    assert!(!outcome.notes.iter().any(|note| note.contains("left open")));
}

#[test]
fn a_recorded_issue_past_a_full_listing_is_kept_and_closed_later() {
    let forge = host();
    let settings = settings();
    let record = pass(
        &forge,
        &collected(vec![need("t-1", &["a"]), need("t-2", &["b"])]),
        None,
        &settings,
        T0,
    )
    .record;
    let notes: Vec<u64> = (0..ALERT_LIST_LIMIT)
        .map(|index| seed(&forge, &format!("Note {index}"), "No marker here."))
        .collect();

    // Both issues are past the listing's end and both needs are gone: nothing is closed and
    // the record still holds both.
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(Vec::new()),
        Some(&record),
        &settings,
        T0 + HOUR,
    );
    assert_eq!(calls_since(&forge, mark, "issue_close"), 0);
    assert_eq!(outcome.record.open, record.open);

    // Once the listing reaches them, they are closed.
    for number in &notes[..3] {
        forge
            .issue_close(&CallOptions::default(), &repo(), *number, None)
            .expect("closed");
    }
    let outcome = pass(
        &forge,
        &collected(Vec::new()),
        Some(&outcome.record),
        &settings,
        T0 + 2 * HOUR,
    );
    let issues = forge.issues(&repo());
    assert_eq!(issues[0].state, IssueState::Closed);
    assert_eq!(issues[1].state, IssueState::Closed);
    assert!(outcome.record.open.is_empty());
}

#[test]
fn two_open_issues_of_one_marker_fold_to_the_lowest() {
    let forge = host();
    let settings = settings();
    let present = need("t-1", &["a"]);
    let body = render_body(PROJECT, &present, 1, T0, &scrub).expect("a body");
    let low = seed(&forge, "Needs you: task t-1", &body);
    let high = seed(&forge, "Needs you: task t-1", &body);
    let outcome = pass(
        &forge,
        &collected(vec![present]),
        None,
        &settings,
        T0 + HOUR,
    );
    let issues = forge.issues(&repo());
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].state, IssueState::Open);
    assert_eq!(issues[1].state, IssueState::Closed);
    assert_eq!(
        forge.issue_comments(&repo(), high),
        [format!("Duplicate of #{low}.")]
    );
    assert_eq!(outcome.record.open[0].number, low);
}

#[test]
fn a_listing_at_its_limit_opens_nothing_and_still_updates_and_closes() {
    let forge = host();
    let settings = settings();
    let record = pass(
        &forge,
        &collected(vec![need("t-1", &["a"]), need("t-2", &["b"])]),
        None,
        &settings,
        T0,
    )
    .record;
    for index in 0..(ALERT_LIST_LIMIT - 2) {
        seed(&forge, &format!("Note {index}"), "No marker here.");
    }
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"]), need("t-3", &["c"])]),
        Some(&record),
        &settings,
        T0 + HOUR,
    );
    assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 1);
    assert_eq!(calls_since(&forge, mark, "issue_close"), 1);
    let issues = forge.issues(&repo());
    assert!(issues[0].body.contains("Seen on 2 passes"));
    assert_eq!(issues[1].state, IssueState::Closed);
    assert!(outcome.notes.iter().any(|note| note.contains("limit")));
    let keys: Vec<&str> = outcome
        .record
        .open
        .iter()
        .map(|issue| issue.key.as_str())
        .collect();
    assert_eq!(keys, ["needs-you/t-1"]);
}

#[test]
fn the_call_over_the_budget_is_never_made_and_the_next_pass_finishes() {
    let forge = host();
    let settings = settings();
    let many: Vec<Need> = (0..45)
        .map(|index| need(&format!("t-{index}"), &["a"]))
        .collect();
    let needs = collected(many);
    let mark = forge.calls().len();
    let first = pass(&forge, &needs, None, &settings, T0);
    assert_eq!(forge.calls().len() - mark, ALERT_CALLS_PER_PASS as usize);
    assert_eq!(open_issues(&forge).len(), 39);
    assert_eq!(first.record.sync.outcome, Outcome::Ok);
    assert!(first.notes.iter().any(|note| note.contains("next pass")));
    assert_eq!(first.record.open.len(), 39);

    let mark = forge.calls().len();
    let second = pass(&forge, &needs, Some(&first.record), &settings, T0 + HOUR);
    assert!(forge.calls().len() - mark <= ALERT_CALLS_PER_PASS as usize);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 6);
    assert_eq!(open_issues(&forge).len(), 45);
    assert_eq!(forge.issues(&repo()).len(), 45);
    assert_eq!(second.record.open.len(), 45);
}

#[test]
fn a_budget_spent_refuses_every_call() {
    let mut budget = CallBudget::new(2);
    assert!(budget.take());
    assert!(budget.take());
    assert!(!budget.take());
    assert_eq!(budget.left(), 0);
}

#[test]
fn each_forge_error_ends_the_sync_as_unreachable() {
    let cases = [
        (ForgeError::Offline, "offline"),
        (ForgeError::NotFound, "not found"),
        (ForgeError::Denied, "denied"),
        (ForgeError::Forbidden, "denied"),
        (ForgeError::RateLimited { resets_at: None }, "rate limited"),
        (
            ForgeError::Other(format!("the host said {SECRET}")),
            "the host said <secret>",
        ),
    ];
    for (error, word) in cases {
        let forge = host();
        let settings = settings();
        let record = pass(
            &forge,
            &collected(vec![need("t-1", &["a"])]),
            None,
            &settings,
            T0,
        )
        .record;
        forge.inject_issue_failure(error);
        let mark = forge.calls().len();
        let outcome = pass(
            &forge,
            &collected(vec![need("t-2", &["b"])]),
            Some(&record),
            &settings,
            T0 + HOUR,
        );
        assert_eq!(forge.calls().len() - mark, 1, "{word}: only the listing");
        assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable, "{word}");
        assert_eq!(outcome.record.sync.reason, word);
        assert_eq!(outcome.record.sync.at, T0 + HOUR);
        assert_eq!(outcome.record.open, record.open, "{word}");
        assert_eq!(open_issues(&forge).len(), 1, "{word}");
    }
}

#[test]
fn a_later_failure_keeps_what_was_done() {
    let forge = host();
    let quiet = settings();
    let kept = need("t-1", &["a"]);
    let record = pass(&forge, &collected(vec![kept.clone()]), None, &quiet, T0).record;
    let duplicate = seed(
        &forge,
        "Needs you: task t-1",
        &forge.issues(&repo())[0].body,
    );
    forge.refuse_assignee(&repo(), "refused");
    let mut refusing = settings();
    refusing.assignees = vec!["refused".to_string()];
    let outcome = pass(
        &forge,
        &collected(vec![kept, need("t-2", &["b"])]),
        Some(&record),
        &refusing,
        T0 + HOUR,
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "assignee refused: refused");
    assert_eq!(
        forge.issues(&repo())[(duplicate - 1) as usize].state,
        IssueState::Closed
    );
    assert_eq!(outcome.record.open.len(), 1);
    assert_eq!(outcome.record.open[0].seen, 2);
}

#[test]
fn a_planted_secret_is_never_written() {
    let forge = host();
    let settings = settings();
    let secret_need = |evidence: &str| {
        Need::new(
            NeedKind::RepairExhausted,
            format!("fixes#{SECRET}"),
            format!("the item used {SECRET} and ran out"),
            vec![format!("{evidence} {SECRET}")],
            format!("bongos queue close fixes#{SECRET} --reason done"),
        )
    };
    let record = pass(
        &forge,
        &collected(vec![secret_need("one")]),
        None,
        &settings,
        T0,
    )
    .record;
    let record = pass(
        &forge,
        &collected(vec![secret_need("two")]),
        Some(&record),
        &settings,
        T0 + HOUR,
    )
    .record;
    pass(
        &forge,
        &collected(Vec::new()),
        Some(&record),
        &settings,
        T0 + 2 * HOUR,
    );
    let issues = forge.issues(&repo());
    assert_eq!(issues.len(), 1);
    let comments = forge.issue_comments(&repo(), issues[0].number);
    assert_eq!(comments.len(), 2, "one follow-up and the closing note");
    let written = [issues[0].title.clone(), issues[0].body.clone()]
        .into_iter()
        .chain(comments);
    for text in written {
        assert!(!text.contains(SECRET), "{text}");
    }
    let key = format!("repair-exhausted/fixes#{SECRET}");
    assert!(issues[0].body.ends_with(&marker(PROJECT, &key)));
}

#[test]
fn with_no_record_and_no_issues_each_need_opens_one_issue_and_a_record() {
    let forge = host();
    let mut settings = settings();
    settings.assignees = vec!["octocat".to_string()];
    let needs = collected(vec![
        need("t-1", &["a"]),
        Need::new(
            NeedKind::VerifyFailed,
            "verify",
            "the verify run failed",
            Vec::new(),
            "bongos github set-up",
        ),
        Need::new(
            NeedKind::DispatchHeld,
            "pause-over-limit",
            "the pause outlived its limit",
            Vec::new(),
            "bongos github clear-pause",
        ),
    ]);
    let outcome = pass(&forge, &needs, None, &settings, T0);
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 3);
    for issue in &issues {
        assert_eq!(issue.labels, [ALERT_LABEL]);
        assert_eq!(issue.assignees, ["octocat"]);
        assert!(forge.issue_comments(&repo(), issue.number).is_empty());
    }
    let record = outcome.record;
    assert_eq!(record.repository, REPO);
    assert_eq!(record.sync.outcome, Outcome::Ok);
    assert_eq!(record.sync.at, T0);
    assert_eq!(record.open.len(), 3);
    for open in &record.open {
        assert_eq!(open.seen, 1);
        assert_eq!(open.opened_at, T0);
        let issue = issues
            .iter()
            .find(|issue| issue.number == open.number)
            .expect("its issue");
        assert!(issue.body.ends_with(&marker(PROJECT, &open.key)));
    }
}

#[test]
fn a_record_of_another_repository_is_ignored() {
    let forge = host();
    let settings = settings();
    let old = AlertsRecord {
        repository: "owner/old".to_string(),
        open: vec![bongos_hosted_model::alerts::OpenIssue {
            key: "needs-you/t-9".to_string(),
            number: 7,
            ..Default::default()
        }],
        ..AlertsRecord::default()
    };
    let outcome = pass(&forge, &collected(Vec::new()), Some(&old), &settings, T0);
    assert_eq!(outcome.record.repository, REPO);
    assert!(outcome.record.open.is_empty());
}
