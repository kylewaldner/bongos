//! Tests of the alert sync over `FakeForge`'s issue host. Every time is passed in; nothing here
//! reads the clock.

use std::sync::Arc;

use bongos_forge::{
    CallOptions, FakeForge, Forge, ForgeError, IssueInfo, IssueRequest, IssueState, RepoInfo,
    RepoRef, TokenScope,
};
use bongos_hosted_model::alerts::{
    ALERT_FAIL_AFTER, ALERT_LABEL, AlertsRecord, Need, NeedKind, SyncOutcome as Outcome,
    evidence_hash, failing_reason, marker, render_body,
};
use bongos_hosted_model::{Alerts, HostedSettings, SelfHealing};
use bongos_pools_model::ItemState;

use crate::alert_needs::{FixItem, NeedInputs, collect};
use crate::alert_sync::{
    ALERT_CALLS_PER_PASS, ALERT_CHECK_EVERY, ALERT_LIST_LIMIT, ALERT_PROBE_CALLS_PER_PASS,
    CallBudget, Collected, SyncInput, SyncOutcome, sync, sync_within, unusable_record,
};
use crate::dispatch::Records;

const REPO: &str = "owner/alerts";
const PROJECT_REPO: &str = "owner/project";
const CODE_REPO: &str = "owner/code";
const PROJECT: &str = "project-one";
const SECRET: &str = "hunter2-planted-secret";
const HOUR: u64 = 3600;
const T0: u64 = 1_766_400_000;

/// The calls of the daily reach check, apart from the sync's own budget.
const PROBE_METHODS: [&str; 2] = ["token_probe", "repo_view"];

fn repo() -> RepoRef {
    RepoRef::parse(REPO).expect("a slug")
}

fn slug(text: &str) -> RepoRef {
    RepoRef::parse(text).expect("a slug")
}

fn scrub(text: &str) -> String {
    text.replace(SECRET, "<secret>")
}

fn issues_only() -> TokenScope {
    TokenScope {
        issues: true,
        ..TokenScope::default()
    }
}

fn repo_info(private: bool) -> RepoInfo {
    RepoInfo {
        default_branch: "main".to_string(),
        visibility: if private { "private" } else { "public" }.to_string(),
        private,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }
}

/// An issue host without the alert label, where the alert token can manage issues only, on
/// every repository, and the alert repository is private.
fn bare_host() -> Arc<FakeForge> {
    let forge = FakeForge::new();
    for name in [REPO, PROJECT_REPO, CODE_REPO] {
        forge.set_token_scope(&slug(name), issues_only());
    }
    forge.default_repo_view(Ok(repo_info(true)));
    forge
}

/// [`bare_host`] with the alert label made.
fn host() -> Arc<FakeForge> {
    let forge = bare_host();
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
    pass_seeing(forge, collected, record, settings, now, Some(true))
}

fn pass_seeing(
    forge: &FakeForge,
    collected: &Collected,
    record: Option<&AlertsRecord>,
    settings: &Alerts,
    now: u64,
    project_private: Option<bool>,
) -> SyncOutcome {
    let repo = repo();
    let call = CallOptions::default();
    sync(&SyncInput {
        forge,
        call: &call,
        repo: &repo,
        probe_repos: vec![slug(PROJECT_REPO), slug(CODE_REPO)],
        project_private,
        project_id: PROJECT,
        collected,
        record,
        settings,
        scrub: &scrub,
        now,
    })
}

