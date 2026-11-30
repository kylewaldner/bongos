//! Signed approvals of adoptions: an outside change approved in this process, a split master
//! resolved, and both over the host socket (a fake socket carrying each command as JSON). Real
//! git and a real state store in a temporary folder, fake signers and fixed trusted approvers (no
//! keyring), and the fixed test time as every clock.

use bongos_approvals_model::{
    ApprovalSigner as _, ApprovalStatement, Basis, Expected, RowState, SignedApproval, verify,
};
use bongos_project_repo_model::PersonAtKeyboard;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::master_tests::{landed_project, split_by_outside_commit};
use crate::test_support::{
    FakeSigner, client_of, fake_approvers, main_commit, outside_document, person, start, verified,
};
use crate::{
    ClientKind, HostBoundary, MasterStatus, NEEDS_A_SIGNED_APPROVAL, NEEDS_A_WINDOW,
    NeedsSignature, PeerIdentity, PersonClaim, ProjectRepo, RepoCommand, RepoReply,
    SplitResolution, StateApplyHooks,
};

fn verified_window() -> PeerIdentity {
    PeerIdentity::for_test(4242, ClientKind::Window, true)
}

/// A project with a landing, then two outside commits on master, seen by the ref watch. Returns
/// the verified commit before them, the first outside commit and the tip.
fn outside_change(root: &TempDir) -> (ProjectRepo, String, String, String) {
    let (repo, _) = landed_project(root, &StateApplyHooks::new());
    let base = verified(&repo).unwrap();
    let middle = outside_document(&repo, "one.md", "a first edit made with git");
    let tip = outside_document(&repo, "two.md", "a second edit made with git");
    let MasterStatus::Outside(seen) = block_on(repo.check_master()).unwrap() else {
        panic!("expected an outside change");
    };
    assert_eq!(seen.commit, tip);
    (repo, base, middle, tip)
}

fn signed_of(line: &str) -> SignedApproval {
    SignedApproval::from_line(line).unwrap()
}

/// Whether `line` verifies against the test approvers as the person's adoption approval.
fn verifies(repo: &ProjectRepo, line: &str) -> bool {
    let signed = signed_of(line);
    let expected = Expected {
        project_id: repo.location().id.clone(),
        change_id: String::new(),
        author_patch_id: String::new(),
        basis: Basis::Adopt,
    };
    matches!(
        verify(&signed, &*fake_approvers(|_| {}), &expected),
        RowState::Verified { .. }
    )
}

fn adopt_command(commit: &str, signed: Option<String>) -> RepoCommand {
    RepoCommand::Adopt {
        commit: commit.to_string(),
        split: false,
        person: PersonClaim {
            name: person().name,
        },
        signed,
    }
}

fn statement_from_host(repo: &ProjectRepo, commit: &str, split: bool) -> ApprovalStatement {
    let reply = block_on(HostBoundary::new(repo.clone()).accept_now(
        RepoCommand::AdoptStatement {
            commit: commit.to_string(),
            split,
        },
        &verified_window(),
        start(),
    ))
    .unwrap();
    let RepoReply::ApprovalStatement { statement } = reply else {
        panic!("unexpected reply {reply:?}");
    };
    ApprovalStatement::from_signing_bytes(statement.as_bytes()).unwrap()
}

#[test]
fn an_adoption_with_a_signed_approval_records_its_line_under_the_tip_and_each_adopted_commit() {
    let root = TempDir::new().unwrap();
    let (repo, base, middle, tip) = outside_change(&root);
    repo.set_approval_integrity_enforced(true);

    let adopted = block_on(repo.approve_outside(PersonAtKeyboard::for_test(), start())).unwrap();
    assert_eq!(adopted, tip);
    assert_eq!(verified(&repo).as_deref(), Some(tip.as_str()));
    let row = repo
        .adopted_approval(&tip)
        .unwrap()
        .expect("a row under the tip");
    assert_eq!(repo.adopted_approval(&middle).unwrap(), Some(row.clone()));
    assert_eq!(
        (row.tip.as_str(), row.base.as_str()),
        (tip.as_str(), base.as_str())
    );
    assert_eq!(row.name, person().name);
    let line = row.signed.expect("a signed line");
    assert!(verifies(&repo, &line));
    let statement = signed_of(&line).statement;
    assert_eq!(statement.basis, Basis::Adopt);
    assert_eq!(statement.adopted, vec![middle, tip]);
    // The commit master was at before is not adopted.
    assert_eq!(repo.adopted_approval(&base).unwrap(), None);
}

