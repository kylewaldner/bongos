//! Signed person approvals at the landing check, through real landings: real git and a real state
//! store in a temporary folder, a fake signer and fixed trusted approvers (no keyring), and the
//! fixed test time.

use std::sync::Arc;

use bongos_approvals_model::{
    ApprovalSigner, ApprovalStatement, Method, SignError, SignedApproval, sign_with,
};
use bongos_project_repo_model::Author;
use chrono::{DateTime, SecondsFormat, Utc};
use futures::executor::block_on;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::approval::PersonGrant;
use crate::approval_tests::{
    commit, edge_and_stamp, engine_request, land_now, landing, until_event, waits_for_a_person,
    waits_for_approval,
};
use crate::test_support::{
    FakeSigner, add_task, bare_fixture_project, fake_approvers, keyboard, land_as, landed,
    main_commit, new_copy, person, request, start, test_key, write_definition,
};
use crate::{LandingEvent, LandingResult, NeedsSignature, ProjectRepo};

/// An agent's change adding one task, in a project with no automatic rule: only a person's
/// approval lands it.
fn agent_change(repo: &ProjectRepo, name: &str, slug: &str) -> (Author, String) {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    (agent, copy.change_id)
}

fn approve(repo: &ProjectRepo, change_id: &str) -> crate::ApprovalRow {
    block_on(repo.approve(change_id, keyboard(), start())).unwrap()
}

/// A signer that signs with the test key and then damages the signature.
struct DamagingSigner;

impl ApprovalSigner for DamagingSigner {
    fn sign(
        &self,
        statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        let mut signed = sign_with(test_key(), statement).unwrap();
        signed.signature[0] ^= 0xff;
        Box::pin(futures::future::ready(Ok(signed)))
    }
}

#[test]
fn a_signed_approval_lands_while_enforced() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    let row = approve(&repo, &change_id);
    let line = row.signed.clone().expect("the row carries the signed line");
    let signed = SignedApproval::from_line(&line).unwrap();
    assert_eq!(signed.statement.change_id, change_id);
    assert_eq!(signed.statement.approver, person().name);
    assert_eq!(signed.statement.author_patch_id, row.author_patch_id);
    assert_eq!(repo.approvals(&change_id).unwrap(), vec![row]);

    landed(land_now(&repo, &change_id, &agent));
}

#[test]
fn a_planted_unsigned_row_waits_and_names_the_claimed_approver() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    // A row written with no signature, as anything that can write the store could.
    repo.set_approval_signer(None);
    assert_eq!(approve(&repo, &change_id).signed, None);

    repo.set_approval_integrity_enforced(true);
    let reason = waits_for_a_person(&repo, &change_id, engine_request("agent", &agent));
    assert_eq!(
        reason,
        format!(
            "waiting for approval: unverified approval claimed by {}: no signature; \
             no own-subtree rule approved it; run project: approve",
            person().name
        )
    );
}

#[test]
fn a_row_whose_signature_does_not_match_waits() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    repo.set_approval_signer(Some(Arc::new(DamagingSigner)));
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    assert!(approve(&repo, &change_id).signed.is_some());

    let reason = waits_for_a_person(&repo, &change_id, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: signature does not match",
            person().name
        )),
        "{reason}"
    );
}