/// The calls since `mark` that the sync's own budget counts.
fn budget_calls_since(forge: &FakeForge, mark: usize) -> usize {
    forge.calls()[mark..]
        .iter()
        .filter(|call| !PROBE_METHODS.contains(&call.method))
        .count()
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
fn a_window_route_added_to_a_need_edits_its_open_issue_in_place() {
    let forge = host();
    let settings = settings();
    let plain = collected(vec![need("t-1", &["line one"])]);
    let record = pass(&forge, &plain, None, &settings, T0).record;
    let number = open_issues(&forge)[0].number;
    assert!(!open_issues(&forge)[0].body.contains("in the window run"));

    // The same pass seen again, so only the route changes the body.
    let route = "`github: release task` (C-c f G l)";
    let routed = collected(vec![need("t-1", &["line one"]).with_window(route)]);
    let mut replay = record;
    replay.open[0].seen = 0;
    let mark = forge.calls().len();
    let record = pass(&forge, &routed, Some(&replay), &settings, T0).record;
    assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 1);
    assert_eq!(calls_since(&forge, mark, "issue_comment"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_close"), 0);
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].number, number);
    assert!(
        issues[0]
            .body
            .contains(&format!("in the window run {route}, or run:")),
        "{}",
        issues[0].body
    );
    assert!(issues[0].body.ends_with(&marker(PROJECT, "needs-you/t-1")));
    assert!(forge.issue_comments(&repo(), number).is_empty());
    assert_eq!(forge.issues(&repo()).len(), 1);

    // Nothing changed again: no edit.
    let mut replay = record;
    replay.open[0].seen = 0;
    let mark = forge.calls().len();
    pass(&forge, &routed, Some(&replay), &settings, T0);
    assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_comment"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    assert_eq!(calls_since(&forge, mark, "issue_close"), 0);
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
    assert_eq!(
        budget_calls_since(&forge, mark),
        ALERT_CALLS_PER_PASS as usize
    );
    assert_eq!(open_issues(&forge).len(), 39);
    assert_eq!(first.record.sync.outcome, Outcome::Ok);
    assert!(first.notes.iter().any(|note| note.contains("next pass")));
    assert_eq!(first.record.open.len(), 39);

    let mark = forge.calls().len();
    let second = pass(&forge, &needs, Some(&first.record), &settings, T0 + HOUR);
    assert!(budget_calls_since(&forge, mark) <= ALERT_CALLS_PER_PASS as usize);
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
    forge.inject_method_failure(
        "issue_open",
        ForgeError::Other("the host broke".to_string()),
    );
    let outcome = pass(
        &forge,
        &collected(vec![kept, need("t-2", &["b"])]),
        Some(&record),
        &quiet,
        T0 + HOUR,
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "the host broke");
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

fn probes_since(forge: &FakeForge, mark: usize) -> Vec<String> {
    forge.calls()[mark..]
        .iter()
        .filter(|call| call.method == "token_probe")
        .map(|call| call.args[0].clone())
        .collect()
}

/// Asserts that a sync refused with `reason`, wrote nothing and recorded the verdict.
fn assert_refused(forge: &FakeForge, outcome: &SyncOutcome, reason: &str, now: u64) {
    assert_eq!(outcome.record.sync.outcome, Outcome::Refused, "{reason}");
    assert_eq!(outcome.record.sync.reason, reason);
    assert_eq!(outcome.record.sync.at, now);
    assert!(!outcome.record.token.ok, "{reason}");
    assert_eq!(outcome.record.token.reason, reason);
    assert_eq!(outcome.record.token.checked_at, now);
    assert!(forge.issues(&repo()).is_empty(), "{reason}: no issue");
    assert!(
        forge
            .calls()
            .iter()
            .all(|call| call.method == "token_probe" || call.method == "label_ensure"),
        "{reason}: only probes"
    );
    for name in [REPO, PROJECT_REPO, CODE_REPO] {
        assert!(!reason.contains(name), "{reason}");
    }
}

#[test]
fn an_issues_only_token_everywhere_passes_and_is_recorded_ok() {
    let forge = host();
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_eq!(probes_since(&forge, mark), [REPO, PROJECT_REPO, CODE_REPO]);
    let token = &outcome.record.token;
    assert!(token.ok);
    assert_eq!(token.checked_at, T0);
    assert!(token.reason.is_empty());
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(open_issues(&forge).len(), 1);
}

#[test]
fn a_code_repository_without_issue_access_still_passes() {
    let forge = host();
    forge.set_token_scope(&slug(CODE_REPO), TokenScope::default());
    let outcome = pass(&forge, &collected(Vec::new()), None, &settings(), T0);
    assert!(outcome.record.token.ok);
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
}

#[test]
fn a_broader_permission_on_a_code_repository_only_refuses_and_writes_no_issue() {
    let broader = [
        (
            TokenScope {
                contents_write: true,
                ..issues_only()
            },
            "contents write on <repository 3>".to_string(),
        ),
        (
            TokenScope {
                secrets_read: true,
                ..issues_only()
            },
            "secrets read on <repository 3>".to_string(),
        ),
        (
            TokenScope {
                classic_scopes: vec!["read:user".to_string(), "workflow".to_string()],
                ..issues_only()
            },
            "the classic scope workflow on <repository 3>".to_string(),
        ),
        (
            TokenScope {
                classic_scopes: vec![format!("admin:{SECRET}")],
                ..issues_only()
            },
            "the classic scope admin:<secret> on <repository 3>".to_string(),
        ),
    ];
    let classic = ["repo", "public_repo"].map(|name| {
        (
            TokenScope {
                classic_scopes: vec![name.to_string()],
                ..issues_only()
            },
            format!("the classic scope {name} on <repository 3>"),
        )
    });
    for (scope, reason) in broader.into_iter().chain(classic) {
        let forge = bare_host();
        forge.set_token_scope(&slug(CODE_REPO), scope);
        let outcome = pass(
            &forge,
            &collected(vec![need("t-1", &["a"])]),
            None,
            &settings(),
            T0,
        );
        assert_refused(&forge, &outcome, &reason, T0);
        assert!(outcome.record.open.is_empty());
        assert!(!outcome.record.to_toml().expect("a body").contains(SECRET));
    }
}

#[test]
fn administration_on_the_project_repository_refuses() {
    let forge = bare_host();
    forge.set_token_scope(
        &slug(PROJECT_REPO),
        TokenScope {
            administration: true,
            ..issues_only()
        },
    );
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_refused(&forge, &outcome, "administration on <repository 2>", T0);
    assert_eq!(probes_since(&forge, 0), [REPO, PROJECT_REPO]);
}

#[test]
fn an_answer_the_probe_does_not_know_refuses() {
    let forge = bare_host();
    forge.set_token_scope(
        &repo(),
        TokenScope {
            unknown: true,
            ..issues_only()
        },
    );
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_refused(
        &forge,
        &outcome,
        "an answer the probe does not know on <repository 1>",
        T0,
    );
}

#[test]
fn no_issue_list_on_the_alert_repository_is_unusable() {
    let forge = bare_host();
    forge.set_token_scope(&repo(), TokenScope::default());
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_refused(&forge, &outcome, "cannot list issues on <repository 1>", T0);
}

#[test]
fn a_failed_probe_is_unreachable_never_a_pass() {
    let forge = host();
    forge.inject_method_failure("token_probe", ForgeError::Offline);
    let mark = forge.calls().len();
    let needs = collected(vec![need("t-1", &["a"])]);
    let outcome = pass(&forge, &needs, None, &settings(), T0);
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "offline");
    assert_eq!(outcome.record.token.checked_at, 0, "no verdict");
    assert!(!outcome.record.token.ok);
    assert_eq!(budget_calls_since(&forge, mark), 0);
    assert!(forge.issues(&repo()).is_empty());

    // A repository the probe has no answer for fails too.
    let forge = host();
    let mark = forge.calls().len();
    let outcome = pass_with_repos(
        &forge,
        &needs,
        None,
        vec![slug(PROJECT_REPO), slug("owner/unscripted")],
        T0,
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(budget_calls_since(&forge, mark), 0);

    // The next pass probes again and goes on.
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &needs,
        Some(&outcome.record),
        &settings(),
        T0 + HOUR,
    );
    assert_eq!(probes_since(&forge, mark).len(), 3);
    assert!(outcome.record.token.ok);
    assert_eq!(open_issues(&forge).len(), 1);
}

