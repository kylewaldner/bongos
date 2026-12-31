//! Signed approvals across the host socket: a window of another process (its own repository on a
//! reader of the store, a fake signer) sending to the host through a fake socket that carries
//! each command as JSON. Real git and a real state store in a temporary folder, fixed trusted
//! approvers (no keyring), and the fixed test time as every clock.

use std::sync::Arc;

use bongos_approvals_model::SignedApproval;
use bongos_project_repo_model::Author;
use chrono::Duration;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::LandingWait;
use crate::approval_tests::{
    approvals_elsewhere, commit, engine_request, handoff_copy, land_now, landing, until_event,
    waits_for_a_person, waits_for_approval,
};
use crate::host_boundary::RESTORE_NEEDS_A_WINDOW;
use crate::test_support::{
    add_task, bare_fixture_project, client_of, fake_approvers, keyboard, landed, main_commit,
    new_copy, person, request, start,
};
use crate::{
    ApprovalBasis, ApprovalVerifiers, ClientKind, HostBoundary, LandingResult, PeerIdentity,
    PersonClaim, ProjectRepo, RepoCommand, RepoError, RestoreSource,
};

fn verified_window() -> PeerIdentity {
    PeerIdentity::for_test(4242, ClientKind::Window, true)
}

/// A project whose host never signs, with signed approvals enforced and the test time as the
/// clock of every approval judgment.
fn host(root: &TempDir) -> ProjectRepo {
    let host = bare_fixture_project(root);
    host.set_approval_signer(None);
    host.set_clock(Arc::new(start));
    host
}

/// A window of another process on `host`'s project, verified by the host, enforcing too.
fn window(host: &ProjectRepo) -> ProjectRepo {
    let window = client_of(host, verified_window(), start());
    window
}

/// An agent's change adding one task: only a person's approval lands it.
fn agent_change(repo: &ProjectRepo, name: &str, slug: &str) -> (Author, String) {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    (agent, copy.change_id)
}

fn approve_command(change_id: &str, signed: Option<String>) -> RepoCommand {
    RepoCommand::Approve {
        change_id: change_id.to_string(),
        person: PersonClaim {
            name: person().name,
        },
        basis: ApprovalBasis::PersonApprove,
        signed,
    }
}

/// Clears the process's trusted approvers when dropped, so a test that registers them leaves
/// none behind, even when it fails.
struct ClearVerifiers;

impl Drop for ClearVerifiers {
    fn drop(&mut self) {
        ApprovalVerifiers::clear();
    }
}

#[test]
fn a_window_approval_signed_in_the_window_lands_through_the_host() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let (agent, change_id) = agent_change(&host, "amber-otter-0001", "alpha");
    let window = window(&host);

    let row = block_on(window.approve(&change_id, keyboard(), start())).unwrap();
    let line = row
        .signed
        .clone()
        .expect("the row carries the window's signed line");
    let signed = SignedApproval::from_line(&line).unwrap();
    assert_eq!(signed.statement.change_id, change_id);
    assert_eq!(signed.statement.approver, person().name);
    assert_eq!(host.approvals(&change_id).unwrap(), vec![row]);

    landed(land_now(&host, &change_id, &agent));
}

#[test]
fn an_approval_over_the_socket_without_a_signature_is_refused_and_lands_nothing() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let (agent, change_id) = agent_change(&host, "amber-otter-0001", "alpha");
    let before = main_commit(&host);

    let error = block_on(HostBoundary::new(host.clone()).accept_now(
        approve_command(&change_id, None),
        &verified_window(),
        start(),
    ))
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        RepoError::NeedsSignedApproval.to_string()
    );

    // The claim is kept, unsigned, and counts for nothing.
    let rows = host.approvals(&change_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].signed, None);
    let reason = waits_for_a_person(&host, &change_id, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: no signature",
            person().name
        )),
        "{reason}"
    );
    assert_eq!(main_commit(&host), before);
}