#[test]
fn a_weaker_approval_lands_and_waits_when_the_policy_refuses_weaker_ones() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    let paired = || {
        Arc::new(FakeSigner {
            method: Method::Paired {
                requested_on: "laptop".to_string(),
            },
            ..FakeSigner::new()
        })
    };
    repo.set_approval_integrity_enforced(true);
    repo.set_approval_signer(Some(paired()));
    let (agent, first) = agent_change(&repo, "amber-otter-0001", "alpha");
    approve(&repo, &first);
    landed(land_now(&repo, &first, &agent));

    // The project refuses weaker approvals from now on; a person lands that policy.
    repo.set_approval_signer(Some(Arc::new(FakeSigner::new())));
    let policy = new_copy(&repo, "eager-gull-0002", &person());
    write_definition(
        &policy,
        "project.toml",
        &format!(
            "{}\n[approval]\nweaker = \"refuse\"\n",
            crate::test_support::PROJECT_TOML
        ),
    );
    landed(
        block_on(land_as(
            &repo,
            &policy.change_id,
            request("policy", &person()),
            start(),
        ))
        .unwrap(),
    );

    repo.set_approval_signer(Some(paired()));
    let (agent, second) = agent_change(&repo, "calm-heron-0003", "beta");
    approve(&repo, &second);
    let reason = waits_for_a_person(&repo, &second, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "the approval by {} has weaker verification (confirmed by pairing from another \
             machine), which the project's policy refuses",
            person().name
        )),
        "{reason}"
    );
}

#[test]
fn with_enforce_off_rows_count_as_they_always_did() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    assert!(!repo.approval_integrity_enforced());

    // No rows: the same reason, enforced or not.
    let author = person();
    let today = "waiting for approval: no person approved this version of the change; \
                 run project: approve";
    for (name, enforce) in [("amber-otter-0001", false), ("bold-wren-0004", true)] {
        repo.set_approval_integrity_enforced(enforce);
        let copy = new_copy(&repo, name, &author);
        add_task(&copy, "alpha", "a1");
        commit(&repo, &copy, "add alpha");
        assert_eq!(
            waits_for_a_person(&repo, &copy.change_id, engine_request("edit", &author)),
            today
        );
    }
    repo.set_approval_integrity_enforced(false);

    // An unsigned row and a badly signed one count while not enforced.
    repo.set_approval_signer(None);
    let (agent, unsigned) = agent_change(&repo, "calm-heron-0002", "beta");
    assert_eq!(approve(&repo, &unsigned).signed, None);
    landed(land_now(&repo, &unsigned, &agent));
    repo.set_approval_signer(Some(Arc::new(DamagingSigner)));
    let (agent, damaged) = agent_change(&repo, "dry-finch-0003", "gamma");
    approve(&repo, &damaged);
    landed(land_now(&repo, &damaged, &agent));
}

#[test]
fn an_approval_signed_with_a_retired_key_waits() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys[0].retired_at = Some(start() - chrono::Duration::hours(1));
    }));
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    approve(&repo, &change_id);

    let reason = waits_for_a_person(&repo, &change_id, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: key retired before the approval",
            person().name
        )),
        "{reason}"
    );
}

/// The statement a person would sign to approve `change_id` as it is now, at `at`.
fn statement_to_sign(repo: &ProjectRepo, change_id: &str, at: DateTime<Utc>) -> ApprovalStatement {
    repo.set_approval_signer(None);
    let error = block_on(repo.approve(change_id, keyboard(), start())).unwrap_err();
    let mut statement = error
        .downcast_ref::<NeedsSignature>()
        .expect("a statement to sign")
        .statement
        .clone();
    statement.at = at;
    statement
}

/// Writes an approval row straight into the store, as anything that can write it could: the
/// signed line `signed`, with the row's own `amend_patch_id` and `at`.
fn plant(
    repo: &ProjectRepo,
    change_id: &str,
    signed: &SignedApproval,
    amend_patch_id: &str,
    at: DateTime<Utc>,
) {
    let statement = &signed.statement;
    let mut record = toml::Table::new();
    for (key, value) in [
        ("author_patch_id", statement.author_patch_id.clone()),
        ("amend_patch_id", amend_patch_id.to_string()),
        ("commit", statement.commit.clone()),
        ("basis", "person-approve".to_string()),
        ("name", statement.approver.clone()),
        ("at", at.to_rfc3339_opts(SecondsFormat::Secs, true)),
        ("signed", signed.to_line()),
    ] {
        record.insert(key.to_string(), toml::Value::String(value));
    }
    let text = toml::to_string(&record).unwrap();
    let writer = repo.writer_or_error().unwrap();
    writer
        .transact(|tx| tx.add_approval(change_id, &text))
        .unwrap();
}