fn pass_with_repos(
    forge: &FakeForge,
    collected: &Collected,
    record: Option<&AlertsRecord>,
    probe_repos: Vec<RepoRef>,
    now: u64,
) -> SyncOutcome {
    let repo = repo();
    let call = CallOptions::default();
    let settings = settings();
    sync(&SyncInput {
        forge,
        call: &call,
        repo: &repo,
        probe_repos,
        project_private: Some(true),
        project_id: PROJECT,
        collected,
        record,
        settings: &settings,
        scrub: &scrub,
        now,
    })
}

#[test]
fn a_probe_over_its_budget_refuses_and_keeps_the_last_verdict() {
    let forge = host();
    let needs = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &needs, None, &settings(), T0).record;
    let many: Vec<RepoRef> = (0..ALERT_PROBE_CALLS_PER_PASS)
        .map(|index| slug(&format!("owner/code-{index}")))
        .collect();
    let later = T0 + ALERT_CHECK_EVERY;
    let mark = forge.calls().len();
    let outcome = pass_with_repos(&forge, &needs, Some(&record), many, later);
    assert_eq!(outcome.record.sync.outcome, Outcome::Refused);
    assert_eq!(outcome.record.sync.reason, "too many repositories");
    assert_eq!(outcome.record.sync.at, later);
    assert_eq!(outcome.record.token, record.token);
    assert_eq!(outcome.record.open, record.open);
    assert_eq!(forge.calls().len(), mark, "no call");

    // The alert repository named again among the probed ones is probed once.
    let mark = forge.calls().len();
    let outcome = pass_with_repos(&forge, &needs, Some(&record), vec![repo()], later);
    assert_eq!(probes_since(&forge, mark), [REPO]);
    assert!(outcome.record.token.ok);
}

