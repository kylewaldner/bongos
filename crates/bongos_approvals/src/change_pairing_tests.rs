//! Pairing for protected changes: the request and response lines, the window's confirm screen,
//! and the terminal fallback through a fake terminal, with in-memory key stores (never a keyring)
//! and a fixed time (never the wall clock).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bongos_approvals_model::{
    ApprovalStatement, Basis, FixedApprovers, FixedKey, Method, ProofMethod, ProofVerb,
    ProtectedChangeStatement, SignedProtectedChange, before_files_digest, content_digest,
    sign_protected_change_with,
};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;

use crate::TerminalPairing;
use crate::change_pairing::{
    AnyPairingRequest, CONFIRM_HINT, ChangeConfirmError, ChangeConfirmScreen, ChangePairingError,
    ChangePairingRequest, ChangePairingResponse, FileChange, MAX_ATTEMPTS, PairingTerminal,
    PlanEntries, PlanFile, confirm_change_request, read_any_request, signing_key_id,
};
use crate::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use crate::pairing::{ConfirmScreen, PairingRequest};
use crate::person_command::{PairingError, PairingFallback as _};

const PERSON: &str = "alice";

fn fixed_now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_772_452_800, 0).expect("a valid time")
}

fn files() -> PlanEntries {
    PlanEntries::Files(vec![
        PlanFile {
            target: "repo".into(),
            path: ".github/workflows/bongos.yml".into(),
            content_digest: content_digest(b"workflow"),
            change: FileChange::New,
        },
        PlanFile {
            target: "repo".into(),
            path: "definitions/my project.toml".into(),
            content_digest: content_digest(b"project"),
            change: FileChange::Changed,
        },
    ])
}

fn statement_of(entries: &PlanEntries, nonce: &str) -> ProtectedChangeStatement {
    ProtectedChangeStatement {
        project_id: "project-1".into(),
        verb: ProofVerb::Enable,
        definitions_commit: "c0ffee".into(),
        plan_digest: entries.digest(),
        before_digest: before_files_digest(&[(".github/workflows/bongos.yml", None)]),
        handoff: match entries {
            PlanEntries::Handoff { next_handoff, .. } => Some(*next_handoff),
            _ => None,
        },
        nonce: nonce.into(),
        method: ProofMethod::Paired,
    }
}

fn request(nonce: &str) -> ChangePairingRequest {
    ChangePairingRequest::new(statement_of(&files(), nonce), files()).unwrap()
}

/// The machine with the person's key.
struct KeyMachine {
    store: FakeKeyStore,
    key: KeyPair,
}

impl KeyMachine {
    fn new() -> Self {
        let store = FakeKeyStore::new();
        let key = block_on(store.create(PERSON)).unwrap();
        Self { store, key }
    }

    /// `project: confirm pairing` with the pasted `line`, answered yes.
    fn confirm(&self, line: &str) -> String {
        let AnyPairingRequest::Change(request) = read_any_request(line).unwrap() else {
            panic!("a protected change's request");
        };
        block_on(confirm_change_request(
            &self.store,
            PERSON,
            &request,
            self.key.key_id(),
        ))
        .unwrap()
    }

    fn trusted(&self) -> Arc<FixedApprovers> {
        Arc::new(FixedApprovers::new(vec![FixedKey::trusted(
            PERSON,
            self.key.public_key().to_vec(),
        )]))
    }
}

/// A terminal whose person types `input`, one line each, and which keeps what it printed.
struct FakeTerminal {
    interactive: bool,
    input: Mutex<VecDeque<String>>,
    printed: Mutex<Vec<String>>,
    reads: Mutex<usize>,
}

impl FakeTerminal {
    fn new(interactive: bool, input: &[String]) -> Arc<Self> {
        Arc::new(Self {
            interactive,
            input: Mutex::new(input.iter().cloned().collect()),
            printed: Mutex::new(Vec::new()),
            reads: Mutex::new(0),
        })
    }

    fn printed(&self) -> Vec<String> {
        self.printed.lock().unwrap().clone()
    }

    fn refusals(&self) -> usize {
        self.printed()
            .iter()
            .filter(|line| line.starts_with("Refused"))
            .count()
    }