#[test]
fn with_signed_approvals_enforced_an_adoption_without_a_signature_is_refused() {
    let root = TempDir::new().unwrap();
    let (repo, base, middle, tip) = outside_change(&root);
    repo.set_approval_signer(None);
    repo.set_approval_integrity_enforced(true);

    let error = block_on(repo.approve_outside(PersonAtKeyboard::for_test(), start())).unwrap_err();
    assert!(error.is::<NeedsSignature>(), "{error:#}");
    // Nothing was adopted or written.
    assert_eq!(verified(&repo).as_deref(), Some(base.as_str()));
    assert_eq!(main_commit(&repo), tip);
    assert_eq!(repo.outside_change().unwrap().unwrap().commit, tip);
    assert_eq!(repo.adopted_approval(&tip).unwrap(), None);
    assert_eq!(repo.adopted_approval(&middle).unwrap(), None);
    assert!(repo.landing_holder().is_none());
}

#[test]
fn with_signed_approvals_not_enforced_an_adoption_without_a_signer_goes_on_unsigned() {
    let root = TempDir::new().unwrap();
    let (repo, _, middle, tip) = outside_change(&root);
    repo.set_approval_signer(None);
    assert!(!repo.approval_integrity_enforced());

    let adopted = block_on(repo.approve_outside(PersonAtKeyboard::for_test(), start())).unwrap();
    assert_eq!(adopted, tip);
    assert_eq!(verified(&repo).as_deref(), Some(tip.as_str()));
    assert!(repo.outside_change().unwrap().is_none());
    for commit in [&middle, &tip] {
        let row = repo.adopted_approval(commit).unwrap().expect("a row");
        assert_eq!(row.signed, None);
        assert_eq!(row.name, person().name);
    }
}

#[test]
fn a_split_resolution_records_its_signed_line_under_the_merge() {
    let root = TempDir::new().unwrap();
    let (repo, remote) = landed_project(&root, &StateApplyHooks::new());
    let (_old, new, outside) = split_by_outside_commit(&repo, &remote);
    repo.set_approval_integrity_enforced(true);

    let resolved = block_on(repo.resolve_split(
        SplitResolution::KeepBongos,
        PersonAtKeyboard::for_test(),
        start(),
    ))
    .unwrap();
    let merge = resolved.merge;
    assert_eq!(
        crate::test_support::run_git(&repo, &["rev-list", "--parents", "-n", "1", &merge]),
        format!("{merge} {new} {outside}")
    );
    let row = repo
        .adopted_approval(&merge)
        .unwrap()
        .expect("a row under the merge");
    assert_eq!(repo.adopted_approval(&outside).unwrap(), Some(row.clone()));
    assert_eq!(
        (row.tip.as_str(), row.base.as_str()),
        (outside.as_str(), new.as_str())
    );
    let line = row.signed.expect("a signed line");
    assert!(verifies(&repo, &line));
    let statement = signed_of(&line).statement;
    assert_eq!(statement.commit, outside);
    assert_eq!(statement.base.as_deref(), Some(new.as_str()));
    assert_eq!(statement.adopted, vec![outside]);
}

