//! Approval grants at the landing check, through real landings on a host with no window (no
//! signer): real git and a real state store in a temporary folder, grants signed with the test
//! key against fixed trusted approvers (no keyring), and an injected clock the tests move.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_approvals_model::{
    ApprovalGrant, ApprovalSigner, ApprovalStatement, AuthorKind as GrantAuthorKind, GrantScope,
    LandedApproval, SignError, SignedApproval, SignedGrant, sign_grant_with,
};
use bongos_project_repo_model::checks::ApprovalBasis;
use bongos_project_repo_model::{Author, ChangeMeta};
use chrono::{DateTime, Duration, Utc};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::approval_tests::{
    commit, engine_request, land_now, landing, until_event, waits_for_a_person, waits_for_approval,
};
use crate::grants::APPROVAL_GRANTS_NAMESPACE;
use crate::landing::{LandingRecord, ProbePoint};
use crate::test_support::{
    add_task, bare_fixture_project, fake_approvers, landed, main_commit, new_copy, person, start,
    test_key,
};
use crate::{
    ClientKind, HostBoundary, LandMode, LandRequest, LandingResult, PeerIdentity, ProjectRepo,
    RepoCommand,
};

/// A headless host: no signer, signed approvals enforced, and a clock reading `start()` until a
/// test moves it.
fn headless_host(root: &TempDir) -> (ProjectRepo, Arc<Mutex<DateTime<Utc>>>) {
    let host = bare_fixture_project(root);
    host.set_approval_signer(None);
    let clock = Arc::new(Mutex::new(start()));
    let read = clock.clone();
    host.set_clock(Arc::new(move || *read.lock()));
    (host, clock)
}

/// A command-line client: no window, so it can attest no person.
fn cli() -> PeerIdentity {
    PeerIdentity::for_test(4242, ClientKind::Cli, false)
}

fn send(host: &ProjectRepo, command: RepoCommand) -> anyhow::Result<crate::RepoReply> {
    block_on(HostBoundary::new(host.clone()).accept_now(command, &cli(), start()))
}

/// A lane's change adding one task: with no declared-scope hook, only a person or a grant lands
/// it.
fn workflow_change(repo: &ProjectRepo, name: &str, slug: &str) -> (Author, String) {
    let lane = Author::workflow("run 7 step write");
    let copy = new_copy(repo, name, &lane);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    (lane, copy.change_id)
}

/// The person at the keyboard's grant `id` of `scope` for `project_id`, signed with the test key
/// a minute before `start()` and valid for an hour after it.
fn grant_for(project_id: &str, id: &str, scope: GrantScope) -> SignedGrant {
    grant_created(project_id, id, scope, start() - Duration::minutes(1))
}

/// [`grant_for`] signed at `created_at`.
fn grant_created(
    project_id: &str,
    id: &str,
    scope: GrantScope,
    created_at: DateTime<Utc>,
) -> SignedGrant {
    sign_grant_with(
        test_key(),
        ApprovalGrant {
            grant_id: id.to_string(),
            project_id: project_id.to_string(),
            approver: person().name,
            key_id: String::new(),
            scope,
            created_at,
            expires_at: start() + Duration::hours(1),
        },
    )
    .unwrap()
}

fn grant(repo: &ProjectRepo, id: &str, scope: GrantScope) -> SignedGrant {
    grant_for(&repo.location().id, id, scope)
}

fn add(host: &ProjectRepo, signed: &SignedGrant) -> anyhow::Result<crate::RepoReply> {
    send(
        host,
        RepoCommand::AddGrant {
            signed: signed.to_line(),
        },
    )
}

fn stored_grants(repo: &ProjectRepo) -> usize {
    repo.read_state(|read| read.kv(APPROVAL_GRANTS_NAMESPACE).scan(""))
        .unwrap()
        .len()
}