#[test]
fn the_probe_is_skipped_within_a_day_and_runs_again_after() {
    let forge = host();
    let needs = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &needs, None, &settings(), T0).record;
    let mark = forge.calls().len();
    let record = pass(
        &forge,
        &needs,
        Some(&record),
        &settings(),
        T0 + ALERT_CHECK_EVERY - 1,
    )
    .record;
    assert!(probes_since(&forge, mark).is_empty());
    assert_eq!(record.token.checked_at, T0);
    let mark = forge.calls().len();
    let record = pass(
        &forge,
        &needs,
        Some(&record),
        &settings(),
        T0 + ALERT_CHECK_EVERY,
    )
    .record;
    assert_eq!(probes_since(&forge, mark).len(), 3);
    assert_eq!(record.token.checked_at, T0 + ALERT_CHECK_EVERY);

    // A lost record probes again.
    let mark = forge.calls().len();
    pass(
        &forge,
        &needs,
        None,
        &settings(),
        T0 + ALERT_CHECK_EVERY + 1,
    );
    assert_eq!(probes_since(&forge, mark).len(), 3);
}

#[test]
fn a_refusal_holds_for_a_day_without_probing() {
    let forge = host();
    let admin = TokenScope {
        administration: true,
        ..issues_only()
    };
    forge.set_token_scope(&slug(CODE_REPO), admin);
    let needs = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &needs, None, &settings(), T0).record;
    let reason = "administration on <repository 3>";
    assert_eq!(record.token.reason, reason);

    // The token is narrowed, but within the day the verdict stands and nothing is called.
    forge.set_token_scope(&slug(CODE_REPO), issues_only());
    let mark = forge.calls().len();
    let outcome = pass(&forge, &needs, Some(&record), &settings(), T0 + 23 * HOUR);
    assert_eq!(forge.calls().len(), mark, "no call");
    assert_eq!(outcome.record.sync.outcome, Outcome::Refused);
    assert_eq!(outcome.record.sync.reason, reason);
    assert_eq!(outcome.record.sync.at, T0 + 23 * HOUR);
    assert_eq!(outcome.record.token, record.token);
    assert!(forge.issues(&repo()).is_empty());

    // A day later it probes again, passes and opens the issue.
    let outcome = pass(
        &forge,
        &needs,
        Some(&outcome.record),
        &settings(),
        T0 + ALERT_CHECK_EVERY,
    );
    assert!(outcome.record.token.ok);
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(open_issues(&forge).len(), 1);
}

#[test]
fn a_missing_label_is_made_and_the_open_retried_once() {
    let forge = bare_host();
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_eq!(calls_since(&forge, mark, "label_ensure"), 1);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 2);
    assert_eq!(forge.labels(&repo()), [ALERT_LABEL]);
    assert_eq!(open_issues(&forge).len(), 1);
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(outcome.record.open.len(), 1);
}

#[test]
fn a_second_missing_label_is_unreachable() {
    let forge = host();
    forge.inject_method_failure("issue_open", ForgeError::NotFound);
    forge.inject_method_failure("issue_open", ForgeError::NotFound);
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"]), need("t-2", &["b"])]),
        None,
        &settings(),
        T0,
    );
    assert_eq!(calls_since(&forge, mark, "label_ensure"), 1);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 2);
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "not found");
    assert!(forge.issues(&repo()).is_empty());
    assert!(outcome.record.open.is_empty());
}

#[test]
fn a_refused_assignee_opens_the_issue_unassigned_with_a_note() {
    let forge = host();
    forge.refuse_assignee(&repo(), "refused");
    let mut refusing = settings();
    refusing.assignees = vec!["refused".to_string()];
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &refusing,
        T0,
    );
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert!(issues[0].assignees.is_empty());
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(outcome.record.open.len(), 1);
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("refused an assignee") && note.contains("unassigned")),
        "{:?}",
        outcome.notes
    );
}

#[test]
fn empty_assignees_open_the_issue_unassigned() {
    let forge = host();
    let mut nobody = settings();
    nobody.assignees = Vec::new();
    let mark = forge.calls().len();
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &nobody,
        T0,
    );
    assert_eq!(calls_since(&forge, mark, "issue_open"), 1);
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert!(issues[0].assignees.is_empty());
    assert!(!outcome.notes.iter().any(|note| note.contains("unassigned")));
}

#[test]
fn the_visibility_is_set_and_refreshed_daily() {
    let forge = host();
    let needs = collected(Vec::new());
    let mark = forge.calls().len();
    let record = pass_seeing(&forge, &needs, None, &settings(), T0, Some(true)).record;
    assert_eq!(calls_since(&forge, mark, "repo_view"), 1);
    let seen = &record.visibility;
    assert_eq!(seen.checked_at, T0);
    assert!(!seen.alert_public);
    assert!(seen.project_private);

    // Within the day it is not read again.
    forge.default_repo_view(Ok(repo_info(false)));
    let mark = forge.calls().len();
    let record = pass_seeing(
        &forge,
        &needs,
        Some(&record),
        &settings(),
        T0 + HOUR,
        Some(false),
    )
    .record;
    assert_eq!(calls_since(&forge, mark, "repo_view"), 0);
    assert_eq!(record.visibility.checked_at, T0);
    assert!(!record.visibility.alert_public);
    assert!(record.visibility.project_private);

    // A day later it is.
    let later = T0 + ALERT_CHECK_EVERY;
    let record = pass_seeing(
        &forge,
        &needs,
        Some(&record),
        &settings(),
        later,
        Some(false),
    )
    .record;
    assert_eq!(record.visibility.checked_at, later);
    assert!(record.visibility.alert_public);
    assert!(!record.visibility.project_private);

    // A project repository the caller could not read counts as private.
    let record = pass_seeing(
        &forge,
        &needs,
        Some(&record),
        &settings(),
        later + ALERT_CHECK_EVERY,
        None,
    )
    .record;
    assert!(record.visibility.project_private);
}

