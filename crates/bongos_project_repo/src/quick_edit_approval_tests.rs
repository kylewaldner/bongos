//! A person's quick edit from a window of another process (signed approvals are always enforced):
//! the host answers with the statement to sign and writes nothing, then writes the edit with the
//! line the window signed, or discards it. Real git and a real state store in a temporary folder,
//! a fake signing key (no keyring), and a clock and timer the tests move themselves.

use std::sync::Arc;
use std::time::Duration;

use bongos_approvals_model::{ApprovalStatement, Basis, SignedApproval, sign_with};
use bongos_project_repo_model::checks::ApprovalBasis;
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::executor::block_on;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::quick_edit_tests::{goal, loaded, quick_edit_of, rename, staged};
use crate::test_support::{fixture_project, keyboard, refs, start, test_key};
use crate::{
    ClientKind, HostBoundary, LandingEvent, LandingResult, LoadedProject, PeerIdentity,
    PersonClaim, ProjectRepo, QUICK_EDIT_APPROVAL_GONE, QUICK_EDITS_NAMESPACE, RepoCommand,
    RepoReply,
};

fn verified_window() -> PeerIdentity {
    PeerIdentity::for_test(4242, ClientKind::Window, true)
}

/// The host's clock, moved by the test.
#[derive(Clone)]
struct TestClock(Arc<Mutex<DateTime<Utc>>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(start())))
    }

    fn advance(&self, by: chrono::Duration) {
        *self.0.lock() += by;
    }

    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
}

/// A host that enforces signed approvals and never signs, on `clock`, whose timer records every
/// wait asked of it and never ends one.
fn host(root: &TempDir, clock: &TestClock) -> (ProjectRepo, Arc<Mutex<Vec<Duration>>>) {
    let repo = fixture_project(root);
    repo.set_approval_signer(None);
    let moved = clock.clone();
    repo.set_clock(Arc::new(move || moved.now()));
    let waits = Arc::new(Mutex::new(Vec::new()));
    let asked = waits.clone();
    repo.set_timer(Arc::new(move |duration| {
        asked.lock().push(duration);
        futures::future::pending::<()>().boxed()
    }));
    (repo, waits)
}

/// The person's quick edit renaming `l1` to `goal`, sent by a verified window: the token and the
/// statement the host answers with.
fn sent(
    repo: &ProjectRepo,
    loaded: &LoadedProject,
    goal: &'static str,
    now: DateTime<Utc>,
) -> (String, ApprovalStatement) {
    let tree = loaded.work_tree().unwrap();
    let change = rename("l1", goal)(&tree, &keyboard()).unwrap();
    let edit = quick_edit_of(loaded, &tree, &change, &keyboard().author);
    let command = RepoCommand::QuickEdit {
        edit,
        person: Some(PersonClaim {
            name: keyboard().author.name,
        }),
    };
    let reply = accept(repo, command, now).unwrap();
    let RepoReply::NeedsApproval { token, statement } = reply else {
        panic!("expected a request for approval, got {reply:?}");
    };
    let statement = ApprovalStatement::from_signing_bytes(statement.as_bytes()).unwrap();
    (token, statement)
}

/// Runs `command` at the host as it crosses the socket from a verified window.
fn accept(
    repo: &ProjectRepo,
    command: RepoCommand,
    now: DateTime<Utc>,
) -> anyhow::Result<RepoReply> {
    let command: RepoCommand =
        serde_json::from_value(serde_json::to_value(command).unwrap()).unwrap();
    block_on(HostBoundary::new(repo.clone()).accept_now(command, &verified_window(), now))
}

fn finish(repo: &ProjectRepo, token: &str, line: &str) -> anyhow::Result<RepoReply> {
    accept(
        repo,
        RepoCommand::QuickEditFinish {
            token: token.to_string(),
            signed: line.to_string(),
        },
        start(),
    )
}

/// `statement` signed with the person's test key, as the window's signer signs it.
fn signed_line(statement: &ApprovalStatement) -> String {
    sign_with(test_key(), statement.clone()).unwrap().to_line()
}

fn generation(repo: &ProjectRepo) -> u64 {
    repo.read_state(|read| read.generation()).unwrap()
}

fn to_land(repo: &ProjectRepo, change_id: &str) -> bool {
    repo.engine.quick_edits_to_land.lock().contains(change_id)
}

/// Nothing of the change `change_id` is written: no row, staged state, record or approval.
fn assert_nothing_written(repo: &ProjectRepo, change_id: &str) {
    assert!(repo.read_state(|read| read.changes()).unwrap().is_empty());
    assert_eq!(staged(repo, change_id), None);
    assert!(
        repo.read_state(|read| read.kv(QUICK_EDITS_NAMESPACE).get(change_id))
            .unwrap()
            .is_none()
    );
    assert!(repo.approvals(change_id).unwrap().is_empty());
}

