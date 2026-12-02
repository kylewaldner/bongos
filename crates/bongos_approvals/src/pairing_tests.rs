//! Approving by pairing between two machines: one whose key store cannot be reached and one that
//! holds the person's key, each an in-memory key store (never a keyring), with real git and a real
//! state store in temporary directories, and a fixed clock (never the wall clock) that every time
//! is derived from.

use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::anyhow;
use bongos_approvals_model::{
    ApprovalStatement, ApproverState, FixedApprovers, FixedKey, Method, PairingError, RowState,
    SignedApproval, UnverifiedReason, WeakerReason, pairing_code,
};
use bongos_project_repo::{
    ClientKind, HostBoundary, Identity, LandMode, LandRequest, LandingResult, NeedsSignature,
    PeerIdentity, PresignedRefused, ProjectRepo, RepoCommand, RepoReply, StateHandle, StateOp,
    StateSink, StateStore, peer_identity,
};
use bongos_project_repo_model::checks::{APPROVAL_CHECK, CheckOutcome};
use bongos_project_repo_model::{Author, ChangeMeta};
use chrono::{DateTime, Duration, Utc};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::keys::{ApprovalKeyStore as _, FakeKeyStore};
use crate::pairing::{AcceptError, ConfirmScreen, PairingRequest, confirm_request, read_request};
use crate::window::{ProcessKind, SharedKeyStore, process_signer};
use crate::window_tests::{keyboard, project_with};

/// The time every pairing test runs at.
const NOW_SECONDS: i64 = 1_772_452_800; // 2026-03-02T12:00:00Z

fn fixed_now() -> DateTime<Utc> {
    DateTime::from_timestamp(NOW_SECONDS, 0).expect("a valid time")
}

/// The machine without a usable key store: a project whose signer cannot reach its store, with
/// signed approvals enforced, and an open change of the person at the keyboard.
struct Requesting {
    repo: ProjectRepo,
    change_id: String,
    now: DateTime<Utc>,
}

fn requesting(root: &TempDir, policy: &str) -> Requesting {
    let now = fixed_now();
    let repo = project_with(root, policy);
    let store = Arc::new(FakeKeyStore::new());
    store.set_unavailable(true);
    let shared: SharedKeyStore = store;
    repo.set_approval_signer(process_signer(
        ProcessKind::Window,
        shared,
        &root.path().join("requesting-approvals"),
    ));
    repo.set_approval_integrity_enforced(true);
    let person = keyboard().author;
    let copy = block_on(repo.create_working_copy("plan", "work/", &person, now)).unwrap();
    std::fs::write(copy.path.join("definitions/plan.md"), "the plan\n").unwrap();
    block_on(
        repo.git()
            .commit_all(&copy.path, "edit", &Identity::default()),
    )
    .unwrap();
    Requesting {
        repo,
        change_id: copy.change_id,
        now,
    }
}

impl Requesting {
    /// The statement the approve action could not sign, from its [`NeedsSignature`].
    fn needs_signature(&self) -> ApprovalStatement {
        let error = block_on(self.repo.approve(&self.change_id, keyboard(), self.now)).unwrap_err();
        error
            .downcast_ref::<NeedsSignature>()
            .unwrap_or_else(|| panic!("{error:#}"))
            .statement
            .clone()
    }

    /// The pairing request of the approve action, made on `laptop`.
    fn request(&self) -> PairingRequest {
        PairingRequest::new(self.needs_signature(), "laptop").unwrap()
    }

    fn rows(&self) -> usize {
        self.repo.approvals(&self.change_id).unwrap().len()
    }

    fn check(&self) -> CheckOutcome {
        let request = LandRequest {
            meta: ChangeMeta::new("Write the plan", keyboard().author),
            mode: LandMode::CheckOnly,
        };
        match block_on(self.repo.land_now(&self.change_id, request, self.now)).unwrap() {
            LandingResult::Checked { checks, .. } => {
                checks
                    .into_iter()
                    .find(|result| result.check == APPROVAL_CHECK)
                    .expect("the approval check ran")
                    .outcome
            }
            other => panic!("{other:?}"),
        }
    }
}