#[test]
fn a_failed_visibility_read_is_unreachable() {
    let forge = host();
    forge.push_repo_view(Err(ForgeError::Offline));
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.visibility.checked_at, 0);
    assert!(forge.issues(&repo()).is_empty());
}

#[test]
fn a_visibility_read_failing_with_host_text_records_a_fixed_word() {
    let forge = host();
    forge.push_repo_view(Err(ForgeError::Other(format!(
        "could not read {REPO}: {SECRET}"
    ))));
    let outcome = pass(
        &forge,
        &collected(vec![need("t-1", &["a"])]),
        None,
        &settings(),
        T0,
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "the probe failed");
    let body = outcome.record.to_toml().expect("a body");
    assert!(!body.contains(SECRET) && !body.contains("could not read"));
    for note in &outcome.notes {
        assert!(!note.contains(REPO) && !note.contains(SECRET), "{note}");
    }
    assert!(forge.issues(&repo()).is_empty());
}

#[test]
fn a_repository_added_within_the_day_is_probed_again() {
    let forge = host();
    let needs = collected(vec![need("t-1", &["a"])]);
    let record = pass_with_repos(&forge, &needs, None, vec![slug(PROJECT_REPO)], T0).record;
    assert!(record.token.ok);
    assert!(!record.token.probed.is_empty());
    assert!(!record.to_toml().expect("a body").contains(CODE_REPO));

    // The same set in another order holds the verdict.
    let mark = forge.calls().len();
    let record = pass_with_repos(
        &forge,
        &needs,
        Some(&record),
        vec![slug(PROJECT_REPO), repo()],
        T0 + HOUR,
    )
    .record;
    assert!(probes_since(&forge, mark).is_empty());
    assert_eq!(record.token.checked_at, T0);

    // A code repository is added within the day, where the token reaches further.
    forge.set_token_scope(
        &slug(CODE_REPO),
        TokenScope {
            classic_scopes: vec!["repo".to_string()],
            ..issues_only()
        },
    );
    let mark = forge.calls().len();
    let outcome = pass_with_repos(
        &forge,
        &needs,
        Some(&record),
        vec![slug(PROJECT_REPO), slug(CODE_REPO)],
        T0 + 2 * HOUR,
    );
    assert_eq!(probes_since(&forge, mark), [REPO, PROJECT_REPO, CODE_REPO]);
    assert_eq!(outcome.record.sync.outcome, Outcome::Refused);
    assert_eq!(
        outcome.record.sync.reason,
        "the classic scope repo on <repository 3>"
    );
    assert!(!outcome.record.token.ok);
    assert_eq!(budget_calls_since(&forge, mark), 0, "nothing is written");
    assert_eq!(open_issues(&forge).len(), 1, "only the first pass's issue");
}

#[test]
fn a_broad_classic_scope_on_the_alert_repository_refuses_despite_issue_access() {
    for name in ["public_repo", "repo", "gist", "delete_repo"] {
        let forge = bare_host();
        forge.set_token_scope(
            &repo(),
            TokenScope {
                classic_scopes: vec![name.to_string()],
                ..issues_only()
            },
        );
        let outcome = pass(
            &forge,
            &collected(vec![need("t-1", &["a"])]),
            None,
            &settings(),
            T0,
        );
        assert_refused(
            &forge,
            &outcome,
            &format!("the classic scope {name} on <repository 1>"),
            T0,
        );
        assert_eq!(probes_since(&forge, 0), [REPO]);
    }
}

#[test]
fn a_check_from_after_now_is_due_again() {
    let forge = host();
    let needs = collected(vec![need("t-1", &["a"])]);
    let record = pass(&forge, &needs, None, &settings(), T0).record;

    // The clock went back an hour: the ok verdict and the visibility are checked again.
    let earlier = T0 - HOUR;
    let mark = forge.calls().len();
    let outcome = pass(&forge, &needs, Some(&record), &settings(), earlier);
    assert_eq!(probes_since(&forge, mark).len(), 3);
    assert_eq!(calls_since(&forge, mark, "repo_view"), 1);
    assert_eq!(outcome.record.token.checked_at, earlier);
    assert_eq!(outcome.record.visibility.checked_at, earlier);
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);

    // A refusal from the future is probed again too, and the narrowed token passes.
    let mut refused = record;
    refused.token.ok = false;
    refused.token.reason = "administration on <repository 3>".to_string();
    let mark = forge.calls().len();
    let outcome = pass(&forge, &needs, Some(&refused), &settings(), earlier);
    assert_eq!(probes_since(&forge, mark).len(), 3);
    assert!(outcome.record.token.ok);
}