#[test]
fn a_covering_grant_lands_a_workflow_change_on_a_host_with_no_window() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    assert!(host.approval_signer().is_none());
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let signed = grant(
        &host,
        "grant-1",
        GrantScope::Changes(vec![change_id.clone()]),
    );
    add(&host, &signed).unwrap();

    let commit = landed(land_now(&host, &change_id, &lane));
    assert_eq!(main_commit(&host), commit);

    // The host wrote one unsigned row naming the grant, which the landing recorded with it.
    let rows = host.approvals(&change_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].basis, ApprovalBasis::Grant);
    assert_eq!(rows[0].signed, None);
    assert_eq!(rows[0].grant.as_deref(), Some("grant-1"));
    assert_eq!(rows[0].name, person().name);
    let landings = host.read_state(|read| read.landings()).unwrap();
    let (_, text) = landings
        .into_iter()
        .find(|(id, _)| *id == change_id)
        .expect("the landing record");
    let record = toml::from_str::<LandingRecord>(&text).unwrap();
    match record.evidence().and_then(|evidence| evidence.approval) {
        Some(LandedApproval::Grant { grant, row }) => {
            assert_eq!(grant, signed.to_line());
            assert!(row.contains("grant-1"), "{row}");
        }
        other => panic!("expected grant evidence, got {other:?}"),
    }
}

#[test]
fn an_expired_grant_waits() {
    let root = TempDir::new().unwrap();
    let (host, clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();

    // The grant expires before the change is landed.
    *clock.lock() = start() + Duration::hours(2);
    let reason = waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
    assert!(reason.starts_with("waiting for approval"), "{reason}");
    assert!(host.approvals(&change_id).unwrap().is_empty());
}

#[test]
fn expiry_while_queued_is_caught_by_the_in_queue_recheck() {
    let root = TempDir::new().unwrap();
    let (host, clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();
    // The grant covers the change before the queue; it expires as the change enters it.
    host.set_probe(Arc::new(move |point, _| -> BoxFuture<'static, bool> {
        if point == ProbePoint::InQueue {
            *clock.lock() = start() + Duration::hours(2);
        }
        async { false }.boxed()
    }));

    let before = main_commit(&host);
    let mut events = host.landing_events();
    let mut landing = landing(&host, &change_id, engine_request("lane", &lane));
    block_on(async {
        until_event(&mut landing, &mut events, &change_id, waits_for_approval).await;
        host.abandon_now(&change_id, start()).await.unwrap();
        assert_eq!(landing.await.unwrap(), LandingResult::Abandoned);
    });
    assert_eq!(
        main_commit(&host),
        before,
        "an expired grant landed the change"
    );
    // The grant covered the change once (its row was written then), and that row does not count
    // by itself.
    let rows = host.approvals(&change_id).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].basis, ApprovalBasis::Grant);
}

#[test]
fn a_revoked_grant_waits() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let signed = grant(
        &host,
        "grant-1",
        GrantScope::Changes(vec![change_id.clone()]),
    );
    add(&host, &signed).unwrap();

    // Anyone may revoke, a client with no window too.
    send(
        &host,
        RepoCommand::RevokeGrant {
            grant_id: "grant-1".to_string(),
        },
    )
    .unwrap();
    waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
    // A revoked grant is never taken again.
    assert!(add(&host, &signed).is_err());
}

