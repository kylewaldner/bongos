//! The window's approval signer and the key commands, with the in-memory key store (never a
//! keyring), real git and a real state store in temporary directories, and one clock read per
//! test that every time is derived from.

use std::path::Path;
use std::sync::Arc;

use bongos_approvals_model::{FixedApprovers, FixedKey, SignedApproval, TrustedApprovers as _};
use bongos_project_repo::{
    Git, Identity, LandMode, LandRequest, LandingResult, Location, MAIN_BRANCH, NeedsSignature,
    ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use bongos_project_repo_model::{ChangeMeta, PersonAtKeyboard};
use bongos_work_model::commands::Context;
use chrono::{DateTime, SubsecRound as _, Utc};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::approvers::{FileApprovers, approvers_path, root_pin_path};
use crate::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use crate::window::{
    Enrollment, ProcessKind, SharedKeyStore, TrustError, Trusted, enroll_key, key_line,
    parse_key_line, process_signer, show_key_line, trust_key_line,
};

fn clock() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(0)
}

pub(crate) fn keyboard() -> Context {
    Context::at_keyboard(PersonAtKeyboard::for_test())
}

/// A project in a real git repository inside `root`, with its state store's writer.
fn project(root: &TempDir) -> ProjectRepo {
    project_with(root, "")
}

/// [`project`] whose `project.toml` ends with `policy`.
pub(crate) fn project_with(root: &TempDir, policy: &str) -> ProjectRepo {
    let folder = root.path().join("project");
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    };
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    let definitions = location.repository.join("definitions");
    std::fs::create_dir_all(&definitions).unwrap();
    std::fs::write(
        definitions.join("project.toml"),
        format!("schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n{policy}"),
    )
    .unwrap();
    std::fs::write(
        definitions.join("task.toml"),
        "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n",
    )
    .unwrap();
    std::fs::write(definitions.join("plan.md"), "").unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

/// A key line of a fresh key for `approver`.
fn fresh_line(approver: &str) -> (String, KeyPair) {
    let key = KeyPair::generate().unwrap();
    (key_line(approver, &key), key)
}

#[test]
fn an_approve_action_in_a_window_signs_through_the_key_store_and_lands() {
    let root = TempDir::new().unwrap();
    let approvals = root.path().join("approvals");
    let now = clock();
    let repo = project(&root);
    let store = Arc::new(FakeKeyStore::new());
    let shared: SharedKeyStore = store.clone();
    repo.set_approval_signer(process_signer(ProcessKind::Window, shared, &approvals));

    let person = keyboard().author;
    let copy = block_on(repo.create_working_copy("plan", "work/", &person, now)).unwrap();
    std::fs::write(copy.path.join("definitions/plan.md"), "the plan\n").unwrap();
    block_on(
        repo.git()
            .commit_all(&copy.path, "edit", &Identity::default()),
    )
    .unwrap();

    // A key store that cannot be reached asks for a signature and writes no row.
    store.set_unavailable(true);
    let error = block_on(repo.approve(&copy.change_id, keyboard(), now)).unwrap_err();
    assert!(
        error.downcast_ref::<NeedsSignature>().is_some(),
        "{error:#}"
    );
    assert!(repo.approvals(&copy.change_id).unwrap().is_empty());
    assert_eq!(store.created(), 0);

    // The first approval makes the key, enrolls it as the self-signed root and signs with it.
    store.set_unavailable(false);
    let row = block_on(repo.approve(&copy.change_id, keyboard(), now)).unwrap();
    assert_eq!(store.created(), 1);
    let key = block_on(store.load(&person.name))
        .unwrap()
        .expect("the key was made");
    let enrolled = FileApprovers::load(&approvals).unwrap();
    assert_eq!(enrolled.root_key_id().as_deref(), Some(key.key_id()));
    assert!(root_pin_path(&approvals).exists());
    let signed = SignedApproval::from_line(row.signed.as_deref().expect("a signed row")).unwrap();
    assert_eq!(signed.statement.key_id, key.key_id());
    assert_eq!(signed.statement.approver, person.name);
    let trusted = FixedApprovers::new(vec![FixedKey::trusted(
        person.name.clone(),
        key.public_key().to_vec(),
    )]);

    // With that key trusted the change lands on the signed approval, which the landing verifies.
    repo.set_approval_verifiers(Arc::new(trusted));
    let request = LandRequest {
        meta: ChangeMeta::new("Write the plan", person),
        mode: LandMode::Land,
    };
    let result = block_on(repo.land_now(&copy.change_id, request, now)).unwrap();
    assert!(matches!(result, LandingResult::Landed { .. }), "{result:?}");
}

#[test]
fn a_headless_start_registers_no_signer() {
    let root = TempDir::new().unwrap();
    let store = Arc::new(FakeKeyStore::new());
    let shared: SharedKeyStore = store.clone();
    assert!(process_signer(ProcessKind::Headless, shared.clone(), root.path()).is_none());
    assert!(process_signer(ProcessKind::Window, shared, root.path()).is_some());
    assert_eq!(store.created(), 0);
}

#[gpui::test]
fn a_process_that_did_not_start_windows_is_headless(cx: &mut gpui::TestAppContext) {
    let kind = cx.update(|cx| crate::window::process_kind(cx));
    assert_eq!(kind, ProcessKind::Headless);
}