#[test]
fn a_probe_failing_after_one_repository_passed_writes_nothing() {
    let forge = host();
    let needs = collected(vec![need("t-1", &["a"])]);
    let hidden = "owner/hidden-name";
    let mark = forge.calls().len();
    let outcome = pass_with_repos(
        &forge,
        &needs,
        None,
        vec![slug(PROJECT_REPO), slug(hidden)],
        T0,
    );
    assert_eq!(probes_since(&forge, mark), [REPO, PROJECT_REPO, hidden]);
    assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
    assert_eq!(outcome.record.sync.reason, "the probe failed");
    assert_eq!(outcome.record.token.checked_at, 0, "no verdict");
    assert!(!outcome.record.token.ok);
    assert!(outcome.record.open.is_empty());
    assert_eq!(budget_calls_since(&forge, mark), 0);
    assert_eq!(calls_since(&forge, mark, "repo_view"), 0);
    assert!(forge.issues(&repo()).is_empty());
    assert!(!outcome.record.to_toml().expect("a body").contains(hidden));
}

/// A fix item whose stop is a run at the job time limit.
fn time_limit_item(name: &str, state: ItemState, run_name: &str) -> FixItem {
    FixItem {
        retry: None,
        parked: false,
        name: name.to_string(),
        state,
        depth: 1,
        person: false,
        before_tasks: Vec::new(),
        reason: String::new(),
        stop_reason: "job time limit reached".to_string(),
        stops: 2,
        run: Some("4242".to_string()),
        run_name: Some(run_name.to_string()),
        claimed_at: None,
        subject: None,
    }
}

/// What the needs of one pass collect from the fix queue's `items` with run reporting on.
fn collect_time_limits(items: Result<Vec<FixItem>, String>) -> Collected {
    let mut settings = HostedSettings::default();
    settings.self_healing = SelfHealing::on_for_tests("fixes");
    let records = Records::new();
    let collected = collect(&NeedInputs {
        records: &records,
        settings: &settings,
        hold: None,
        verify_failed: None,
        pause_seen: None,
        now: T0,
        watch: &[],
        fix_items: Some(items),
        runs_complete: true,
        watch_complete: true,
        time_limits: true,
        kind_holds: &[],
    });
    Collected {
        needs: collected.needs,
        complete: collected.complete,
    }
}

#[test]
fn a_time_limit_issue_closes_when_its_item_is_closed() {
    let forge = host();
    let settings = settings();
    let open = collect_time_limits(Ok(vec![time_limit_item(
        "fixes#7",
        ItemState::Open,
        "nightly",
    )]));
    let record = pass(&forge, &open, None, &settings, T0).record;
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].title, "Job time limit: fixes#7");

    let closed = collect_time_limits(Ok(vec![time_limit_item(
        "fixes#7",
        ItemState::Closed,
        "nightly",
    )]));
    assert!(closed.needs.is_empty());
    let outcome = pass(&forge, &closed, Some(&record), &settings, T0 + HOUR);
    assert!(open_issues(&forge).is_empty());
    assert!(outcome.record.open.is_empty());
    let note = forge.issue_comments(&repo(), issues[0].number);
    assert!(note[0].starts_with("Cleared: "), "{}", note[0]);
}

#[test]
fn an_unreadable_fix_record_closes_no_time_limit_issue() {
    let forge = host();
    let settings = settings();
    let open = collect_time_limits(Ok(vec![time_limit_item(
        "fixes#7",
        ItemState::Open,
        "nightly",
    )]));
    let record = pass(&forge, &open, None, &settings, T0).record;

    let unread = collect_time_limits(Err("the queue record does not parse".to_string()));
    assert!(unread.needs.is_empty());
    assert!(!unread.complete.contains(&NeedKind::TimeLimit));
    let mark = forge.calls().len();
    let outcome = pass(&forge, &unread, Some(&record), &settings, T0 + HOUR);
    assert_eq!(calls_since(&forge, mark, "issue_close"), 0);
    assert_eq!(open_issues(&forge).len(), 1);
    assert_eq!(outcome.record.open, record.open);
}