    fn reads(&self) -> usize {
        *self.reads.lock().unwrap()
    }
}

impl PairingTerminal for FakeTerminal {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn print(&self, line: &str) {
        self.printed.lock().unwrap().push(line.to_string());
    }

    fn read_line(&self) -> BoxFuture<'static, Option<String>> {
        *self.reads.lock().unwrap() += 1;
        let line = self.input.lock().unwrap().pop_front();
        futures::future::ready(line).boxed()
    }
}

fn pair_with(
    keys: &KeyMachine,
    terminal: &Arc<FakeTerminal>,
    statement: &ProtectedChangeStatement,
) -> Result<SignedProtectedChange, PairingError> {
    let pairing = TerminalPairing::new(terminal.clone(), files(), keys.trusted(), fixed_now());
    block_on(pairing.pair(statement))
}

#[test]
fn a_change_request_round_trips() {
    let request = request("nonce-1");
    let line = request.line();
    assert!(line.starts_with("bongos-pair-change/1."), "{line}");
    assert!(line.ends_with(request.code()), "{line}");
    assert_eq!(request.code().len(), 6);
    assert!(request.code().chars().all(|ch| ch.is_ascii_digit()));
    assert_eq!(
        ChangePairingRequest::parse(&format!(" {line}\n")),
        Ok(request)
    );
    for entries in [
        PlanEntries::Switch {
            key: "hosted runners".into(),
            on: true,
        },
        PlanEntries::Handoff {
            direction: "push".into(),
            next_handoff: 3,
            remote: "origin".into(),
        },
        PlanEntries::Files(Vec::new()),
    ] {
        let request =
            ChangePairingRequest::new(statement_of(&entries, "nonce-2"), entries).unwrap();
        assert_eq!(ChangePairingRequest::parse(&request.line()), Ok(request));
    }

    // A response round-trips too.
    let keys = KeyMachine::new();
    let response = keys.confirm(&line);
    let parsed = ChangePairingResponse::parse(&response).unwrap();
    assert_eq!(parsed.key_id, keys.key.key_id());
    assert_eq!(parsed.line(), response);

    // A cut-off or altered request is refused, never a panic.
    for cut in 0..line.len() {
        assert!(ChangePairingRequest::parse(&line[..cut]).is_err(), "{cut}");
    }
    assert!(ChangePairingRequest::parse(&line.replacen("/1.", "/2.", 1)).is_err());
    let keyring = ProtectedChangeStatement {
        method: ProofMethod::Keyring,
        ..statement_of(&files(), "nonce-1")
    };
    let mut parts: Vec<String> = line.split('.').map(str::to_string).collect();
    parts[1] = base64_of(&keyring.signing_bytes());
    parts[3] = bongos_approvals_model::pairing_code(&keyring.signing_bytes());
    assert_eq!(
        ChangePairingRequest::parse(&parts.join(".")),
        Err(ChangePairingError::NotPaired)
    );
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[test]
fn the_change_confirm_screen_lists_the_plan_and_the_key_id() {
    let request = request("nonce-1");
    let key_id = "0123456789abcdef";
    let listed = vec![key_id.to_string()];
    let screen = ChangeConfirmScreen::new(&request, key_id, Some(&listed)).unwrap();
    assert_eq!(
        screen.lines(),
        vec![
            "Change: enable".to_string(),
            "Project: project-1".to_string(),
            "New file: .github/workflows/bongos.yml in repo".to_string(),
            "Changed file: definitions/my project.toml in repo".to_string(),
            format!("Code: {}", request.code()),
            format!("Signing key: {key_id}"),
            "The key is in this project's [approval] paired_key_ids".to_string(),
        ]
    );
    let question = screen.question();
    assert!(question.contains(request.code()), "{question}");
    assert!(
        question.ends_with("Sign this protected change if the other machine shows the same code?")
    );

    // A key the project does not list says a person must add it first.
    let unlisted = ChangeConfirmScreen::new(&request, key_id, Some(&[])).unwrap();
    let last = unlisted.lines().pop().unwrap();
    assert!(
        last.contains("must add it to [approval] paired_key_ids in a window first"),
        "{last}"
    );
    let unknown = ChangeConfirmScreen::new(&request, key_id, None).unwrap();
    assert_eq!(unknown.key_listed, None);

    // A switch and a handoff show their key and value, and the direction and N+1.
    let switch = PlanEntries::Switch {
        key: "hosted".into(),
        on: false,
    };
    let handoff = PlanEntries::Handoff {
        direction: "pull".into(),
        next_handoff: 4,
        remote: "origin".into(),
    };
    for (entries, line) in [
        (switch, "Switch: hosted = off"),
        (handoff, "Handoff: pull with origin, making handoff 4 (N+1)"),
    ] {
        let request =
            ChangePairingRequest::new(statement_of(&entries, "nonce-1"), entries).unwrap();
        let screen = ChangeConfirmScreen::new(&request, key_id, None).unwrap();
        assert_eq!(screen.plan, vec![line.to_string()]);
    }
}

#[test]
fn entries_that_do_not_hash_to_the_digest_refuse() {
    let keys = KeyMachine::new();
    let ours = request("nonce-1");
    let other_entries = PlanEntries::Switch {
        key: "hosted".into(),
        on: true,
    };
    let other =
        ChangePairingRequest::new(statement_of(&other_entries, "nonce-1"), other_entries).unwrap();
    // Our statement with another plan's entries: the line reads, but is never shown or signed.
    let mut parts: Vec<String> = ours.line().split('.').map(str::to_string).collect();
    parts[2] = other.line().split('.').nth(2).unwrap().to_string();
    let swapped = ChangePairingRequest::parse(&parts.join(".")).unwrap();
    assert_eq!(
        ChangeConfirmScreen::new(&swapped, keys.key.key_id(), None),
        Err(ChangePairingError::PlanDiffers)
    );
    assert_eq!(
        block_on(confirm_change_request(
            &keys.store,
            PERSON,
            &swapped,
            keys.key.key_id()
        )),
        Err(ChangeConfirmError::Request(ChangePairingError::PlanDiffers))
    );
    // Nor is such a request made.
    assert_eq!(
        ChangePairingRequest::new(
            statement_of(&files(), "nonce-1"),
            PlanEntries::Files(Vec::new())
        ),
        Err(ChangePairingError::PlanDiffers)
    );
    // A handoff whose number is not the statement's refuses too.
    let handoff = PlanEntries::Handoff {
        direction: "push".into(),
        next_handoff: 2,
        remote: "origin".into(),
    };
    let mut statement = statement_of(&handoff, "nonce-1");
    statement.handoff = Some(3);
    assert_eq!(
        ChangePairingRequest::new(statement, handoff),
        Err(ChangePairingError::HandoffDiffers)
    );
}

#[test]
fn a_wrong_pasted_response_refuses() {
    let keys = KeyMachine::new();
    let request = request("nonce-1");
    let good = keys.confirm(&request.line());
    let wrong = vec![
        "not a response".to_string(),
        good[..good.len() - 5].to_string(),
        request.line(),
    ];
    assert_eq!(wrong.len(), MAX_ATTEMPTS);
    let terminal = FakeTerminal::new(true, &wrong);
    let result = pair_with(&keys, &terminal, request.statement());
    assert!(matches!(result, Err(PairingError::Failed(_))), "{result:?}");
    assert_eq!(terminal.refusals(), MAX_ATTEMPTS);
    assert_eq!(terminal.reads(), MAX_ATTEMPTS);

    // A response by a key the requesting side does not trust is refused as well.
    let stranger = KeyMachine::new();
    assert_eq!(
        request.accept(
            &stranger.confirm(&request.line()),
            &*keys.trusted(),
            fixed_now()
        ),
        Err(ChangePairingError::UnknownKey(
            stranger.key.key_id().to_string()
        ))
    );
    // And a signature altered in transit.
    let mut response = ChangePairingResponse::parse(&good).unwrap();
    response.signature[0] ^= 1;
    assert_eq!(
        request.accept(&response.line(), &*keys.trusted(), fixed_now()),
        Err(ChangePairingError::OtherStatement)
    );
}

#[test]
fn a_cut_off_paste_is_asked_again_and_a_good_one_is_then_taken() {
    let keys = KeyMachine::new();
    let request = request("nonce-1");
    let good = keys.confirm(&request.line());
    let terminal = FakeTerminal::new(true, &[good[..20].to_string(), format!("  {good}\n")]);
    let signed = pair_with(&keys, &terminal, request.statement()).unwrap();
    assert_eq!(&signed.statement, request.statement());
    assert_eq!(signed.key_id, keys.key.key_id());
    assert_eq!(terminal.refusals(), 1);
    let printed = terminal.printed();
    assert!(
        printed
            .iter()
            .any(|line| line.ends_with("Paste the response line again."))
    );
    assert!(printed.iter().any(|line| line.contains(&request.line())));
    assert!(printed.iter().any(|line| line.contains(CONFIRM_HINT)));
    assert!(
        printed
            .iter()
            .any(|line| line == &format!("Code: {}", request.code()))
    );
    // The fallback prints no proof mode; that is the command's line.
    assert!(!printed.iter().any(|line| line.starts_with("proof:")));
    // Input closed before a good response: refused.
    let closed = FakeTerminal::new(true, &[]);
    assert_eq!(
        pair_with(&keys, &closed, request.statement()),
        Err(PairingError::Failed("no response was pasted".into()))
    );
    // Confirming made no key and pairing changed no key.
    assert_eq!(keys.store.created(), 1);
    assert_eq!(keys.store.len(), 1);
}

#[test]
fn a_response_signed_by_another_statement_refuses() {
    let keys = KeyMachine::new();
    let ours = request("nonce-1");
    let theirs = request("nonce-2");
    let response = keys.confirm(&theirs.line());
    assert_eq!(
        ours.accept(&response, &*keys.trusted(), fixed_now()),
        Err(ChangePairingError::OtherStatement)
    );
    let terminal = FakeTerminal::new(true, std::slice::from_ref(&response));
    assert!(matches!(
        pair_with(&keys, &terminal, ours.statement()),
        Err(PairingError::Failed(_))
    ));
    assert!(
        terminal
            .printed()
            .iter()
            .any(|line| line.contains("not a signature over this request's statement"))
    );
    // A response signed directly over another statement, whatever key it names, is refused too.
    let other = sign_protected_change_with(
        keys.key.pkcs8(),
        ProtectedChangeStatement {
            project_id: "project-2".into(),
            ..ours.statement().clone()
        },
    )
    .unwrap();
    let line = ChangePairingResponse {
        key_id: other.key_id,
        signature: other.signature,
    }
    .line();
    assert_eq!(
        ours.accept(&line, &*keys.trusted(), fixed_now()),
        Err(ChangePairingError::OtherStatement)
    );
}

#[test]
fn two_requests_carry_their_own_statements_and_a_response_fits_only_its_own() {
    let keys = KeyMachine::new();
    let first = statement_of(&files(), "nonce-1");
    let second = statement_of(&files(), "nonce-2");
    let first_terminal = FakeTerminal::new(true, &[]);
    let second_terminal = FakeTerminal::new(true, &[]);
    let line_of = |terminal: &FakeTerminal| {
        terminal.printed()[0]
            .strip_prefix("Pairing request: ")
            .unwrap()
            .to_string()
    };
    // Both pairings print their requests; their lines differ and carry their own statements.
    assert!(pair_with(&keys, &first_terminal, &first).is_err());
    assert!(pair_with(&keys, &second_terminal, &second).is_err());
    let (first_line, second_line) = (line_of(&first_terminal), line_of(&second_terminal));
    assert_ne!(first_line, second_line);
    assert_eq!(
        ChangePairingRequest::parse(&first_line)
            .unwrap()
            .statement(),
        &first
    );
    assert_eq!(
        ChangePairingRequest::parse(&second_line)
            .unwrap()
            .statement(),
        &second
    );

    let first_response = keys.confirm(&first_line);
    let second_response = keys.confirm(&second_line);
    // Each response, pasted into the other pairing, is refused; into its own it is taken.
    let crossed = FakeTerminal::new(true, &[second_response.clone(), first_response.clone()]);
    let signed = pair_with(&keys, &crossed, &first).unwrap();
    assert_eq!(signed.statement, first);
    assert_eq!(crossed.refusals(), 1);
    let crossed = FakeTerminal::new(true, &[first_response, second_response]);
    let signed = pair_with(&keys, &crossed, &second).unwrap();
    assert_eq!(signed.statement, second);
    assert_eq!(crossed.refusals(), 1);
}

#[test]
fn an_approval_request_still_opens_the_approval_confirm_screen() {
    let statement = ApprovalStatement {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author".into(),
        amend_patch_id: "amend".into(),
        commit: "c0ffee".into(),
        base: None,
        adopted: Vec::new(),
        basis: Basis::Land,
        approver: PERSON.into(),
        key_id: String::new(),
        method: Method::Keyring,
        at: fixed_now(),
    };
    let approval = PairingRequest::new(statement, "laptop").unwrap();
    let AnyPairingRequest::Approval(read) = read_any_request(approval.line()).unwrap() else {
        panic!("an approval's request");
    };
    assert_eq!(&read, approval.statement());
    assert_eq!(ConfirmScreen::new(&read, None).code, approval.code());

    // A protected change's line opens the change's screen; a bad line of either kind refuses.
    let change = request("nonce-1");
    assert_eq!(
        read_any_request(&change.line()),
        Ok(AnyPairingRequest::Change(change))
    );
    assert!(read_any_request("bongos-pair-change/1.cut").is_err());
    assert!(read_any_request("bap1.cut").is_err());
}

#[test]
fn no_terminal_refuses() {
    let keys = KeyMachine::new();
    let terminal = FakeTerminal::new(false, &[keys.confirm(&request("nonce-1").line())]);
    assert_eq!(
        pair_with(&keys, &terminal, request("nonce-1").statement()),
        Err(PairingError::NoTerminal)
    );
    assert!(terminal.printed().is_empty());
    assert_eq!(terminal.reads(), 0);
}

#[test]
fn no_key_on_the_confirming_machine_signs_nothing() {
    let store = FakeKeyStore::new();
    let request = request("nonce-1");
    assert_eq!(block_on(signing_key_id(&store, PERSON)), Ok(None));
    let refusal = block_on(confirm_change_request(
        &store,
        PERSON,
        &request,
        "0123456789abcdef",
    ))
    .unwrap_err();
    assert_eq!(
        refusal,
        ChangeConfirmError::NoKey {
            approver: PERSON.into()
        }
    );
    assert!(refusal.to_string().contains("no approval key of alice"));
    assert_eq!(store.created(), 0);
    assert!(store.is_empty());

    // A key that is not the one shown signs nothing either.
    let keys = KeyMachine::new();
    assert_eq!(
        block_on(confirm_change_request(
            &keys.store,
            PERSON,
            &request,
            "0123456789abcdef"
        )),
        Err(ChangeConfirmError::KeyChanged)
    );
}

#[gpui::test]
async fn a_refused_marker_signs_no_protected_change_in_a_window(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(FakeKeyStore::new());
    let key = block_on(store.create(PERSON)).unwrap();
    let approvals = tempfile::TempDir::new().unwrap();
    let shared: crate::window::SharedKeyStore = store.clone();
    cx.update(|cx| {
        crate::window::window_signer(shared, approvals.path().to_path_buf(), cx);
    });
    let confirm = |marker: bongos_work_model::PersonAtKeyboard, cx: &mut gpui::TestAppContext| {
        let key_id = key.key_id().to_string();
        cx.update(move |cx| {
            crate::change_pairing::window_confirm_change(
                &marker,
                request("nonce-1"),
                PERSON.to_string(),
                key_id,
                cx,
            )
        })
    };

    let refused = confirm(
        bongos_work_model::PersonAtKeyboard::for_test_refused(),
        cx,
    )
    .await;
    assert_eq!(refused, Err(ChangeConfirmError::NotAPerson));

    // The same window and key sign for a marker that is not refused.
    let line = confirm(bongos_work_model::PersonAtKeyboard::for_test(), cx)
        .await
        .unwrap();
    assert!(ChangePairingResponse::parse(&line).is_ok(), "{line}");
    assert_eq!(store.created(), 1, "only the test's own key exists");
}