#[gpui::test]
fn a_person_command_is_its_own_kind(cx: &mut gpui::TestAppContext) {
    let kind = cx.update(|cx| {
        crate::window::init_person_command(cx);
        crate::window::process_kind(cx)
    });
    assert_eq!(kind, ProcessKind::PersonCommand);
    let root = TempDir::new().unwrap();
    let shared: SharedKeyStore = Arc::new(FakeKeyStore::new());
    assert!(process_signer(kind, shared, root.path()).is_none());
}

#[test]
fn show_prints_the_line_of_the_key() {
    let root = TempDir::new().unwrap();
    let store = FakeKeyStore::new();
    let line = block_on(show_key_line(&store, root.path(), "Ada Lovelace")).unwrap();
    assert_eq!(store.created(), 1);
    let key = block_on(store.load("Ada Lovelace")).unwrap().unwrap();
    assert_eq!(line, key_line("Ada Lovelace", &key));
    let parsed = parse_key_line(&line).unwrap();
    assert_eq!(parsed.approver, "Ada Lovelace");
    assert_eq!(parsed.key_id, key.key_id());
    assert_eq!(parsed.public_key, key.public_key());
    // Shown again, it is the same key.
    assert_eq!(
        block_on(show_key_line(&store, root.path(), "Ada Lovelace")).unwrap(),
        line
    );
    assert_eq!(store.created(), 1);
}

/// Trusts `line` as the person `ROOT_PERSON` of `store` in a window.
fn trust(
    store: &FakeKeyStore,
    dir: &Path,
    line: &str,
    now: DateTime<Utc>,
) -> Result<Trusted, TrustError> {
    block_on(trust_key_line(
        PersonAtKeyboard::for_test(),
        ProcessKind::Window,
        store,
        dir,
        ROOT_PERSON,
        line,
        now,
    ))
}

const ROOT_PERSON: &str = "Grace Hopper";

#[test]
fn trust_adds_a_key_and_a_second_trust_of_it_is_a_no_op() {
    let root = TempDir::new().unwrap();
    let now = clock();
    let store = FakeKeyStore::new();
    let enrolled = block_on(enroll_key(
        PersonAtKeyboard::for_test(),
        ProcessKind::Window,
        &store,
        root.path(),
        ROOT_PERSON,
        now,
    ))
    .unwrap();
    assert!(matches!(enrolled, Enrollment::Enrolled(_)), "{enrolled:?}");
    let (line, key) = fresh_line("Ada Lovelace");

    let entry = match trust(&store, root.path(), &format!("  {line}\n"), now) {
        Ok(Trusted::Added(entry)) => entry,
        other => panic!("{other:?}"),
    };
    assert_eq!(entry.key_id, key.key_id());
    assert_eq!(entry.approver, "Ada Lovelace");
    assert_eq!(entry.added_at, now);
    let listed = FileApprovers::load(root.path()).unwrap();
    assert_eq!(listed.entries().len(), 2);
    assert_eq!(listed.entries()[1], entry);
    let written = std::fs::read(approvers_path(root.path())).unwrap();

    let later = now + chrono::Duration::minutes(5);
    assert_eq!(
        trust(&store, root.path(), &line, later),
        Ok(Trusted::AlreadyTrusted {
            key_id: key.key_id().to_string()
        })
    );
    assert_eq!(std::fs::read(approvers_path(root.path())).unwrap(), written);
}

#[test]
fn a_malformed_pasted_line_is_refused_before_anything_is_written() {
    let root = TempDir::new().unwrap();
    let now = clock();
    let (line, _) = fresh_line("Ada Lovelace");
    let (other, _) = fresh_line("Ada Lovelace");
    let parts: Vec<&str> = line.split('.').collect();
    let other_parts: Vec<&str> = other.split('.').collect();
    let malformed = [
        String::new(),
        "hello".to_string(),
        line.replacen("bak1", "bak2", 1),
        format!("{line}.extra"),
        // Another key's id.
        format!("bak1.{}.{}.{}", other_parts[1], parts[2], parts[3]),
        // A public key that is not 32 bytes.
        format!("bak1.{}.{}.{}", parts[1], parts[2], &parts[3][..20]),
        // A name that does not decode.
        format!("bak1.{}.!!.{}", parts[1], parts[3]),
        // An empty name.
        format!("bak1.{}..{}", parts[1], parts[3]),
    ];
    let store = FakeKeyStore::new();
    for text in malformed {
        let result = trust(&store, root.path(), &text, now);
        assert!(
            matches!(result, Err(TrustError::Malformed(_))),
            "{text:?}: {result:?}"
        );
    }
    assert!(!approvers_path(root.path()).exists());
}

#[test]
fn trust_from_a_non_window_context_is_refused() {
    let root = TempDir::new().unwrap();
    let (line, _) = fresh_line("Ada Lovelace");
    let store = FakeKeyStore::new();
    assert_eq!(
        block_on(trust_key_line(
            PersonAtKeyboard::for_test(),
            ProcessKind::Headless,
            &store,
            root.path(),
            ROOT_PERSON,
            &line,
            clock(),
        )),
        Err(TrustError::NotAWindow)
    );
    assert!(!approvers_path(root.path()).exists());
}