#[test]
fn a_planted_row_whose_amendments_differ_from_its_signed_statement_waits() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    repo.add_amending_check(Arc::new(edge_and_stamp(1)));
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    // The person signed the author part alone, before any amendment existed.
    let statement = statement_to_sign(&repo, &change_id, start());
    assert_eq!(statement.amend_patch_id, "");
    let signed = sign_with(test_key(), statement).unwrap();

    let before = main_commit(&repo);
    let mut events = repo.landing_events();
    let mut landing = landing(&repo, &change_id, engine_request("agent", &agent));
    let reason = block_on(async {
        until_event(&mut landing, &mut events, &change_id, waits_for_approval).await;
        assert_eq!(
            repo.change(&change_id)
                .unwrap()
                .unwrap()
                .amend_commits
                .len(),
            1
        );
        // The amending check amended the change: the statement to sign now names amendments.
        let error = repo
            .approve(&change_id, keyboard(), start())
            .await
            .unwrap_err();
        let current = error
            .downcast_ref::<NeedsSignature>()
            .expect("a statement to sign")
            .statement
            .amend_patch_id
            .clone();
        assert_ne!(current, "");
        // The signed line for no amendments, copied into a row edited to claim the current ones.
        plant(&repo, &change_id, &signed, &current, start());
        assert_eq!(repo.approvals(&change_id).unwrap().len(), 1);
        repo.engine.signal.notify();
        let event = until_event(&mut landing, &mut events, &change_id, |event| {
            matches!(event, LandingEvent::Waiting { approvals: 1, .. })
        })
        .await;
        repo.abandon_now(&change_id, start()).await.unwrap();
        assert_eq!(landing.await.unwrap(), LandingResult::Abandoned);
        match event {
            LandingEvent::Waiting { reason, .. } => reason,
            _ => unreachable!(),
        }
    });
    assert_eq!(
        main_commit(&repo),
        before,
        "the planted row landed the change"
    );
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: statement is for another change",
            person().name
        )),
        "{reason}"
    );
}

#[test]
fn a_planted_row_signed_with_a_retired_key_before_it_retired_waits() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let retired_at = start() - chrono::Duration::hours(1);
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys[0].retired_at = Some(retired_at);
    }));
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    // The retired key signs a statement dated before it retired, in a row dated the same.
    let early = retired_at - chrono::Duration::hours(1);
    let signed = sign_with(test_key(), statement_to_sign(&repo, &change_id, early)).unwrap();
    plant(
        &repo,
        &change_id,
        &signed,
        &signed.statement.amend_patch_id,
        early,
    );

    let reason = waits_for_a_person(&repo, &change_id, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: key retired before the approval",
            person().name
        )),
        "{reason}"
    );
}

#[test]
fn a_key_retired_while_the_change_waits_no_longer_verifies_its_approval() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let retired_at = start() + chrono::Duration::hours(1);
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys[0].retired_at = Some(retired_at);
    }));
    let clock = Arc::new(Mutex::new(start()));
    let read = clock.clone();
    repo.set_clock(Arc::new(move || *read.lock()));
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    let before = main_commit(&repo);
    let mut events = repo.landing_events();
    let mut landing = landing(&repo, &change_id, engine_request("agent", &agent));
    let reason = block_on(async {
        until_event(&mut landing, &mut events, &change_id, waits_for_approval).await;
        // The key retires while the change waits at step 4; the approval signed with it earlier
        // (the landing started before the retirement) arrives after.
        *clock.lock() = retired_at + chrono::Duration::hours(1);
        repo.approve(&change_id, keyboard(), start()).await.unwrap();
        let event = until_event(&mut landing, &mut events, &change_id, |event| {
            matches!(event, LandingEvent::Waiting { approvals: 1, .. })
        })
        .await;
        repo.abandon_now(&change_id, start()).await.unwrap();
        assert_eq!(landing.await.unwrap(), LandingResult::Abandoned);
        match event {
            LandingEvent::Waiting { reason, .. } => reason,
            _ => unreachable!(),
        }
    });
    assert_eq!(
        main_commit(&repo),
        before,
        "a retired key's approval landed"
    );
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: key retired before the approval",
            person().name
        )),
        "{reason}"
    );
}

