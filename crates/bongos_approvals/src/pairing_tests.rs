//! Approving by pairing between two machines: one whose key store cannot be reached and one that
//! holds the person's key, each an in-memory key store (never a keyring), with real git and a real
//! state store in temporary directories, and one clock read per test that every time is derived
//! from.

use std::sync::Arc;

use bongos_approvals_model::{
    ApprovalStatement, ApproverState, FixedApprovers, FixedKey, Method, RowState, WeakerReason,
    pairing_code,
};
use bongos_project_repo::{
    Identity, LandMode, LandRequest, LandingResult, NeedsSignature, ProjectRepo,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::checks::{APPROVAL_CHECK, CheckOutcome};
use chrono::{DateTime, Utc};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::keys::{ApprovalKeyStore as _, FakeKeyStore};
use crate::pairing::{AcceptError, ConfirmScreen, PairingRequest, confirm_request, read_request};
use crate::window::{ProcessKind, SharedKeyStore, process_signer};
use crate::window_tests::{clock, keyboard, project_with};

/// The machine without a usable key store: a project whose signer cannot reach its store, with
/// signed approvals enforced, and an open change of the person at the keyboard.
struct Requesting {
    repo: ProjectRepo,
    change_id: String,
    now: DateTime<Utc>,
}

fn requesting(root: &TempDir, policy: &str) -> Requesting {
    let now = clock();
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
    assert!(matches!(
        mine.accept(&unknown, &trusted),
        Err(AcceptError::Unverified(_))
    ));
    // And so is a line that is not a response.
    assert!(matches!(
        mine.accept(mine.line(), &trusted),
        Err(AcceptError::Malformed(_))
    ));
    assert!(
        mine.accept(&response.replacen("bar1.", "ba1.", 1), &trusted)
            .is_err()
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
    assert_ne!(outcome, CheckOutcome::Pass);
    let shown = format!("{outcome:?}");
    assert!(
        shown.contains("weaker verification (confirmed by pairing from another machine)")
            && shown.contains("which the project's policy refuses"),
        "{shown}"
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