#[test]
fn a_valid_signed_line_for_another_change_is_refused() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let (_, first) = agent_change(&host, "amber-otter-0001", "alpha");
    let (agent, second) = agent_change(&host, "calm-heron-0002", "beta");
    let before = main_commit(&host);
    // A line the person really signed, for the first change.
    let line = block_on(window(&host).approve(&first, keyboard(), start()))
        .unwrap()
        .signed
        .expect("a signed line");

    let boundary = HostBoundary::new(host.clone());
    let send = |boundary: &HostBoundary| {
        block_on(boundary.accept_now(
            approve_command(&second, Some(line.clone())),
            &verified_window(),
            start(),
        ))
        .unwrap_err()
        .to_string()
    };
    assert_eq!(send(&boundary), RepoError::NeedsSignedApproval.to_string());
    // Only the unverified claim is kept: it does not carry the line.
    let rows = host.approvals(&second).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].signed, None);

    waits_for_a_person(&host, &second, engine_request("agent", &agent));
    assert_eq!(main_commit(&host), before);
}

#[test]
fn a_window_land_lands_after_the_window_signs_its_approval() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let author = person();
    let copy = new_copy(&host, "amber-otter-0001", &author);
    // Left uncommitted: the host commits it, and the window approves what it committed.
    add_task(&copy, "alpha", "a1");
    let window = window(&host);

    let result = block_on(window.land_as_person(
        &copy.change_id,
        request("land it", &author),
        keyboard(),
        start(),
    ))
    .unwrap();
    assert!(
        matches!(
            &result,
            LandingResult::Landed { .. } | LandingResult::NoVerdict { .. }
        ),
        "{result:?}"
    );
    landed(block_on(host.wait_for_landing(&copy.change_id)).unwrap());
    let rows = host.approvals(&copy.change_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].basis, ApprovalBasis::PersonLand);
    let signed = SignedApproval::from_line(rows[0].signed.as_deref().expect("signed")).unwrap();
    assert_eq!(signed.statement.change_id, copy.change_id);
}

#[test]
fn a_window_land_of_a_change_already_waiting_for_approval_in_the_host_approves_it() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let author = person();
    let copy = new_copy(&host, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let window = window(&host);
    let mut events = host.landing_events();
    // The engine was asked first (no person), so the host's landing waits for approval.
    let mut landing = landing(&host, &copy.change_id, engine_request("edit", &author));
    let result = block_on(async {
        until_event(
            &mut landing,
            &mut events,
            &copy.change_id,
            waits_for_approval,
        )
        .await;
        // The window's `project: land` meets the running landing: the host says it waits for
        // approval, and the window sends the person's signed approval of the own change.
        let again = window
            .land_as_person(
                &copy.change_id,
                request("again", &author),
                keyboard(),
                start(),
            )
            .await
            .unwrap();
        assert_eq!(
            again,
            LandingResult::NoVerdict {
                reason: LandingWait::LandingGoesOn
            }
        );
        landing.await.unwrap()
    });
    landed(result);
    let rows = host.approvals(&copy.change_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].basis, ApprovalBasis::PersonLand);
    assert!(rows[0].signed.is_some());
}

/// A host that answers every command it gets with one fixed waiting reason, and records them.
struct WaitingHost {
    reason: String,
    seen: Arc<parking_lot::Mutex<Vec<RepoCommand>>>,
}

impl crate::StateSink for WaitingHost {
    fn apply(&self, _ops: Vec<crate::StateOp>, _origin: Author) -> gpui::Task<anyhow::Result<()>> {
        gpui::Task::ready(Ok(()))
    }

    fn repo(&self, command: RepoCommand) -> gpui::Task<anyhow::Result<crate::RepoReply>> {
        let change_id = match &command {
            RepoCommand::Land { change_id, .. } => change_id.clone(),
            _ => String::new(),
        };
        self.seen.lock().push(command);
        gpui::Task::ready(Ok(crate::RepoReply::Waiting {
            change_id,
            reason: self.reason.clone(),
        }))
    }
}