/// The machine with the person's key.
struct KeyMachine {
    store: FakeKeyStore,
    root: TempDir,
}

impl KeyMachine {
    fn new() -> Self {
        Self {
            store: FakeKeyStore::new(),
            root: TempDir::new().unwrap(),
        }
    }

    /// `project: confirm pairing` with the pasted `line`, answered yes.
    fn confirm(&self, line: &str) -> String {
        let request = read_request(line).unwrap();
        block_on(confirm_request(
            &self.store,
            &self.root.path().join("approvals"),
            request,
        ))
        .unwrap()
    }

    /// The trusted approvers of the requesting machine: this machine's key of `approver`.
    fn trusted(&self, approver: &str) -> FixedApprovers {
        let key = block_on(self.store.load(approver)).unwrap().expect("a key");
        FixedApprovers::new(vec![FixedKey::trusted(
            approver.to_string(),
            key.public_key().to_vec(),
        )])
    }
}

#[test]
fn a_full_pairing_lands_with_weaker_verification() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let person = keyboard().author.name;

    let request = side.request();
    assert!(request.line().starts_with("bap1."));
    assert_eq!(
        request.statement().method,
        Method::Paired {
            requested_on: "laptop".to_string()
        }
    );
    // The key machine had no key: confirming makes it.
    assert_eq!(keys.store.created(), 0);
    let response = keys.confirm(request.line());
    assert_eq!(keys.store.created(), 1);
    let trusted = keys.trusted(&person);
    side.repo
        .set_approval_verifiers(Arc::new(keys.trusted(&person)));

    // Nothing is written until the signed approval is sent.
    let signed = request.accept(&format!(" {response}\n"), &trusted).unwrap();
    assert_eq!(side.rows(), 0);

    // A send that fails writes nothing, and the same response is taken again on retry.
    // (A clone of the context holds no attestation, so the send is refused.)
    let at_keyboard = keyboard();
    let without_a_person = at_keyboard.clone();
    assert!(
        block_on(
            side.repo
                .approve_presigned(&side.change_id, without_a_person, signed, side.now)
        )
        .is_err()
    );
    assert_eq!(side.rows(), 0);
    let signed = request.accept(&response, &trusted).unwrap();
    let row = block_on(side.repo.approve_presigned(
        &side.change_id,
        at_keyboard,
        signed.clone(),
        side.now,
    ))
    .unwrap();
    assert_eq!(row.signed.as_deref(), Some(signed.to_line().as_str()));

    // A second pairing of the same change adds its own row; either counts.
    let again = side.request();
    let second = again.accept(&keys.confirm(again.line()), &trusted).unwrap();
    block_on(
        side.repo
            .approve_presigned(&side.change_id, keyboard(), second, side.now),
    )
    .unwrap();
    assert_eq!(side.rows(), 2);
    assert_eq!(keys.store.created(), 1);

    let change = side.repo.change(&side.change_id).unwrap().unwrap();
    let states = block_on(side.repo.approver_states(&change, side.now))
        .unwrap()
        .unwrap();
    assert_eq!(states.len(), 2);
    for state in states {
        assert!(
            matches!(
                state,
                ApproverState::Row(RowState::Weaker {
                    reason: WeakerReason::Paired,
                    ..
                })
            ),
            "{state:?}"
        );
    }
    assert_eq!(side.check(), CheckOutcome::Pass);
    let land = LandRequest {
        meta: ChangeMeta::new("Write the plan", keyboard().author),
        mode: LandMode::Land,
    };
    let result = block_on(side.repo.land_now(&side.change_id, land, side.now)).unwrap();
    assert!(matches!(result, LandingResult::Landed { .. }), "{result:?}");
}

#[test]
fn both_machines_show_the_same_pairing_code() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let request = side.request();
    let code = request.code();
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|ch| ch.is_ascii_digit()));
    assert_eq!(code, pairing_code(&request.statement().signing_bytes()));

    let on_key_machine = read_request(request.line()).unwrap();
    assert_eq!(&on_key_machine, request.statement());
    assert_eq!(ConfirmScreen::new(&on_key_machine, None).code, code);
}

