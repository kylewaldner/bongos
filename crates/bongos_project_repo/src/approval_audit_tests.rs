//! The approval history walk over real landings: real git and a real state store in a temporary
//! folder, a fake signer and fixed trusted approvers (no keyring), every time an offset from the
//! harness's injected start time, and landing records rewritten as a tampered store would hold
//! them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_approvals_model::{
    ApprovalGrant, ApproverState, EVIDENCE_DIFFERS, GRANT_NOT_COVERING, GrantScope, LandedEvidence,
    LandingState, Method, OUTSIDE_VERIFIED_PATH, RowState, WeakerReason, sign_grant_with,
    trailer_text,
};
use bongos_project_repo_model::Author;
use chrono::{DateTime, Duration, Utc};
use futures::executor::block_on;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::approval_tests::{commit, engine_request};
use crate::landing::{LandOptions, LandingRecord};
use crate::test_support::{
    FakeSigner, add_task, bare_fixture_project, keyboard, landed, new_copy, person, start, test_key,
};
use crate::{ApprovalAudit, ProjectRepo};

fn enforced_project(root: &TempDir) -> ProjectRepo {
    let repo = bare_fixture_project(root);
    repo.set_approval_integrity_enforced(true);
    repo
}

/// An agent's change adding one task, approved by the person at the keyboard at `start()` and
/// landed at `at`. Returns the change id.
fn approved_and_landed(repo: &ProjectRepo, name: &str, slug: &str, at: DateTime<Utc>) -> String {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    block_on(repo.approve(&copy.change_id, keyboard(), start())).unwrap();
    landed(
        block_on(repo.land_now(&copy.change_id, engine_request("land it", &agent), at)).unwrap(),
    );
    copy.change_id
}

fn without_squash(repo: &ProjectRepo) {
    repo.set_land_options(LandOptions {
        squash: false,
        ..LandOptions::default()
    });
}

fn audit(repo: &ProjectRepo) -> ApprovalAudit {
    block_on(repo.verify_approvals(|_, _| {}, &AtomicBool::new(false))).unwrap()
}

fn state_of(audit: &ApprovalAudit, change_id: &str) -> LandingState {
    audit
        .landings
        .iter()
        .find(|landing| landing.change_id == change_id)
        .expect("the landing is audited")
        .state
        .clone()
}

fn failing(reason: &str) -> LandingState {
    LandingState::Failing {
        claimed: person().name,
        reason: reason.to_string(),
    }
}

fn record(repo: &ProjectRepo, change_id: &str) -> LandingRecord {
    let landings = repo.read_state(|read| read.landings()).unwrap();
    let text = landings
        .into_iter()
        .find(|(id, _)| id == change_id)
        .expect("the landing")
        .1;
    toml::from_str(&text).unwrap()
}

/// Rewrites the landing record of `change_id` with `evidence` (`None`: no evidence text).
fn set_evidence(repo: &ProjectRepo, change_id: &str, evidence: Option<LandedEvidence>) {
    let mut record = record(repo, change_id);
    record.evidence = evidence.as_ref().map(trailer_text);
    let text = toml::to_string(&record).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.replace_landing(change_id, &text))
        .unwrap();
}

#[test]
fn a_clean_history_reports_zero_failures_and_the_count_checked() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let empty = audit(&repo);
    assert_eq!((empty.checked, empty.failing), (0, 0));
    assert_eq!(empty.summary(), "checked 0 approvals");

    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let second = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    let audit = audit(&repo);
    assert_eq!((audit.checked, audit.failing), (2, 0), "{audit:?}");
    assert_eq!(audit.summary(), "checked 2 approvals");
    let order: Vec<&str> = audit
        .landings
        .iter()
        .map(|landing| landing.change_id.as_str())
        .collect();
    assert_eq!(order, vec![first.as_str(), second.as_str()]);
    for landing in &audit.landings {
        assert_eq!(landing.state, LandingState::Ok, "{landing:?}");
        assert!(
            matches!(
                landing.approvers.as_slice(),
                [ApproverState::Row(RowState::Verified { approver, .. })] if *approver == person().name
            ),
            "{landing:?}"
        );
    }
}

#[test]
fn a_pre_feature_landing_groups_apart_and_does_not_fail() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    // A landing from before evidence was recorded: no evidence and no trailers in its commit.
    without_squash(&repo);
    let old = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    set_evidence(&repo, &old, None);

    repo.set_approval_integrity_enforced(true);
    repo.set_land_options(LandOptions::default());
    let new = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &old), LandingState::PreFeature);
    assert_eq!(state_of(&audit, &new), LandingState::Ok);
    assert_eq!(
        (audit.checked, audit.pre_feature, audit.failing),
        (2, 1, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 2 approvals, 1 pre-feature");
}

#[test]
fn evidence_edited_after_landing_fails_as_evidence_differs() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let mut evidence = record(&repo, &change_id).evidence().expect("the evidence");
    evidence.approvers_fingerprint = "edited".to_string();

    set_evidence(&repo, &change_id, Some(evidence));

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &change_id), failing(EVIDENCE_DIFFERS));
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn a_squashed_landing_whose_commit_lost_its_trailers_fails_as_evidence_differs() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let mut landing = record(&repo, &change_id);
    assert_eq!(landing.squash, Some(true));

    // The landed commit rewritten with other content and a message without any trailers.
    let git = repo.git();
    let repository = &repo.location().repository;
    let tree = block_on(git.rev_parse(repository, &format!("{}^{{tree}}", landing.old))).unwrap();
    let rewritten = block_on(git.commit_tree(
        repository,
        &tree,
        &[&landing.old],
        "add alpha\n",
        &crate::Identity::default(),
    ))
    .unwrap();
    landing.commit = rewritten;
    let text = toml::to_string(&landing).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.replace_landing(&change_id, &text))
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &change_id), failing(EVIDENCE_DIFFERS));
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn evidence_deleted_after_since_fails_as_recorded_outside_the_verified_path() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    // The first landing starts the evidence; the later one lands without squash, so its commit
    // carries no trailers, and its record's evidence is then deleted.
    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    without_squash(&repo);
    let later = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    assert_eq!(state_of(&audit(&repo), &later), LandingState::Ok);

    set_evidence(&repo, &later, None);

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &first), LandingState::Ok);
    assert_eq!(
        state_of(&audit, &later),
        LandingState::Failing {
            claimed: String::new(),
            reason: OUTSIDE_VERIFIED_PATH.to_string(),
        }
    );
    assert_eq!((audit.checked, audit.failing), (2, 1));
}