#[test]
fn a_host_reply_that_is_not_an_approval_wait_is_relayed_and_never_approved() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let author = person();
    let copy = new_copy(&host, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let window = window(&host);
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    window.replace_sink(Arc::new(WaitingHost {
        reason: "some other text".to_string(),
        seen: seen.clone(),
    }));
    let result = block_on(window.land_as_person(
        &copy.change_id,
        request("again", &author),
        keyboard(),
        start(),
    ))
    .unwrap();
    assert_ne!(
        result,
        LandingResult::NoVerdict {
            reason: LandingWait::LandingGoesOn
        }
    );
    // Only the land went to the host: no statement was asked for and no approval sent.
    let seen = seen.lock();
    assert!(
        matches!(seen.as_slice(), [RepoCommand::Land { .. }]),
        "{seen:?}"
    );
    assert!(host.approvals(&copy.change_id).unwrap().is_empty());
    // The text decodes to a relayed wait, which prints as it came.
    let wait = LandingWait::relayed("some other text".to_string());
    assert!(matches!(wait, LandingWait::Relayed { .. }));
    assert_eq!(wait.to_string(), "some other text");
}

#[test]
fn the_typed_approval_wait_prints_the_text_the_verdict_wrote() {
    let verdict = bongos_project_repo_model::checks::ApprovalVerdict::NeedsPerson {
        reasons: vec!["a".to_string(), "b".to_string()],
    };
    let text = verdict.waiting_reason().unwrap();
    assert_eq!(text, "waiting for approval: a; b; run project: approve");
    let wait = LandingWait::Approval {
        pending: verdict.pending_reason().unwrap(),
    };
    assert_eq!(wait.to_string(), text);
    assert_eq!(LandingWait::relayed(text), wait);
}

// Under an authority that gives approvals elsewhere, a handoff's definitions change landed from
// a window that does not hold the writer lands: the host's landing of it waits for approval, the
// window's `land_handoff_as_person` meets it, and the host reads the change as a handoff's and
// takes the window's signed `PersonLand` approval, so the landing goes on.
#[test]
fn a_window_handoff_lands_through_the_host_while_approvals_are_deferred() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let author = person();
    let copy = handoff_copy(&host, "amber-otter-0001", &author);
    let window = window(&host);
    approvals_elsewhere(&host);
    approvals_elsewhere(&window);
    let before = main_commit(&host);
    let mut events = host.landing_events();
    let mut landing = landing(&host, &copy.change_id, engine_request("hand over", &author));
    let result = block_on(async {
        until_event(
            &mut landing,
            &mut events,
            &copy.change_id,
            waits_for_approval,
        )
        .await;
        let again = window
            .land_handoff_as_person(
                &copy.change_id,
                request("hand over", &author),
                keyboard(),
                start(),
            )
            .await
            .unwrap();
        assert_eq!(
            again,
            LandingResult::NoVerdict {
                reason: LandingWait::LandingGoesOn
            }
        );
        landing.await.unwrap()
    });
    landed(result);
    assert_ne!(main_commit(&host), before);
    let rows = host.approvals(&copy.change_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].basis, ApprovalBasis::PersonLand);
    assert!(rows[0].signed.is_some());
}

// Under an authority that gives approvals elsewhere, the host refuses the land approval of an
// ordinary change from a window, whatever the window believes: a window that still thinks
// approvals are here lands, the host's landing waits for approval, and the window's signed
// `PersonLand` approval is refused with the deferred message; a land approval or an approve
// sent straight to the host is refused too. No row is written and master stays.
#[test]
fn the_host_refuses_a_window_land_approval_of_an_ordinary_change_while_deferred() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let author = person();
    let copy = new_copy(&host, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    commit(&host, &copy, "add alpha");
    let window = window(&host);
    approvals_elsewhere(&host);
    let before = main_commit(&host);

    let error = block_on(window.land_as_person(
        &copy.change_id,
        request("land it", &author),
        keyboard(),
        start(),
    ))
    .unwrap_err();
    assert!(
        format!("{error:#}").contains(&crate::RepoError::ApprovalsDeferred.to_string()),
        "{error:#}"
    );
    assert!(host.approvals(&copy.change_id).unwrap().is_empty());

    for basis in [ApprovalBasis::PersonLand, ApprovalBasis::PersonApprove] {
        let error = block_on(HostBoundary::new(host.clone()).accept_now(
            RepoCommand::Approve {
                change_id: copy.change_id.clone(),
                person: PersonClaim {
                    name: author.name.clone(),
                },
                basis,
                signed: None,
            },
            &verified_window(),
            start(),
        ))
        .unwrap_err();
        assert!(
            format!("{error:#}").contains(&crate::RepoError::ApprovalsDeferred.to_string()),
            "{basis:?}: {error:#}"
        );
    }
    assert!(host.approvals(&copy.change_id).unwrap().is_empty());
    block_on(host.abandon_now(&copy.change_id, start())).unwrap();
    assert_eq!(main_commit(&host), before);
}