#[test]
fn a_peers_unsigned_adoption_claim_over_the_socket_is_refused() {
    let root = TempDir::new().unwrap();
    let (host, base, _, tip) = outside_change(&root);
    host.set_approval_signer(None);
    host.set_approval_integrity_enforced(true);
    let boundary = HostBoundary::new(host.clone());

    let error =
        block_on(boundary.accept_now(adopt_command(&tip, None), &verified_window(), start()))
            .unwrap_err();
    assert_eq!(error.to_string(), NEEDS_A_SIGNED_APPROVAL);
    // A peer that may not attest a person is refused before anything is looked at.
    let cli = PeerIdentity::for_test(4242, ClientKind::Cli, true);
    let error =
        block_on(boundary.accept_now(adopt_command(&tip, None), &cli, start())).unwrap_err();
    assert!(error.to_string().starts_with(NEEDS_A_WINDOW), "{error:#}");

    assert_eq!(verified(&host).as_deref(), Some(base.as_str()));
    assert_eq!(host.adopted_approval(&tip).unwrap(), None);
    assert_eq!(host.outside_change().unwrap().unwrap().commit, tip);
}

#[test]
fn the_adoption_statement_names_the_tip_the_base_and_every_adopted_commit() {
    let root = TempDir::new().unwrap();
    let (host, base, middle, tip) = outside_change(&root);

    let statement = statement_from_host(&host, &tip, false);
    assert_eq!(statement.basis, Basis::Adopt);
    assert_eq!(statement.project_id, host.location().id);
    assert_eq!(statement.commit, tip);
    assert_eq!(statement.base.as_deref(), Some(base.as_str()));
    assert_eq!(statement.adopted, vec![middle.clone(), tip]);
    // The window names its person.
    assert_eq!(statement.approver, "");
    // Only master's tip can be adopted.
    assert!(
        block_on(HostBoundary::new(host.clone()).accept_now(
            RepoCommand::AdoptStatement {
                commit: middle,
                split: false
            },
            &verified_window(),
            start(),
        ))
        .is_err()
    );
}

#[test]
fn a_signed_line_for_another_commit_is_refused() {
    let root = TempDir::new().unwrap();
    let (host, base, middle, tip) = outside_change(&root);
    host.set_approval_signer(None);
    host.set_approval_integrity_enforced(true);
    // A line the person really signed, adopting only the first outside commit.
    let other =
        block_on(host.adoption_statement_over(&base, &middle, &person().name, start())).unwrap();
    let line = block_on(FakeSigner::new().sign(other)).unwrap().to_line();
    assert!(verifies(&host, &line));

    let boundary = HostBoundary::new(host.clone());
    let send = |commit: &str| {
        block_on(boundary.accept_now(
            adopt_command(commit, Some(line.clone())),
            &verified_window(),
            start(),
        ))
        .unwrap_err()
        .to_string()
    };
    assert_eq!(send(&tip), NEEDS_A_SIGNED_APPROVAL);
    // Its own commit is no longer master's tip.
    assert_ne!(send(&middle), "");
    // With signed approvals not enforced, the line is still refused.
    host.set_approval_integrity_enforced(false);
    assert_eq!(send(&tip), NEEDS_A_SIGNED_APPROVAL);

    assert_eq!(verified(&host).as_deref(), Some(base.as_str()));
    assert_eq!(host.adopted_approval(&tip).unwrap(), None);
    assert_eq!(host.adopted_approval(&middle).unwrap(), None);
}

#[test]
fn a_client_window_adopts_through_the_adoption_statement_and_adopt() {
    let root = TempDir::new().unwrap();
    let (host, base, middle, tip) = outside_change(&root);
    host.set_approval_signer(None);
    host.set_approval_integrity_enforced(true);
    let window = client_of(&host, verified_window(), start());
    window.set_approval_integrity_enforced(true);

    let adopted = block_on(window.approve_outside(PersonAtKeyboard::for_test(), start())).unwrap();
    assert_eq!(adopted, tip);
    assert_eq!(verified(&host).as_deref(), Some(tip.as_str()));
    let row = host
        .adopted_approval(&tip)
        .unwrap()
        .expect("a row under the tip");
    assert_eq!(host.adopted_approval(&middle).unwrap(), Some(row.clone()));
    assert_eq!(row.base, base);
    let line = row.signed.expect("the window's signed line");
    assert!(verifies(&host, &line));
    // The window reads the adoption back from its own reader.
    assert_eq!(
        window.adopted_approval(&tip).unwrap().map(|row| row.tip),
        Some(tip)
    );
}