#[test]
fn a_time_limit_issue_names_the_reason_and_the_run_and_is_scrubbed() {
    let forge = host();
    let settings = settings();
    let planted = format!("nightly-{SECRET}");
    let collected = collect_time_limits(Ok(vec![time_limit_item(
        "fixes#7",
        ItemState::Claimed,
        &planted,
    )]));
    pass(&forge, &collected, None, &settings, T0);
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    let body = &issues[0].body;
    assert!(
        body.contains("job time limit reached: run nightly-<secret> (4242)"),
        "{body}"
    );
    assert!(body.contains("bongos queue close fixes#7"), "{body}");
    assert!(!body.contains(SECRET), "{body}");
}

#[test]
fn three_unreachable_passes_in_a_row_fail_and_a_good_one_resets() {
    let forge = host();
    let settings = settings();
    let quiet = collected(vec![need("t-12", &["line one"])]);
    let mut record: Option<AlertsRecord> = None;
    for pass_number in 1..=3u64 {
        forge.inject_method_failure("issue_list", ForgeError::Offline);
        let outcome = pass(
            &forge,
            &quiet,
            record.as_ref(),
            &settings,
            T0 + pass_number * HOUR,
        );
        assert_eq!(outcome.record.sync.outcome, Outcome::Unreachable);
        assert_eq!(outcome.record.sync.failed_passes, pass_number);
        if pass_number < ALERT_FAIL_AFTER {
            assert_eq!(failing_reason(&outcome.record), None);
        }
        record = Some(outcome.record);
    }
    let failing = failing_reason(record.as_ref().unwrap()).expect("the sync fails the pass");
    assert!(failing.contains("3 passes in a row"), "{failing}");
    assert!(failing.contains("offline"), "{failing}");

    let outcome = pass(&forge, &quiet, record.as_ref(), &settings, T0 + 4 * HOUR);
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(outcome.record.sync.failed_passes, 0);
    assert_eq!(failing_reason(&outcome.record), None);
}

#[test]
fn refused_passes_count_toward_failing() {
    let forge = host();
    forge.set_token_scope(&repo(), TokenScope::default());
    let settings = settings();
    let quiet = collected(Vec::new());
    let mut record: Option<AlertsRecord> = None;
    for hour in 0..3u64 {
        record = Some(pass(&forge, &quiet, record.as_ref(), &settings, T0 + hour * HOUR).record);
    }
    let record = record.unwrap();
    assert_eq!(record.sync.outcome, Outcome::Refused);
    assert_eq!(record.sync.failed_passes, 3);
    let failing = failing_reason(&record).expect("the sync fails the pass");
    assert!(failing.contains("cannot list issues"), "{failing}");
}

#[test]
fn a_pass_stopped_by_its_budget_counts_as_a_good_one() {
    let forge = host();
    let settings = settings();
    let mut prev = AlertsRecord {
        repository: REPO.to_string(),
        ..AlertsRecord::default()
    };
    prev.sync.outcome = Outcome::Unreachable;
    prev.sync.failed_passes = 2;
    let repo = repo();
    let call = CallOptions::default();
    let quiet = collected(vec![need("t-12", &["line one"])]);
    let outcome = sync_within(
        &SyncInput {
            forge: &*forge,
            call: &call,
            repo: &repo,
            probe_repos: vec![slug(PROJECT_REPO), slug(CODE_REPO)],
            project_private: Some(true),
            project_id: PROJECT,
            collected: &quiet,
            record: Some(&prev),
            settings: &settings,
            scrub: &scrub,
            now: T0,
        },
        &mut CallBudget::new(0),
        &mut CallBudget::new(ALERT_PROBE_CALLS_PER_PASS),
    );
    assert_eq!(outcome.record.sync.outcome, Outcome::Ok);
    assert_eq!(outcome.record.sync.failed_passes, 0);
}

#[test]
fn an_unusable_alert_config_counts_as_a_failed_pass() {
    let mut record = AlertsRecord {
        repository: REPO.to_string(),
        ..AlertsRecord::default()
    };
    record.open.push(bongos_hosted_model::alerts::OpenIssue {
        key: "needs-you/t-1".into(),
        number: 7,
        ..Default::default()
    });
    let mut last = None;
    for hour in 0..3u64 {
        let next = unusable_record(
            last.as_ref().or(Some(&record)),
            "no alert token is named",
            T0 + hour * HOUR,
        );
        last = Some(next);
    }
    let last = last.unwrap();
    assert_eq!(last.sync.outcome, Outcome::Refused);
    assert_eq!(last.sync.failed_passes, 3);
    assert_eq!(last.sync.at, T0 + 2 * HOUR);
    assert_eq!(last.open, record.open, "the cache of open issues is kept");
    let failing = failing_reason(&last).expect("the config fails the pass");
    assert!(failing.contains("no alert token is named"), "{failing}");
    assert_eq!(unusable_record(None, "x", T0).sync.failed_passes, 1);
}