#[test]
fn a_weaker_landing_groups_apart() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let plain = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    repo.set_approval_signer(Some(Arc::new(FakeSigner {
        method: Method::Paired {
            requested_on: "laptop".to_string(),
        },
        ..FakeSigner::new()
    })));
    let paired = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &plain), LandingState::Ok);
    assert_eq!(
        state_of(&audit, &paired),
        LandingState::Weaker {
            reason: WeakerReason::Paired.text().to_string()
        }
    );
    assert_eq!(
        (audit.checked, audit.weaker, audit.failing),
        (2, 1, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 2 approvals, 1 weaker");
}

#[test]
fn a_grant_revoked_before_landing_fails() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    repo.set_approval_signer(None);
    let clock = Arc::new(Mutex::new(start()));
    let read = clock.clone();
    repo.set_clock(Arc::new(move || *read.lock()));
    let lane = Author::workflow("run 7 step write");
    let copy = new_copy(&repo, "amber-otter-0001", &lane);
    add_task(&copy, "alpha", "alpha-1");
    commit(&repo, &copy, "add alpha");
    let grant = sign_grant_with(
        test_key(),
        ApprovalGrant {
            grant_id: "grant-1".to_string(),
            project_id: repo.location().id.clone(),
            approver: person().name,
            key_id: String::new(),
            scope: GrantScope::Changes(vec![copy.change_id.clone()]),
            created_at: start() - Duration::minutes(1),
            expires_at: start() + Duration::hours(1),
        },
    )
    .unwrap();
    repo.add_grant_here(&grant.to_line(), start()).unwrap();
    let landed_at = start() + Duration::minutes(10);
    *clock.lock() = landed_at;
    landed(
        block_on(repo.land_now(&copy.change_id, engine_request("land it", &lane), landed_at))
            .unwrap(),
    );
    let before = audit(&repo);
    assert_eq!(state_of(&before, &copy.change_id), LandingState::Ok);
    assert_eq!(
        before.landings[0].approvers,
        vec![ApproverState::Grant {
            approver: person().name
        }]
    );

    // A revocation dated before the landing, which the landing should have seen.
    *clock.lock() = landed_at - Duration::minutes(5);
    repo.revoke_grant_here("grant-1", landed_at - Duration::minutes(5))
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(
        state_of(&audit, &copy.change_id),
        failing(GRANT_NOT_COVERING)
    );
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn cancel_stops_early_with_a_partial_result() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    approved_and_landed(
        &repo,
        "eager-gull-0003",
        "gamma",
        start() + Duration::hours(2),
    );
    let cancel = AtomicBool::new(false);
    let mut reports = Vec::new();

    let audit = block_on(repo.verify_approvals_every(
        1,
        |done, total| {
            reports.push((done, total));
            cancel.store(true, Ordering::SeqCst);
        },
        &cancel,
    ))
    .unwrap();

    assert!(audit.cancelled);
    assert_eq!(reports, vec![(1, 3)]);
    assert_eq!(audit.checked, 1);
    assert_eq!(audit.landings.len(), 1);
    assert_eq!(audit.landings[0].change_id, first);
    assert_eq!(audit.summary(), "checked 1 approval (cancelled)");
}

#[test]
fn it_runs_while_a_writer_holds_the_store() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let writer = repo.writer_or_error().unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    /// Releases the holder when dropped, so a panic in the scope cannot leave it waiting.
    struct Release(std::sync::mpsc::Sender<()>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.send(()).ok();
        }
    }

    let audit = std::thread::scope(|scope| {
        let release = Release(release_tx);
        let holder = scope.spawn(move || {
            writer.transact(|tx| {
                tx.set_meta("audit-test-held", "yes")?;
                held_tx.send(()).unwrap();
                release_rx.recv().ok();
                Ok(())
            })
        });
        held_rx.recv().unwrap();
        // The writer is inside a transaction it has not committed.
        let audit = audit(&repo);
        drop(release);
        holder.join().unwrap().unwrap();
        audit
    });

    assert_eq!((audit.checked, audit.failing), (1, 0), "{audit:?}");
    assert_eq!(state_of(&audit, &change_id), LandingState::Ok);
    assert_eq!(
        repo.read_state(|read| read.meta("audit-test-held"))
            .unwrap(),
        Some("yes".to_string())
    );
}