#[test]
fn a_window_quick_edit_under_enforcement_first_asks_for_a_signature_and_writes_no_row() {
    let root = TempDir::new().unwrap();
    let clock = TestClock::new();
    let (repo, _) = host(&root, &clock);
    let loaded = loaded(&repo);
    let refs_before = refs(&repo);
    let generation_before = generation(&repo);

    let (token, statement) = sent(&repo, &loaded, "Backfill events", start());
    assert!(!token.is_empty());
    assert_eq!(statement.project_id, repo.location().id);
    assert_eq!(statement.approver, keyboard().author.name);
    assert_eq!(statement.basis, Basis::Edit);
    assert_eq!(statement.at, start());

    // Only the branch the statement names exists; no state was written at all.
    assert_eq!(generation(&repo), generation_before);
    assert_nothing_written(&repo, &statement.change_id);
    assert_ne!(refs(&repo), refs_before);
    assert!(refs(&repo).contains(&statement.commit));
    assert!(to_land(&repo, &statement.change_id));
    let pending = loaded
        .work_tree()
        .unwrap()
        .task_by_id("l1")
        .unwrap()
        .pending
        .clone();
    assert_eq!(pending, None);
}

#[test]
fn finishing_a_window_quick_edit_writes_row_staged_state_record_and_approval_in_one_transaction() {
    let root = TempDir::new().unwrap();
    let clock = TestClock::new();
    let (repo, _) = host(&root, &clock);
    let loaded = loaded(&repo);
    let (token, statement) = sent(&repo, &loaded, "Backfill events", start());
    let line = signed_line(&statement);
    let generation_before = generation(&repo);

    let started = block_on(repo.finish_quick_edit_approval(&token, &line, start())).unwrap();
    assert_eq!(started.change_id, statement.change_id);
    assert_eq!(started.commit, statement.commit);
    // One transaction wrote all four.
    assert_eq!(generation(&repo), generation_before + 1);
    assert!(repo.change(&started.change_id).unwrap().is_some());
    assert!(staged(&repo, &started.change_id).is_some());
    assert!(
        repo.read_state(|read| read.kv(QUICK_EDITS_NAMESPACE).get(&started.change_id))
            .unwrap()
            .is_some()
    );
    let approvals = repo.approvals(&started.change_id).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].basis, ApprovalBasis::PersonEdit);
    assert_eq!(approvals[0].name, keyboard().author.name);
    assert_eq!(approvals[0].signed.as_deref(), Some(line.as_str()));

    // The token is used up, and the signed edit lands under enforcement.
    let error = finish(&repo, &token, &line).unwrap_err();
    assert_eq!(error.to_string(), QUICK_EDIT_APPROVAL_GONE);
    let result = block_on(repo.land_quick_edit(&started.change_id, start())).unwrap();
    assert!(matches!(result, LandingResult::Landed { .. }), "{result:?}");
    assert_eq!(goal(&loaded, "l1"), "Backfill events");
}

#[test]
fn an_unfinished_window_quick_edit_expires_after_two_minutes_deleting_its_branch() {
    let root = TempDir::new().unwrap();
    let clock = TestClock::new();
    let (repo, waits) = host(&root, &clock);
    let loaded = loaded(&repo);
    let refs_before = refs(&repo);
    let (token, statement) = sent(&repo, &loaded, "Backfill events", start());
    let change_id = statement.change_id.clone();
    // The expiry is armed for the two minutes.
    assert_eq!(*waits.lock(), vec![Duration::from_secs(120)]);

    clock.advance(chrono::Duration::seconds(119));
    block_on(repo.expire_quick_edit_approvals(clock.now()));
    assert!(refs(&repo).contains(&statement.commit));
    assert!(to_land(&repo, &change_id));

    clock.advance(chrono::Duration::seconds(1));
    block_on(repo.expire_quick_edit_approvals(clock.now()));
    assert_eq!(refs(&repo), refs_before);
    assert!(!to_land(&repo, &change_id));
    assert_nothing_written(&repo, &change_id);

    // A line that comes after is refused, and still nothing is written.
    let error = finish(&repo, &token, &signed_line(&statement)).unwrap_err();
    assert_eq!(error.to_string(), QUICK_EDIT_APPROVAL_GONE);
    assert_nothing_written(&repo, &change_id);
    assert_eq!(refs(&repo), refs_before);
}

#[test]
fn a_bad_signed_line_discards_the_window_quick_edit_and_writes_nothing() {
    let other_key = bongos_approvals_model::generate_pkcs8().unwrap();
    let lines: [Box<dyn Fn(&ApprovalStatement) -> String>; 3] = [
        Box::new(|_| "not a signed line".to_string()),
        // Signed by a key the trusted approvers do not hold.
        Box::new(move |statement| sign_with(&other_key, statement.clone()).unwrap().to_line()),
        // The person's line with its signature taken from another statement.
        Box::new(|statement| {
            let good = sign_with(test_key(), statement.clone()).unwrap();
            let mut other = statement.clone();
            other.commit = "0".repeat(40);
            let forged = sign_with(test_key(), other).unwrap();
            SignedApproval {
                statement: good.statement,
                signature: forged.signature,
            }
            .to_line()
        }),
    ];
    for line in lines {
        let root = TempDir::new().unwrap();
        let clock = TestClock::new();
        let (repo, _) = host(&root, &clock);
        let loaded = loaded(&repo);
        let refs_before = refs(&repo);
        let (token, statement) = sent(&repo, &loaded, "Backfill events", start());

        let bad = line(&statement);
        assert!(finish(&repo, &token, &bad).is_err());
        assert_nothing_written(&repo, &statement.change_id);
        assert_eq!(refs(&repo), refs_before);
        assert!(!to_land(&repo, &statement.change_id));
        // The token is discarded: even the good line is refused now.
        let error = finish(&repo, &token, &signed_line(&statement)).unwrap_err();
        assert_eq!(error.to_string(), QUICK_EDIT_APPROVAL_GONE);
        assert_nothing_written(&repo, &statement.change_id);
    }
}