const RETRY_AT_14_20: &str = "exhausted (fix); next retry at 2027-01-01 14:20 UTC, round 2 of 4, \
                              or at the next release or definitions change";
const RETRY_AT_15_20: &str = "exhausted (fix); next retry at 2027-01-01 15:20 UTC, round 2 of 4, \
                              or at the next release or definitions change";

/// An exhausted root at the full repair depth holding `t1`, with `retry` as its retry words.
fn exhausted_root(state: ItemState, retry: Option<&str>) -> FixItem {
    FixItem {
        retry: retry.map(str::to_string),
        state,
        depth: SelfHealing::on_for_tests("fixes").repair_depth,
        before_tasks: vec!["t1".to_string()],
        reason: "attempts reached".to_string(),
        stop_reason: String::new(),
        run: None,
        run_name: None,
        ..time_limit_item("fixes#3", state, "nightly")
    }
}

#[test]
fn a_moved_next_retry_edits_the_repair_exhausted_issue_body() {
    let forge = host();
    let settings = settings();
    let first = collect_time_limits(Ok(vec![exhausted_root(
        ItemState::Exhausted,
        Some(RETRY_AT_14_20),
    )]));
    assert_eq!(first.needs.len(), 1);
    let record = pass(&forge, &first, None, &settings, T0).record;
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert!(
        issues[0]
            .body
            .contains("next retry at 2027-01-01 14:20 UTC"),
        "{}",
        issues[0].body
    );
    assert!(
        issues[0].body.contains("github release <task>"),
        "{}",
        issues[0].body
    );

    let moved = collect_time_limits(Ok(vec![exhausted_root(
        ItemState::Exhausted,
        Some(RETRY_AT_15_20),
    )]));
    let mark = forge.calls().len();
    pass(&forge, &moved, Some(&record), &settings, T0 + HOUR);
    assert_eq!(calls_since(&forge, mark, "issue_edit_body"), 1);
    assert_eq!(calls_since(&forge, mark, "issue_open"), 0);
    let issues = open_issues(&forge);
    assert_eq!(issues.len(), 1);
    assert!(
        issues[0]
            .body
            .contains("next retry at 2027-01-01 15:20 UTC"),
        "{}",
        issues[0].body
    );
    assert!(!issues[0].body.contains("14:20"), "{}", issues[0].body);
}

#[test]
fn a_reopened_root_closes_the_repair_exhausted_issue() {
    let forge = host();
    let settings = settings();
    let exhausted = collect_time_limits(Ok(vec![exhausted_root(
        ItemState::Exhausted,
        Some(RETRY_AT_14_20),
    )]));
    let record = pass(&forge, &exhausted, None, &settings, T0).record;
    assert_eq!(open_issues(&forge).len(), 1);

    // The round reopened the root: it is open again, so no repair-exhausted need remains.
    let reopened = collect_time_limits(Ok(vec![exhausted_root(ItemState::Open, None)]));
    assert!(reopened.needs.is_empty());
    let outcome = pass(&forge, &reopened, Some(&record), &settings, T0 + HOUR);
    assert!(open_issues(&forge).is_empty());
    assert!(outcome.record.open.is_empty());
}

#[test]
fn an_issue_closed_by_hand_is_opened_again_and_the_queue_items_read_back_unchanged() {
    use std::cell::RefCell;
    let forge = host();
    let settings = settings();
    // The queue record as the sync reads it: read once per pass, handed to nothing that writes.
    let queue = RefCell::new(vec![exhausted_root(
        ItemState::Exhausted,
        Some(RETRY_AT_14_20),
    )]);
    let before = queue.borrow().clone();
    let record = pass(
        &forge,
        &collect_time_limits(Ok(queue.borrow().clone())),
        None,
        &settings,
        T0,
    )
    .record;
    forge
        .issue_close(&CallOptions::default(), &repo(), 1, None)
        .expect("closed");
    let mark = forge.calls().len();
    let record = pass(
        &forge,
        &collect_time_limits(Ok(queue.borrow().clone())),
        Some(&record),
        &settings,
        T0 + HOUR,
    )
    .record;
    assert_eq!(*queue.borrow(), before, "the items read back as they were");
    assert_eq!(queue.borrow()[0].state, ItemState::Exhausted);
    assert_eq!(open_issues(&forge).len(), 1);
    assert_eq!(record.open[0].number, 2);
    assert!(
        forge.calls()[mark..]
            .iter()
            .all(|call| call.method.starts_with("issue") || PROBE_METHODS.contains(&call.method)),
        "the second pass only touched issues and probes: {:?}",
        forge.calls()[mark..]
            .iter()
            .map(|call| call.method)
            .collect::<Vec<_>>()
    );
}