#[test]
fn a_response_to_another_request_is_refused() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let person = keyboard().author.name;

    let mine = side.request();
    let theirs = PairingRequest::new(side.needs_signature(), "desktop").unwrap();
    assert_ne!(mine.line(), theirs.line());
    let response = keys.confirm(theirs.line());
    let trusted = keys.trusted(&person);
    assert_eq!(
        mine.accept(&response, &trusted),
        Err(AcceptError::OtherRequest)
    );
    // A response signed with a key the requesting machine does not trust is refused too.
    let stranger = KeyMachine::new();
    let unknown = stranger.confirm(mine.line());
    assert_eq!(
        mine.accept(&unknown, &trusted),
        Err(AcceptError::Unverified(UnverifiedReason::UnknownKey.text()))
    );
    // And so is a line that is not a response.
    assert_eq!(
        mine.accept(mine.line(), &trusted),
        Err(AcceptError::Malformed(PairingError::BadPrefix))
    );
    assert_eq!(
        mine.accept(&response.replacen("bar1.", "ba1.", 1), &trusted),
        Err(AcceptError::Malformed(PairingError::BadPrefix))
    );
    assert_eq!(side.rows(), 0);
    assert!(theirs.accept(&response, &trusted).is_ok());
}

#[test]
fn a_paired_approval_waits_when_the_policy_refuses_weaker_ones() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "[approval]\nweaker = \"refuse\"\n");
    let keys = KeyMachine::new();
    let person = keyboard().author.name;

    let request = side.request();
    let response = keys.confirm(request.line());
    let trusted = keys.trusted(&person);
    side.repo
        .set_approval_verifiers(Arc::new(keys.trusted(&person)));
    let signed = request.accept(&response, &trusted).unwrap();
    block_on(
        side.repo
            .approve_presigned(&side.change_id, keyboard(), signed, side.now),
    )
    .unwrap();
    assert_eq!(side.rows(), 1);

    let outcome = side.check();
    let CheckOutcome::NoVerdict { reason, .. } = &outcome else {
        panic!("the change should wait, not {outcome:?}");
    };
    assert_eq!(
        reason,
        &format!(
            "waiting for approval: the approval by {person} has weaker verification \
             (confirmed by pairing from another machine), which the project's policy refuses; \
             no person approved this version of the change; run project: approve"
        )
    );
}

#[test]
fn a_cancelled_pairing_leaves_no_row() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();

    // The person declines on the key machine, or never pastes the response back.
    let declined = side.request();
    drop(read_request(declined.line()).unwrap());
    let unanswered = side.request();
    let _response = keys.confirm(unanswered.line());
    drop(unanswered);

    assert_eq!(side.rows(), 0);
    assert!(!root.path().join("requesting-approvals").exists());
    // The next approve starts afresh: still a statement to sign, nothing kept.
    assert_eq!(side.needs_signature().change_id, side.change_id);
    assert_eq!(side.rows(), 0);
}

#[test]
fn the_confirm_screen_shows_the_change_id_and_the_code() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let request = side.request();
    let statement = read_request(request.line()).unwrap();

    let screen = ConfirmScreen::new(&statement, Some("plan".to_string()));
    let lines = screen.lines();
    assert_eq!(
        lines,
        vec![
            "Project: project-1".to_string(),
            format!("Change: {}", side.change_id),
            "Subject: plan".to_string(),
            format!("Approver: {}", keyboard().author.name),
            "Requested on: laptop".to_string(),
            format!("Code: {}", request.code()),
        ]
    );
    let question = screen.question();
    assert!(question.contains(&side.change_id), "{question}");
    assert!(question.contains(request.code()), "{question}");

    // A change this machine does not know shows no subject.
    let unknown = ConfirmScreen::new(&statement, None);
    assert!(
        !unknown
            .lines()
            .iter()
            .any(|line| line.starts_with("Subject"))
    );
    assert_eq!(unknown.code, request.code());
}