#[test]
fn a_signed_line_dated_too_far_from_the_host_clock_is_refused() {
    let root = TempDir::new().unwrap();
    let host = host(&root);
    let (agent, change_id) = agent_change(&host, "amber-otter-0001", "alpha");
    // The host's clock reads the test time; the window signs at the time it is given.
    let window = window(&host);
    for at in [
        start() + Duration::minutes(3),
        start() - Duration::minutes(11),
    ] {
        let error = block_on(window.approve(&change_id, keyboard(), at)).unwrap_err();
        assert_eq!(
            error.to_string(),
            RepoError::NeedsSignedApproval.to_string(),
            "signed at {at}"
        );
    }
    // Only the unverified claims are kept, and they count for nothing.
    let rows = host.approvals(&change_id).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.signed.is_none()));

    // A line signed a little before or after the host's clock is taken.
    for at in [
        start() - Duration::minutes(9),
        start() + Duration::minutes(1),
    ] {
        let row = block_on(window.approve(&change_id, keyboard(), at)).unwrap();
        assert!(row.signed.is_some(), "signed at {at}");
    }
    landed(land_now(&host, &change_id, &agent));
}

#[test]
fn a_host_with_no_signer_verifies_through_the_registered_trusted_approvers() {
    let _clear = ClearVerifiers;
    ApprovalVerifiers::clear();
    let root = TempDir::new().unwrap();
    let host = host(&root);
    host.use_process_verifiers();
    assert!(host.approval_signer().is_none());
    let (agent, change_id) = agent_change(&host, "amber-otter-0001", "alpha");
    let window = window(&host);

    // With no trusted approvers registered nothing verifies, so the approval is refused.
    let error = block_on(window.approve(&change_id, keyboard(), start())).unwrap_err();
    assert_eq!(
        error.to_string(),
        RepoError::NeedsSignedApproval.to_string()
    );

    // Registered, the same signed approval verifies, and the landing check counts it.
    ApprovalVerifiers::set(fake_approvers(|_| {}));
    let row = block_on(window.approve(&change_id, keyboard(), start())).unwrap();
    assert!(row.signed.is_some());
    landed(land_now(&host, &change_id, &agent));
}

#[test]
fn restoring_over_the_socket_still_needs_a_window_that_may_attest_a_person() {
    let root = TempDir::new().unwrap();
    let boundary = HostBoundary::new(host(&root));
    let claim = || PersonClaim {
        name: person().name,
    };
    let commands = || {
        [
            RepoCommand::Restore {
                source: RestoreSource::Newest,
                person: claim(),
            },
            RepoCommand::StopAtJobBoundary { person: claim() },
        ]
    };
    for peer in [
        PeerIdentity::for_test(4242, ClientKind::Cli, true),
        PeerIdentity::for_test(4242, ClientKind::Cli, false),
        PeerIdentity::for_test(4242, ClientKind::Window, false),
    ] {
        assert!(!peer.may_attest_person());
        for command in commands() {
            let error = block_on(boundary.accept_now(command, &peer, start())).unwrap_err();
            assert_eq!(error.to_string(), RESTORE_NEEDS_A_WINDOW);
        }
    }
    // A verified window passes the gate: here it only finds nothing to restore.
    let [restore, _] = commands();
    let error = block_on(boundary.accept_now(restore, &verified_window(), start())).unwrap_err();
    assert_ne!(error.to_string(), RESTORE_NEEDS_A_WINDOW);
}