#[test]
fn a_class_grant_out_of_its_scope_waits() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let lane = Author::workflow("run 7 step write");
    // A child task of `backfill` (l1).
    let copy = new_copy(&host, "amber-otter-0001", &lane);
    add_task(&copy, "backfill/tasks/part", "p1");
    commit(&host, &copy, "add part");
    // A grant for automatic authors' changes inside `report` (l2), and one for people's changes.
    for (id, author_kind, within_task) in [
        ("grant-report", GrantAuthorKind::Agent, Some("l2")),
        ("grant-people", GrantAuthorKind::Person, None),
    ] {
        add(
            &host,
            &grant(
                &host,
                id,
                GrantScope::Class {
                    author_kind,
                    within_task: within_task.map(str::to_string),
                },
            ),
        )
        .unwrap();
    }
    waits_for_a_person(&host, &copy.change_id, engine_request("lane", &lane));

    // Inside the grant's task, the same kind of change lands.
    add(
        &host,
        &grant(
            &host,
            "grant-backfill",
            GrantScope::Class {
                author_kind: GrantAuthorKind::Agent,
                within_task: Some("l1".to_string()),
            },
        ),
    )
    .unwrap();
    let inside = new_copy(&host, "bold-wren-0002", &lane);
    add_task(&inside, "backfill/tasks/other", "p2");
    commit(&host, &inside, "add other");
    landed(land_now(&host, &inside.change_id, &lane));
    let rows = host.approvals(&inside.change_id).unwrap();
    assert_eq!(rows[0].grant.as_deref(), Some("grant-backfill"));
}

#[test]
fn a_grant_with_a_bad_signature_is_refused_at_add_grant() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let mut signed = grant(
        &host,
        "grant-1",
        GrantScope::Changes(vec![change_id.clone()]),
    );
    signed.signature[0] ^= 0xff;

    let error = add(&host, &signed).unwrap_err().to_string();
    assert!(error.contains("does not verify"), "{error}");
    assert_eq!(stored_grants(&host), 0);
    waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
}

#[test]
fn a_grant_for_another_project_is_refused() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (_, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let signed = grant_for(
        "another-project",
        "grant-1",
        GrantScope::Changes(vec![change_id]),
    );

    let error = add(&host, &signed).unwrap_err().to_string();
    assert!(error.contains("another project"), "{error}");
    assert_eq!(stored_grants(&host), 0);
}

#[test]
fn a_grant_whose_key_is_retired_before_landing_does_not_land() {
    let root = TempDir::new().unwrap();
    let (host, clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();

    // The key is retired after the grant was signed and taken, before the change lands.
    host.set_approval_verifiers(fake_approvers(|keys| {
        keys[0].retired_at = Some(start() + Duration::minutes(1));
    }));
    *clock.lock() = start() + Duration::minutes(2);
    let reason = waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
    assert!(reason.starts_with("waiting for approval"), "{reason}");
    assert!(host.approvals(&change_id).unwrap().is_empty());

    // Nor is a grant signed with the key before it was retired taken after.
    let fresh = grant_created(
        &host.location().id,
        "grant-2",
        GrantScope::Changes(vec![change_id]),
        start(),
    );
    let error = add(&host, &fresh).unwrap_err().to_string();
    assert!(error.contains("retired"), "{error}");
}

#[test]
fn a_grant_signed_long_before_it_is_added_is_refused() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (_, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let old = grant_created(
        &host.location().id,
        "grant-1",
        GrantScope::Changes(vec![change_id]),
        start() - Duration::minutes(11),
    );

    let error = add(&host, &old).unwrap_err().to_string();
    assert!(error.contains("too long before"), "{error}");
    assert_eq!(stored_grants(&host), 0);
}

#[test]
fn adding_a_grant_lands_a_change_already_waiting() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    let mut events = host.landing_events();
    let mut landing = landing(&host, &change_id, engine_request("lane", &lane));
    block_on(until_event(
        &mut landing,
        &mut events,
        &change_id,
        waits_for_approval,
    ));

    // The grant arrives while the change waits on a host with no window.
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();
    let commit = landed(block_on(landing).unwrap());
    assert_eq!(main_commit(&host), commit);
    let rows = host.approvals(&change_id).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].grant.as_deref(), Some("grant-1"));
}