/// The host end of a window's socket in this process, at the fixed clock, whose first
/// `failures` commands are lost in transit (as a dropped connection loses them) before reaching
/// the host.
struct FlakyHost {
    host: ProjectRepo,
    peer: PeerIdentity,
    now: DateTime<Utc>,
    failures: AtomicUsize,
}

impl StateSink for FlakyHost {
    fn apply(&self, _ops: Vec<StateOp>, _origin: Author) -> gpui::Task<anyhow::Result<()>> {
        gpui::Task::ready(Err(anyhow!("the pairing tests write no state ops")))
    }

    fn repo(&self, command: RepoCommand) -> gpui::Task<anyhow::Result<RepoReply>> {
        let lost = self
            .failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if lost {
            return gpui::Task::ready(Err(anyhow!("the connection to the host was reset")));
        }
        let boundary = HostBoundary::new(self.host.clone());
        let reply = std::thread::scope(|scope| {
            scope
                .spawn(|| block_on(boundary.accept_now(command, &self.peer, self.now)))
                .join()
                .expect("the host thread")
        });
        gpui::Task::ready(reply)
    }
}

/// A window of another process on `host`'s project (it holds no writer), whose first `failures`
/// commands to the host are lost, verifying against `trusted`.
fn window_of(host: &ProjectRepo, failures: usize, trusted: FixedApprovers) -> ProjectRepo {
    let (stream, _other_end) = UnixStream::pair().unwrap();
    let peer = peer_identity(&stream, ClientKind::Window).unwrap();
    assert!(peer.may_attest_person(), "{peer:?}");
    let reader = StateStore::open_reader(host.location()).unwrap();
    let window = ProjectRepo::new(host.location().clone(), host.git().clone())
        .with_state(StateHandle::Reader(Arc::new(reader)));
    window.replace_sink(Arc::new(FlakyHost {
        host: host.clone(),
        peer,
        now: fixed_now(),
        failures: AtomicUsize::new(failures),
    }));
    window.set_approval_verifiers(Arc::new(trusted));
    window.set_approval_integrity_enforced(true);
    window
}

#[test]
fn a_send_lost_in_transit_is_sent_again_with_the_same_response() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let person = keyboard().author.name;

    let request = side.request();
    let response = keys.confirm(request.line());
    let trusted = keys.trusted(&person);
    side.repo
        .set_approval_verifiers(Arc::new(keys.trusted(&person)));
    let window = window_of(&side.repo, 1, keys.trusted(&person));

    let signed = request.accept(&response, &trusted).unwrap();
    let error = block_on(window.approve_presigned(&side.change_id, keyboard(), signed, side.now))
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("the connection to the host was reset"),
        "{error:#}"
    );
    assert!(error.downcast_ref::<PresignedRefused>().is_none());
    assert_eq!(side.rows(), 0);

    // The same response, taken again, is sent and written by the host.
    let signed = request.accept(&response, &trusted).unwrap();
    let row =
        block_on(window.approve_presigned(&side.change_id, keyboard(), signed.clone(), side.now))
            .unwrap();
    assert_eq!(row.signed.as_deref(), Some(signed.to_line().as_str()));
    assert_eq!(side.rows(), 1);
    assert_eq!(side.check(), CheckOutcome::Pass);
}