#[test]
fn with_no_signer_approving_returns_the_statement_to_sign_and_writes_no_row() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    repo.set_approval_signer(None);
    let error = block_on(repo.approve(&change_id, keyboard(), start())).unwrap_err();
    let needs = error
        .downcast_ref::<NeedsSignature>()
        .expect("a statement to sign");
    assert_eq!(needs.statement.change_id, change_id);
    assert_eq!(needs.statement.approver, person().name);
    assert_eq!(needs.statement.at, start());
    let statement = needs.statement.clone();

    // A machine without a key store, and a signing that fails, write nothing either.
    repo.set_approval_signer(Some(Arc::new(FakeSigner {
        error: Some(SignError::NoKeyStore("no keyring".to_string())),
        ..FakeSigner::new()
    })));
    let error = block_on(repo.approve(&change_id, keyboard(), start())).unwrap_err();
    assert!(error.downcast_ref::<NeedsSignature>().is_some());
    repo.set_approval_signer(Some(Arc::new(FakeSigner {
        error: Some(SignError::Failed("the key is locked".to_string())),
        ..FakeSigner::new()
    })));
    let error = block_on(repo.approve(&change_id, keyboard(), start())).unwrap_err();
    assert_eq!(
        error.downcast_ref::<SignError>(),
        Some(&SignError::Failed("the key is locked".to_string()))
    );
    assert!(repo.approvals(&change_id).unwrap().is_empty());

    // The statement signed elsewhere is taken from a verified peer, and lands.
    let signed = sign_with(test_key(), statement).unwrap();
    let mut other_change = signed.statement.clone();
    other_change.change_id = "another change".to_string();
    let mut other_amendments = signed.statement.clone();
    other_amendments.amend_patch_id = "other amendments".to_string();
    let mut other_commit = signed.statement.clone();
    other_commit.commit = "another commit".to_string();
    for other in [other_change, other_amendments, other_commit] {
        let other = sign_with(test_key(), other).unwrap();
        assert!(
            block_on(repo.approve_with(
                &change_id,
                PersonGrant::for_signed_peer(person().name, other),
                start(),
            ))
            .is_err()
        );
    }
    assert!(repo.approvals(&change_id).unwrap().is_empty());
    let row = block_on(repo.approve_with(
        &change_id,
        PersonGrant::for_signed_peer(person().name, signed.clone()),
        start(),
    ))
    .unwrap();
    assert_eq!(row.signed, Some(signed.to_line()));
    landed(land_now(&repo, &change_id, &agent));
}

#[test]
fn a_signed_approval_still_counts_after_its_change_is_rebased() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    let row = approve(&repo, &change_id);
    let before = main_commit(&repo);

    // Master moves under the approved change: a person lands another change first.
    let other = new_copy(&repo, "calm-heron-0002", &person());
    add_task(&other, "beta", "b1");
    landed(
        block_on(land_as(
            &repo,
            &other.change_id,
            request("other", &person()),
            start(),
        ))
        .unwrap(),
    );
    let moved = main_commit(&repo);
    assert_ne!(moved, before);

    let landed_commit = landed(land_now(&repo, &change_id, &agent));
    let parent = crate::test_support::run_git(&repo, &["rev-parse", &format!("{landed_commit}^")]);
    assert_eq!(parent, moved, "the change landed on the moved master");
    assert_eq!(repo.approvals(&change_id).unwrap(), vec![row]);
}
