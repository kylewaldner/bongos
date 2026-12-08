//! What the views are told about who approved a landed change, read again from the landing
//! record: real landings with real git and a real state store in a temporary folder, a fake
//! signer and fixed trusted approvers (no keyring), the harness's fixed start time, and landing
//! records rewritten as a tampered store would hold them.

use bongos_approvals_model::{
    ApprovalGrant, ApproverState, FixedKey, GrantScope, LandedApproval, LandedEvidence, RowState,
    SignedApproval, UnverifiedReason, generate_pkcs8, public_key, sign_grant_with, sign_with,
    trailer_text,
};
use bongos_project_repo_model::Author;
use chrono::Duration;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::approval_tests::{commit, engine_request};
use crate::landing::LandingRecord;
use crate::test_support::{
    add_task, bare_fixture_project, fake_approvers, keyboard, landed, new_copy, person, start,
    test_key,
};
use crate::{ChangeRow, ProjectRepo};

/// An agent's change adding one task, approved by the person at the keyboard at `start()` and
/// landed at `at`. Returns the change id and the approval's signed line.
fn approved_and_landed(
    repo: &ProjectRepo,
    name: &str,
    slug: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> (String, String) {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    let row = block_on(repo.approve(&copy.change_id, keyboard(), start())).unwrap();
    let line = row.signed.expect("a signed row");
    landed(
        block_on(repo.land_now(&copy.change_id, engine_request("land it", &agent), at)).unwrap(),
    );
    (copy.change_id, line)
}

/// Starts evidence at `at`, as the first landing with evidence does.
fn start_evidence_at(repo: &ProjectRepo, at: chrono::DateTime<chrono::Utc>) {
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| {
            tx.set_meta(
                crate::integrity::APPROVAL_INTEGRITY_SINCE_KEY,
                &at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            )
        })
        .unwrap();
}

fn enforced_project(root: &TempDir) -> ProjectRepo {
    let repo = bare_fixture_project(root);
    repo
}

fn row(repo: &ProjectRepo, change_id: &str) -> ChangeRow {
    repo.change(change_id).unwrap().expect("the change")
}

fn states(repo: &ProjectRepo, change_id: &str) -> Vec<ApproverState> {
    block_on(repo.approver_states(&row(repo, change_id), start()))
        .unwrap()
        .expect("states while enforced")
}

/// Rewrites the landing record of `change_id` with `evidence` (`None`: no evidence text).
fn set_evidence(repo: &ProjectRepo, change_id: &str, evidence: Option<LandedEvidence>) {
    let landings = repo.read_state(|read| read.landings()).unwrap();
    let text = landings
        .into_iter()
        .find(|(id, _)| id == change_id)
        .expect("the landing")
        .1;
    let mut record: LandingRecord = toml::from_str(&text).unwrap();
    record.evidence = evidence.as_ref().map(trailer_text);
    let text = toml::to_string(&record).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.replace_landing(change_id, &text))
        .unwrap();
}

fn evidence(approval: Option<LandedApproval>) -> LandedEvidence {
    LandedEvidence {
        approval,
        approvers_fingerprint: String::new(),
        root_key_id: String::new(),
    }
}

fn person_rows(rows: Vec<String>) -> Option<LandedApproval> {
    Some(LandedApproval::Person { rows })
}

fn is_verified(states: &[ApproverState]) -> bool {
    !states.is_empty()
        && states.iter().all(|state| {
            matches!(
                state,
                ApproverState::Row(RowState::Verified { .. }) | ApproverState::Grant { .. }
            )
        })
}

fn unverified_row(reason: UnverifiedReason) -> ApproverState {
    ApproverState::Row(RowState::Unverified {
        claimed_by: person().name,
        reason,
    })
}

/// `line` re-signed with the test key after `edit` changed its statement.
fn resigned(
    line: &str,
    edit: impl FnOnce(&mut bongos_approvals_model::ApprovalStatement),
) -> String {
    let mut statement = SignedApproval::from_line(line).unwrap().statement;
    edit(&mut statement);
    sign_with(test_key(), statement).unwrap().to_line()
}

#[test]
fn a_landed_person_approval_verifies_against_its_own_change() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let states = states(&repo, &change_id);
    assert!(is_verified(&states), "{states:?}");
}

#[test]
fn a_signed_line_of_another_change_pasted_into_the_evidence_is_not_verified() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (first, first_line) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let (second, _) = approved_and_landed(&repo, "calm-heron-0002", "beta", start());

    set_evidence(
        &repo,
        &second,
        Some(evidence(person_rows(vec![first_line]))),
    );

    assert_eq!(
        states(&repo, &second),
        vec![unverified_row(UnverifiedReason::OtherChange)]
    );
    assert!(is_verified(&states(&repo, &first)));
}

#[test]
fn a_signed_line_for_another_project_or_author_part_is_not_verified() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (change_id, line) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());

    let other_project = resigned(&line, |statement| statement.project_id = "elsewhere".into());
    set_evidence(
        &repo,
        &change_id,
        Some(evidence(person_rows(vec![other_project]))),
    );
    assert_eq!(
        states(&repo, &change_id),
        vec![unverified_row(UnverifiedReason::OtherChange)]
    );

    let other_part = resigned(&line, |statement| {
        statement.author_patch_id = "0".repeat(40)
    });
    set_evidence(
        &repo,
        &change_id,
        Some(evidence(person_rows(vec![other_part]))),
    );
    assert_eq!(
        states(&repo, &change_id),
        vec![unverified_row(UnverifiedReason::OtherChange)]
    );
}