#[test]
fn an_expired_pairing_is_refused_and_a_renewed_request_is_taken() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let person = keyboard().author.name;
    let trusted = keys.trusted_after_confirming(&side);
    side.repo.set_approval_verifiers(Arc::new(trusted.clone()));

    // The response comes back eleven minutes after the request was made.
    let request = side.request();
    let signed = request
        .accept(&keys.confirm(request.line()), &trusted)
        .unwrap();
    let later = side.now + Duration::minutes(11);
    let error = block_on(
        side.repo
            .approve_presigned(&side.change_id, keyboard(), signed, later),
    )
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<PresignedRefused>(),
        Some(&PresignedRefused::Expired { at: side.now })
    );
    assert_eq!(side.rows(), 0);

    // Through the host the window refuses it too, before sending anything.
    let window = window_of(&side.repo, 0, keys.trusted(&person));
    let signed = request
        .accept(&keys.confirm(request.line()), &trusted)
        .unwrap();
    let error =
        block_on(window.approve_presigned(&side.change_id, keyboard(), signed, later)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<PresignedRefused>(),
        Some(&PresignedRefused::Expired { at: side.now })
    );
    assert_eq!(side.rows(), 0);

    // A renewed request has a new date and code, and its response is taken.
    let renewed = request.renewed(later).unwrap();
    assert_eq!(renewed.statement().at, later);
    assert_ne!(renewed.code(), request.code());
    assert_ne!(renewed.line(), request.line());
    assert_eq!(renewed.statement().method, request.statement().method);
    let signed = renewed
        .accept(&keys.confirm(renewed.line()), &trusted)
        .unwrap();
    block_on(
        side.repo
            .approve_presigned(&side.change_id, keyboard(), signed, later),
    )
    .unwrap();
    assert_eq!(side.rows(), 1);
}

#[test]
fn an_untrusted_or_forged_signed_approval_writes_no_row() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let trusted = keys.trusted_after_confirming(&side);
    side.repo.set_approval_verifiers(Arc::new(trusted));

    // Signed by a key the requesting machine does not trust, bypassing the response check.
    let request = side.request();
    let stranger = KeyMachine::new();
    let untrusted = signed_of(&stranger.confirm(request.line()));
    let error =
        block_on(
            side.repo
                .approve_presigned(&side.change_id, keyboard(), untrusted, side.now),
        )
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<PresignedRefused>(),
        Some(&PresignedRefused::Unverified(
            UnverifiedReason::UnknownKey.text()
        ))
    );

    // Signed by the trusted key, then altered: the signature no longer covers it.
    let mut forged = signed_of(&keys.confirm(request.line()));
    forged.statement.method = Method::Keyring;
    let error =
        block_on(
            side.repo
                .approve_presigned(&side.change_id, keyboard(), forged, side.now),
        )
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<PresignedRefused>(),
            Some(PresignedRefused::Unverified(_))
        ),
        "{error:#}"
    );

    // Signed by the trusted key for another approver.
    let mut other = request.statement().clone();
    other.approver = "someone else".to_string();
    let theirs = PairingRequest::new(other, "laptop").unwrap();
    let error = block_on(side.repo.approve_presigned(
        &side.change_id,
        keyboard(),
        signed_of(&keys.confirm(theirs.line())),
        side.now,
    ))
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<PresignedRefused>(),
        Some(&PresignedRefused::OtherApprover {
            signed: "someone else".to_string(),
            name: keyboard().author.name,
        })
    );
    assert_eq!(side.rows(), 0);
}

/// The signed approval a pairing response line carries, read without checking it.
fn signed_of(response: &str) -> SignedApproval {
    let rest = response.strip_prefix("bar1.").expect("a response line");
    SignedApproval::from_line(&format!("ba1.{rest}")).unwrap()
}

impl KeyMachine {
    /// The trusted approvers of `side`'s person, once this machine made the person's key by
    /// confirming a request of `side`.
    fn trusted_after_confirming(&self, side: &Requesting) -> FixedApprovers {
        let request = side.request();
        self.confirm(request.line());
        self.trusted(&keyboard().author.name)
    }
}

#[test]
fn confirming_on_a_machine_with_no_root_enrolls_its_key_as_the_root() {
    let root = TempDir::new().unwrap();
    let side = requesting(&root, "");
    let keys = KeyMachine::new();
    let approvals = keys.root.path().join("approvals");
    assert!(!crate::approvers::root_pin_path(&approvals).exists());

    let request = side.request();
    keys.confirm(request.line());

    assert!(crate::approvers::root_pin_path(&approvals).exists());
    let entries = std::fs::read_to_string(crate::approvers::approvers_path(&approvals)).unwrap();
    let key = block_on(keys.store.load(&keyboard().author.name))
        .unwrap()
        .expect("a key");
    assert!(entries.contains(key.key_id()), "{entries}");
}