#[test]
fn a_check_only_run_writes_no_grant_row() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();

    let before = main_commit(&host);
    let checked = block_on(host.land_now(
        &change_id,
        LandRequest {
            meta: ChangeMeta::new("check", lane.clone()),
            mode: LandMode::CheckOnly,
        },
        start(),
    ))
    .unwrap();
    let LandingResult::Checked { checks, .. } = checked else {
        panic!("expected check results, got {checked:?}");
    };
    let approval = checks
        .iter()
        .find(|check| check.check == "approval")
        .unwrap();
    assert!(
        matches!(approval.outcome, crate::CheckOutcome::Pass),
        "{:?}",
        approval.outcome
    );
    assert_eq!(main_commit(&host), before);
    assert!(host.approvals(&change_id).unwrap().is_empty());

    // Landing it writes the row.
    landed(land_now(&host, &change_id, &lane));
    assert_eq!(host.approvals(&change_id).unwrap().len(), 1);
}

#[test]
fn a_grant_revoked_after_the_in_queue_judgment_stops_the_landing() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();
    // The grant is revoked after it was judged in the queue, just before the state transaction.
    let revoker = host.clone();
    host.set_probe(Arc::new(move |point, _| -> BoxFuture<'static, bool> {
        if point == ProbePoint::BeforeStateTransaction {
            revoker.revoke_grant_here("grant-1", start()).unwrap();
        }
        async { false }.boxed()
    }));

    let before = main_commit(&host);
    let mut events = host.landing_events();
    let mut landing = landing(&host, &change_id, engine_request("lane", &lane));
    block_on(async {
        until_event(&mut landing, &mut events, &change_id, waits_for_approval).await;
        host.abandon_now(&change_id, start()).await.unwrap();
        assert_eq!(landing.await.unwrap(), LandingResult::Abandoned);
    });
    host.set_probe(Arc::new(|_, _| -> BoxFuture<'static, bool> {
        async { false }.boxed()
    }));
    assert_eq!(
        main_commit(&host),
        before,
        "a revoked grant landed the change"
    );
    let landings = host.read_state(|read| read.landings()).unwrap();
    assert!(landings.iter().all(|(id, _)| *id != change_id));
}

/// A signer that counts the times it is asked and signs nothing.
struct CountingSigner(Arc<AtomicUsize>);

impl ApprovalSigner for CountingSigner {
    fn sign(
        &self,
        _statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(futures::future::ready(Err(SignError::Failed(
            "asked to sign".to_string(),
        ))))
    }
}

#[test]
fn no_grant_and_no_row_waits_and_the_engine_never_signs() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let asked = Arc::new(AtomicUsize::new(0));
    host.set_approval_signer(Some(Arc::new(CountingSigner(asked.clone()))));
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");

    let reason = waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
    assert!(reason.starts_with("waiting for approval"), "{reason}");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "the engine asked to sign");
    assert!(host.approvals(&change_id).unwrap().is_empty());
    assert_eq!(stored_grants(&host), 0);
}

// A grant a person recorded while approvals were given here is kept, but once the project's
// authority gives them elsewhere (a handoff to github) it stands in for no one: the change waits
// for a person with the deferred message, and no grant row is written.
#[test]
fn a_grant_recorded_before_the_handoff_is_not_honored_under_github() {
    let root = TempDir::new().unwrap();
    let (host, _clock) = headless_host(&root);
    let (lane, change_id) = workflow_change(&host, "amber-otter-0001", "alpha");
    add(
        &host,
        &grant(
            &host,
            "grant-1",
            GrantScope::Changes(vec![change_id.clone()]),
        ),
    )
    .unwrap();
    assert_eq!(stored_grants(&host), 1);

    crate::approval_tests::approvals_elsewhere(&host);
    let reason = waits_for_a_person(&host, &change_id, engine_request("lane", &lane));
    assert!(reason.starts_with("waiting for approval"), "{reason}");
    assert!(
        reason.contains(&crate::RepoError::ApprovalsDeferred.to_string()),
        "{reason}"
    );
    assert!(host.approvals(&change_id).unwrap().is_empty());
    assert_eq!(stored_grants(&host), 1, "the grant itself is kept");
}