#[test]
fn a_key_retired_before_the_landing_does_not_verify_whatever_time_the_line_claims() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let landed_at = start() + Duration::hours(2);
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", landed_at);

    // The line says it was signed at `start()`, before the key was retired; the landing was
    // after.
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys[0].retired_at = Some(start() + Duration::hours(1));
    }));

    assert_eq!(
        states(&repo, &change_id),
        vec![unverified_row(UnverifiedReason::KeyRetired)]
    );
}

/// A grant by the person at the keyboard for this project, signed with the test key, valid
/// around `start()` unless `edit` changes it.
fn grant_line(
    repo: &ProjectRepo,
    scope: GrantScope,
    edit: impl FnOnce(&mut ApprovalGrant),
) -> String {
    let mut grant = ApprovalGrant {
        grant_id: "grant-1".to_string(),
        project_id: repo.location().id.clone(),
        approver: person().name,
        key_id: String::new(),
        scope,
        created_at: start() - Duration::hours(1),
        expires_at: start() + Duration::days(1),
    };
    edit(&mut grant);
    sign_grant_with(test_key(), grant).unwrap().to_line()
}

fn with_grant(repo: &ProjectRepo, change_id: &str, grant: String) -> Vec<ApproverState> {
    set_evidence(
        repo,
        change_id,
        Some(evidence(Some(LandedApproval::Grant {
            grant,
            row: String::new(),
        }))),
    );
    states(repo, change_id)
}

fn not_covered(reason: &str) -> Vec<ApproverState> {
    vec![ApproverState::Unverified {
        claimed: person().name,
        reason: reason.to_string(),
    }]
}

#[test]
fn a_landed_grant_verifies_only_when_it_covers_this_change_of_this_project_at_landing() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let named = |id: &str| GrantScope::Changes(vec![id.to_string()]);

    let covering = grant_line(&repo, named(&change_id), |_| {});
    assert_eq!(
        with_grant(&repo, &change_id, covering),
        vec![ApproverState::Grant {
            approver: person().name
        }]
    );

    let other_change = grant_line(&repo, named("some-other-change"), |_| {});
    assert_eq!(
        with_grant(&repo, &change_id, other_change),
        not_covered("grant does not name the change")
    );

    let other_project = grant_line(&repo, named(&change_id), |grant| {
        grant.project_id = "elsewhere".to_string()
    });
    assert_eq!(
        with_grant(&repo, &change_id, other_project),
        not_covered("grant is for another project")
    );

    let expired = grant_line(&repo, named(&change_id), |grant| {
        grant.expires_at = start() - Duration::minutes(1)
    });
    assert_eq!(
        with_grant(&repo, &change_id, expired),
        not_covered("grant expired")
    );

    let people_only = GrantScope::Class {
        author_kind: bongos_approvals_model::AuthorKind::Person,
        within_task: None,
    };
    assert_eq!(
        with_grant(&repo, &change_id, grant_line(&repo, people_only, |_| {})),
        not_covered("grant is for another kind of author")
    );
}

#[test]
fn a_landed_grant_under_a_changed_root_is_not_verified() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let grant = grant_line(&repo, GrantScope::Changes(vec![change_id.clone()]), |_| {});

    let other_root = public_key(&generate_pkcs8().unwrap()).unwrap();
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys.insert(0, FixedKey::trusted("someone else", other_root));
    }));

    assert_eq!(
        with_grant(&repo, &change_id, grant),
        vec![unverified_row(UnverifiedReason::RootChanged)]
    );
}

#[test]
fn a_landing_without_evidence_after_evidence_started_is_unverified_not_pre_feature() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    // The first landing starts the evidence.
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let (later, _) = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    set_evidence(&repo, &later, None);

    assert_eq!(
        states(&repo, &later),
        vec![ApproverState::Unverified {
            claimed: String::new(),
            reason: bongos_approvals_model::OUTSIDE_VERIFIED_PATH.to_string(),
        }]
    );
}

#[test]
fn a_landing_without_evidence_before_evidence_started_is_pre_feature() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    // Landed with its evidence taken away, before the time evidence started.
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    start_evidence_at(&repo, start() + chrono::Duration::hours(1));

    set_evidence(&repo, &change_id, None);

    assert_eq!(states(&repo, &change_id), vec![ApproverState::PreFeature]);
}

#[test]
fn landed_evidence_with_no_approval_or_no_rows_is_unverified() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let (change_id, _) = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let outside = vec![ApproverState::Unverified {
        claimed: String::new(),
        reason: bongos_approvals_model::OUTSIDE_VERIFIED_PATH.to_string(),
    }];

    set_evidence(&repo, &change_id, Some(evidence(None)));
    assert_eq!(states(&repo, &change_id), outside);

    set_evidence(&repo, &change_id, Some(evidence(person_rows(Vec::new()))));
    assert_eq!(states(&repo, &change_id), outside);
}