#[test]
fn a_signed_line_for_another_statement_is_refused_and_writes_nothing() {
    let root = TempDir::new().unwrap();
    let clock = TestClock::new();
    let (repo, _) = host(&root, &clock);
    let loaded = loaded(&repo);
    let branches = |repo: &ProjectRepo| refs(repo).lines().count();
    let before = branches(&repo);
    // Two edits wait at once, each for its own approval.
    let (first, first_statement) = sent(&repo, &loaded, "Backfill events", start());
    let (second, second_statement) = sent(&repo, &loaded, "Backfill orders", start());
    assert_ne!(first, second);
    assert_ne!(first_statement.change_id, second_statement.change_id);
    assert_eq!(branches(&repo), before + 2);
    let first_line = signed_line(&first_statement);

    // The first edit's line sent for the second is refused; the second is discarded.
    assert!(finish(&repo, &second, &first_line).is_err());
    assert!(repo.read_state(|read| read.changes()).unwrap().is_empty());
    assert_eq!(branches(&repo), before + 1);
    assert!(!to_land(&repo, &second_statement.change_id));

    // A validly signed line of an altered statement is refused too.
    let (third, third_statement) = sent(&repo, &loaded, "Backfill invoices", start());
    let mut altered = third_statement.clone();
    altered.author_patch_id = first_statement.author_patch_id.clone();
    altered.commit = first_statement.commit.clone();
    assert!(finish(&repo, &third, &signed_line(&altered)).is_err());
    assert!(repo.read_state(|read| read.changes()).unwrap().is_empty());
    assert_eq!(branches(&repo), before + 1);

    // The first edit still waits, and its own line writes it.
    let reply = block_on(repo.finish_quick_edit_approval(&first, &first_line, start())).unwrap();
    assert_eq!(reply.change_id, first_statement.change_id);
    assert_eq!(repo.read_state(|read| read.changes()).unwrap().len(), 1);
    assert_eq!(repo.approvals(&reply.change_id).unwrap().len(), 1);
    assert!(
        repo.approvals(&second_statement.change_id)
            .unwrap()
            .is_empty()
    );
    assert!(
        repo.approvals(&third_statement.change_id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_client_window_quick_edit_is_signed_in_the_window_and_lands_through_the_host() {
    let root = TempDir::new().unwrap();
    let clock = TestClock::new();
    let (host, _) = host(&root, &clock);
    let host_loaded = loaded(&host);
    let window = crate::test_support::client_of(&host, verified_window(), start());
    let mut events = host.landing_events();

    let tree = host_loaded.work_tree().unwrap();
    let change = rename("l1", "Backfill events")(&tree, &keyboard()).unwrap();
    let edit = quick_edit_of(&host_loaded, &tree, &change, &keyboard().author);
    let person = Some(PersonClaim {
        name: keyboard().author.name,
    });
    let change_id = block_on(window.quick_edit_through_host(edit, person, start())).unwrap();
    let approvals = host.approvals(&change_id).unwrap();
    assert_eq!(approvals.len(), 1);
    let signed = SignedApproval::from_line(approvals[0].signed.as_deref().unwrap()).unwrap();
    assert_eq!(signed.statement.change_id, change_id);
    assert_eq!(signed.statement.basis, Basis::Edit);
    // The landing runs on the host's own threads, so this wait is on real time: a generous bound
    // that fails the test instead of hanging it.
    block_on(async {
        use futures::StreamExt as _;
        let landed = async {
            loop {
                let (id, event) = events.next().await.expect("the landing events");
                if id != change_id {
                    continue;
                }
                match event {
                    LandingEvent::Landed { .. } => return,
                    LandingEvent::Refused { .. } | LandingEvent::Conflict { .. } => {
                        panic!("{change_id} ended with {event:?}")
                    }
                    _ => {}
                }
            }
        };
        let (give_up, timeout) = futures::channel::oneshot::channel::<()>();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(120));
            give_up.send(()).ok();
        });
        futures::pin_mut!(landed);
        match futures::future::select(landed, timeout).await {
            futures::future::Either::Left(_) => {}
            futures::future::Either::Right(_) => {
                panic!("{change_id} did not land within 120 seconds")
            }
        }
    });
    assert_eq!(goal(&host_loaded, "l1"), "Backfill events");
}
