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
    parse_key_line, process_signer, re_enroll_key, retire_key, show_key_line, trust_key_line,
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

/// A clock that reads what it was set to.
struct FixedClock(DateTime<Utc>);

impl crate::grants::Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

/// A grant host that counts what it is sent and keeps nothing.
#[derive(Default)]
struct CountingHost {
    sent: std::sync::atomic::AtomicUsize,
}

impl crate::grants::GrantHost for CountingHost {
    fn send(
        &self,
        _command: bongos_project_repo::RepoCommand,
        _now: DateTime<Utc>,
    ) -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
        self.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(futures::future::ready(Ok(())))
    }
}

fn grant_request() -> crate::grants::GrantRequest {
    crate::grants::GrantRequest {
        grant_id: "grant-1".to_string(),
        project_id: "project-1".to_string(),
        approver: ROOT_PERSON.to_string(),
        scope: bongos_approvals_model::GrantScope::Changes(vec!["c1".to_string()]),
        expires_at: None,
    }
}

/// Every kind of process that is not a window.
fn non_window_kinds() -> Vec<ProcessKind> {
    ProcessKind::ALL
        .into_iter()
        .filter(|kind| *kind != ProcessKind::Window)
        .collect()
}

/// Asks every trust change and a grant as a process of `kind`, on `store` and `dir`, and asserts
/// each is refused as not a window, with nothing sent.
fn assert_every_trust_change_refused(
    kind: ProcessKind,
    store: &Arc<FakeKeyStore>,
    dir: &Path,
    now: DateTime<Utc>,
) {
    let (line, _) = fresh_line("Ada Lovelace");
    let person = PersonAtKeyboard::for_test;
    let trusted = block_on(trust_key_line(
        person(),
        kind,
        &**store,
        dir,
        ROOT_PERSON,
        &line,
        now,
    ));
    assert_eq!(trusted, Err(TrustError::NotAWindow), "trust as {kind:?}");
    let enrolled = block_on(enroll_key(person(), kind, &**store, dir, ROOT_PERSON, now));
    assert!(
        matches!(enrolled, Err(TrustError::NotAWindow)),
        "enroll as {kind:?}: {enrolled:?}"
    );
    let re_enrolled = block_on(re_enroll_key(
        person(),
        kind,
        &**store,
        dir,
        ROOT_PERSON,
        now,
    ));
    assert!(
        matches!(re_enrolled, Err(TrustError::NotAWindow)),
        "re-enroll as {kind:?}: {re_enrolled:?}"
    );
    let retired = block_on(retire_key(
        person(),
        kind,
        &**store,
        dir,
        ROOT_PERSON,
        "some-key-id",
        now,
    ));
    assert!(
        matches!(retired, Err(TrustError::NotAWindow)),
        "retire as {kind:?}: {retired:?}"
    );
    let host = CountingHost::default();
    let shared: SharedKeyStore = store.clone();
    let granted = block_on(crate::grants::grant_approval(
        person(),
        kind,
        shared,
        dir,
        &host,
        &FixedClock(now),
        grant_request(),
    ));
    assert_eq!(
        granted.map(|_| ()),
        Err(crate::grants::GrantError::NotAWindow),
        "grant as {kind:?}"
    );
    assert_eq!(
        host.sent.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing is sent as {kind:?}"
    );
}

#[test]
fn every_kind_but_a_window_has_no_signer_and_is_refused_every_trust_change() {
    let kinds = non_window_kinds();
    assert!(kinds.contains(&ProcessKind::Attached), "{kinds:?}");
    assert_eq!(kinds.len(), ProcessKind::ALL.len() - 1);
    let now = clock();
    for kind in kinds {
        let root = TempDir::new().unwrap();
        let store = Arc::new(FakeKeyStore::new());
        // A key that exists, so every refusal is about the kind of process.
        block_on(store.create(ROOT_PERSON)).unwrap();
        let shared: SharedKeyStore = store.clone();
        assert!(
            process_signer(kind, shared, root.path()).is_none(),
            "{kind:?} has no signer"
        );
        assert_every_trust_change_refused(kind, &store, root.path(), now);
        assert_eq!(store.created(), 1, "only the test's own key, as {kind:?}");
        assert_eq!(
            std::fs::read_dir(root.path()).unwrap().count(),
            0,
            "nothing is written as {kind:?}"
        );
    }
}

/// The `.rs` files under `src` of every crate in `crates/`, by path relative to `crates/`, in
/// order.
fn crate_sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir).unwrap().flatten() {
        walk(&entry.path().join("src"), &mut files);
    }
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let relative = path.strip_prefix(crates_dir).ok()?;
            Some((relative.to_string_lossy().replace('\\', "/"), text))
        })
        .collect()
}

/// The files that hold `pattern`, with how many times each holds it.
fn census(sources: &[(String, String)], pattern: &str) -> Vec<(String, usize)> {
    sources
        .iter()
        .map(|(path, text)| (path.clone(), text.matches(pattern).count()))
        .filter(|(_, count)| *count > 0)
        .collect()
}

#[test]
fn only_a_window_start_sets_up_a_signer() {
    // The patterns are put together so that this file does not hold them.
    let init = concat!("init_", "window(");
    let set = concat!("approval_signer", ".set(");
    let sources = crate_sources();
    assert!(
        sources.len() > 100,
        "the crates were read: {}",
        sources.len()
    );
    assert_eq!(
        census(&sources, init),
        vec![
            ("bongos_approvals/src/window.rs".to_string(), 1),
            ("bongos_engine_start/src/engine_parts.rs".to_string(), 1),
        ],
        "the window start is defined once and called once, by the window's engine parts"
    );
    assert_eq!(
        census(&sources, set),
        vec![("bongos_approvals/src/window.rs".to_string(), 1)],
        "only the window start registers the process's signer"
    );
}

/// A working copy of `repo` with one edit committed, ready to approve.
fn edited_copy(repo: &ProjectRepo, now: DateTime<Utc>) -> String {
    let person = keyboard().author;
    let copy = block_on(repo.create_working_copy("plan", "work/", &person, now)).unwrap();
    std::fs::write(copy.path.join("definitions/plan.md"), "the plan\n").unwrap();
    block_on(
        repo.git()
            .commit_all(&copy.path, "edit", &Identity::default()),
    )
    .unwrap();
    copy.change_id
}

/// Asserts that approving `change_id` in `repo` asks for a signature and writes no row.
fn assert_needs_signature(repo: &ProjectRepo, change_id: &str, now: DateTime<Utc>) {
    let error = block_on(repo.approve(change_id, keyboard(), now)).unwrap_err();
    assert!(
        error.downcast_ref::<NeedsSignature>().is_some(),
        "{error:#}"
    );
    assert!(repo.approvals(change_id).unwrap().is_empty());
}

/// Every key command of an app, by the person at the keyboard, asserting each is refused.
async fn assert_app_commands_refused(cx: &mut gpui::TestAppContext, now: DateTime<Utc>) {
    let person = PersonAtKeyboard::for_test;
    let (line, _) = fresh_line("Ada Lovelace");
    let shown = cx
        .update(|cx| crate::window::show_approval_key(ROOT_PERSON.to_string(), cx))
        .await;
    assert!(shown.is_err(), "{shown:?}");
    let statement = bongos_approvals_model::ApprovalStatement {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        amend_patch_id: "amend-patch".into(),
        commit: "c0ffee".into(),
        base: None,
        adopted: Vec::new(),
        basis: bongos_approvals_model::Basis::Approve,
        approver: ROOT_PERSON.into(),
        key_id: String::new(),
        method: bongos_approvals_model::Method::Keyring,
        at: now,
    };
    let confirmed = cx
        .update(|cx| crate::window::confirm_pairing(&person(), statement, cx))
        .await;
    assert!(confirmed.is_err(), "{confirmed:?}");
    let keys = cx.update(|cx| crate::window::window_keys(cx).map(|_| ()));
    assert_eq!(keys, Err(TrustError::NotAWindow));
    let trusted = cx
        .update(|cx| crate::window::trust_approval_key(person(), ROOT_PERSON.to_string(), line, cx))
        .await;
    assert_eq!(trusted, Err(TrustError::NotAWindow));
    let enrolled = cx
        .update(|cx| crate::window::enroll_approval_key(person(), ROOT_PERSON.to_string(), cx))
        .await;
    assert!(
        matches!(enrolled, Err(TrustError::NotAWindow)),
        "{enrolled:?}"
    );
    let re_enrolled = cx
        .update(|cx| crate::window::re_enroll_approval_root(person(), ROOT_PERSON.to_string(), cx))
        .await;
    assert!(
        matches!(re_enrolled, Err(TrustError::NotAWindow)),
        "{re_enrolled:?}"
    );
    let retired = cx
        .update(|cx| {
            crate::window::retire_approval_key(
                person(),
                ROOT_PERSON.to_string(),
                "some-key-id".to_string(),
                cx,
            )
        })
        .await;
    assert!(
        matches!(retired, Err(TrustError::NotAWindow)),
        "{retired:?}"
    );
}

#[gpui::test]
async fn an_attachable_app_has_no_signer_and_an_approval_needs_a_signature(
    cx: &mut gpui::TestAppContext,
) {
    let kind = cx.update(|cx| {
        crate::window::init_attached(cx);
        crate::window::process_kind(cx)
    });
    assert_eq!(kind, ProcessKind::Attached);
    assert!(
        cx.update(|cx| bongos_project_repo::project_hooks(cx)
            .is_none_or(|hooks| hooks.approval_signer.get().is_none())),
        "the attachable start registers no signer"
    );
    let root = TempDir::new().unwrap();
    let now = clock();
    let repo = project(&root);
    let store = Arc::new(FakeKeyStore::new());
    let shared: SharedKeyStore = store.clone();
    let signer = process_signer(kind, shared, &root.path().join("approvals"));
    assert!(signer.is_none());
    repo.set_approval_signer(signer);
    let change_id = edited_copy(&repo, now);
    assert_needs_signature(&repo, &change_id, now);
    assert_app_commands_refused(cx, now).await;
    assert_eq!(store.created(), 0);
}

#[gpui::test]
async fn an_attachable_first_start_makes_no_approval_key(cx: &mut gpui::TestAppContext) {
    let root = TempDir::new().unwrap();
    let approvals = root.path().join("approvals");
    let now = clock();
    let store = Arc::new(FakeKeyStore::new());
    let kind = cx.update(|cx| {
        crate::window::init_attached(cx);
        crate::window::process_kind(cx)
    });

    let repo = project(&root);
    let shared: SharedKeyStore = store.clone();
    repo.set_approval_signer(process_signer(kind, shared, &approvals));
    let change_id = edited_copy(&repo, now);
    assert_needs_signature(&repo, &change_id, now);
    assert_app_commands_refused(cx, now).await;
    assert_every_trust_change_refused(kind, &store, &approvals, now);

    assert_eq!(store.created(), 0, "no key was made");
    assert!(store.is_empty(), "the key store holds nothing");
    assert!(!approvals.exists(), "no approvals directory was made");
}

/// Every file under `dir` with its contents and modification time, in order.
fn snapshot(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            let modified = entry.metadata().unwrap().modified().unwrap();
            if path.is_dir() {
                pending.push(path.clone());
                files.push((path, Vec::new(), modified));
            } else {
                let contents = std::fs::read(&path).unwrap();
                files.push((path, contents, modified));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

#[gpui::test]
async fn an_attachable_start_leaves_an_existing_approvals_directory_as_it_is(
    cx: &mut gpui::TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let approvals = root.path().join("approvals");
    let now = clock();
    // A window enrolled this machine's key before: the directory holds the chain and its pin.
    let window_store = FakeKeyStore::new();
    let enrolled = block_on(enroll_key(
        PersonAtKeyboard::for_test(),
        ProcessKind::Window,
        &window_store,
        &approvals,
        ROOT_PERSON,
        now,
    ))
    .unwrap();
    assert!(matches!(enrolled, Enrollment::Enrolled(_)), "{enrolled:?}");
    let before = snapshot(&approvals);
    assert!(!before.is_empty());

    let store = Arc::new(FakeKeyStore::new());
    let kind = cx.update(|cx| {
        crate::window::init_attached(cx);
        crate::window::process_kind(cx)
    });
    let repo = project(&root);
    let shared: SharedKeyStore = store.clone();
    repo.set_approval_signer(process_signer(kind, shared, &approvals));
    let change_id = edited_copy(&repo, now);
    assert_needs_signature(&repo, &change_id, now);
    assert_app_commands_refused(cx, now).await;
    assert_every_trust_change_refused(kind, &store, &approvals, now);

    assert_eq!(
        snapshot(&approvals),
        before,
        "the approvals directory is unchanged"
    );
    assert_eq!(store.created(), 0);
}

#[gpui::test]
fn of_a_window_and_an_attachable_app_only_the_window_signs(
    window_cx: &mut gpui::TestAppContext,
    attached_cx: &mut gpui::TestAppContext,
) {
    let now = clock();
    let window_root = TempDir::new().unwrap();
    let attached_root = TempDir::new().unwrap();
    let window_approvals = window_root.path().join("approvals");
    let attached_approvals = attached_root.path().join("approvals");
    let window_store = Arc::new(FakeKeyStore::new());
    let attached_store = Arc::new(FakeKeyStore::new());

    let (window_kind, window_signer) = window_cx.update(|cx| {
        let shared: SharedKeyStore = window_store.clone();
        let signer = crate::window::window_signer(shared, window_approvals.clone(), cx);
        (crate::window::process_kind(cx), signer)
    });
    let attached_kind = attached_cx.update(|cx| {
        crate::window::init_attached(cx);
        crate::window::process_kind(cx)
    });
    assert_eq!(window_kind, ProcessKind::Window);
    assert_eq!(attached_kind, ProcessKind::Attached);
    assert!(window_signer.is_some());
    let shared: SharedKeyStore = attached_store.clone();
    let attached_signer = process_signer(attached_kind, shared, &attached_approvals);
    assert!(attached_signer.is_none());

    let window_repo = project(&window_root);
    let attached_repo = project(&attached_root);
    window_repo.set_approval_signer(window_signer);
    attached_repo.set_approval_signer(attached_signer);
    let window_change = edited_copy(&window_repo, now);
    let attached_change = edited_copy(&attached_repo, now);

    let row = block_on(window_repo.approve(&window_change, keyboard(), now)).unwrap();
    assert!(row.signed.is_some(), "the window signs");
    assert_eq!(window_store.created(), 1);
    assert!(approvers_path(&window_approvals).exists());

    assert_needs_signature(&attached_repo, &attached_change, now);
    assert_eq!(attached_store.created(), 0);
    assert!(!attached_approvals.exists());
}

/// Runs the key function `name` as a window process on `store` and `dir`, by `person`.
async fn run_key_function(
    name: &str,
    person: PersonAtKeyboard,
    store: &FakeKeyStore,
    dir: &Path,
    now: DateTime<Utc>,
) -> Result<(), TrustError> {
    let (line, _) = fresh_line("Ada Lovelace");
    let kind = ProcessKind::Window;
    match name {
        "trust" => trust_key_line(person, kind, store, dir, ROOT_PERSON, &line, now)
            .await
            .map(|_| ()),
        "enroll" => enroll_key(person, kind, store, dir, ROOT_PERSON, now)
            .await
            .map(|_| ()),
        "re-enroll" => re_enroll_key(person, kind, store, dir, ROOT_PERSON, now)
            .await
            .map(|_| ()),
        "retire" => retire_key(person, kind, store, dir, ROOT_PERSON, "some-key-id", now)
            .await
            .map(|_| ()),
        other => panic!("no key function {other}"),
    }
}

#[test]
fn a_refused_marker_is_refused_by_every_key_function_before_any_write() {
    let now = clock();
    for name in ["trust", "enroll", "re-enroll", "retire"] {
        let root = TempDir::new().unwrap();
        let store = FakeKeyStore::new();
        let refused = block_on(run_key_function(
            name,
            PersonAtKeyboard::for_test_refused(),
            &store,
            root.path(),
            now,
        ));
        assert_eq!(refused, Err(TrustError::NotAPerson), "{name}");
        assert_eq!(store.created(), 0, "{name} made no key");
        assert_eq!(
            std::fs::read_dir(root.path()).unwrap().count(),
            0,
            "{name} wrote nothing"
        );

        // A marker that is not refused goes on as before: past the refusal, into the work.
        let allowed = block_on(run_key_function(
            name,
            PersonAtKeyboard::for_test(),
            &store,
            root.path(),
            now,
        ));
        assert_ne!(allowed, Err(TrustError::NotAPerson), "{name}");
        if name == "enroll" {
            assert_eq!(allowed, Ok(()), "{name}");
            assert_eq!(store.created(), 1, "{name} made its key");
        } else {
            assert_eq!(allowed, Err(TrustError::NoKey), "{name}");
        }
    }
}

#[gpui::test]
async fn a_refused_marker_is_refused_by_every_key_command_before_the_window_check(
    cx: &mut gpui::TestAppContext,
) {
    // The commands refuse before they look for a window, which this app has none of.
    let refused = PersonAtKeyboard::for_test_refused;
    let (line, _) = fresh_line("Ada Lovelace");
    let approver = || ROOT_PERSON.to_string();
    let trusted = cx
        .update(|cx| crate::window::trust_approval_key(refused(), approver(), line.clone(), cx))
        .await;
    assert_eq!(trusted, Err(TrustError::NotAPerson));
    let enrolled = cx
        .update(|cx| crate::window::enroll_approval_key(refused(), approver(), cx))
        .await;
    assert_eq!(enrolled.map(|_| ()), Err(TrustError::NotAPerson));
    let re_enrolled = cx
        .update(|cx| crate::window::re_enroll_approval_root(refused(), approver(), cx))
        .await;
    assert_eq!(re_enrolled.map(|_| ()), Err(TrustError::NotAPerson));
    let retired = cx
        .update(|cx| {
            crate::window::retire_approval_key(refused(), approver(), "some-key-id".to_string(), cx)
        })
        .await;
    assert_eq!(retired.map(|_| ()), Err(TrustError::NotAPerson));

    // Not refused, the same commands reach the window check as before.
    let allowed = cx
        .update(|cx| {
            crate::window::enroll_approval_key(PersonAtKeyboard::for_test(), approver(), cx)
        })
        .await;
    assert_eq!(allowed.map(|_| ()), Err(TrustError::NotAWindow));
}

#[gpui::test]
async fn a_refused_marker_signs_nothing_in_a_window_that_holds_the_key(
    cx: &mut gpui::TestAppContext,
) {
    // Signing enrolls the key in the approvals directory, on a real file system.
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let approvals = root.path().join("approvals");
    let now = clock();
    let store = Arc::new(FakeKeyStore::new());
    block_on(store.create(ROOT_PERSON)).unwrap();
    let shared: SharedKeyStore = store.clone();
    cx.update(|cx| {
        crate::window::window_signer(shared, approvals.clone(), cx);
    });
    let repo = project(&root);
    let statement = || bongos_approvals_model::ApprovalStatement {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        amend_patch_id: "amend-patch".into(),
        commit: "c0ffee".into(),
        base: None,
        adopted: Vec::new(),
        basis: bongos_approvals_model::Basis::Approve,
        approver: ROOT_PERSON.into(),
        key_id: String::new(),
        method: bongos_approvals_model::Method::Paired {
            requested_on: "another machine".into(),
        },
        at: now,
    };
    let grant = || crate::grants::GrantRequest {
        grant_id: "grant-1".to_string(),
        project_id: "project-1".to_string(),
        approver: ROOT_PERSON.to_string(),
        scope: bongos_approvals_model::GrantScope::Class {
            author_kind: bongos_approvals_model::AuthorKind::Agent,
            within_task: Some("g1".to_string()),
        },
        expires_at: None,
    };

    let refused = PersonAtKeyboard::for_test_refused();
    let confirmed = cx
        .update(|cx| crate::window::confirm_pairing(&refused, statement(), cx))
        .await;
    assert_eq!(confirmed, Err(crate::pairing::ConfirmError::NotAPerson));
    let granted = cx
        .update(|cx| {
            crate::grants::grant_approval_in_window(
                PersonAtKeyboard::for_test_refused(),
                repo.clone(),
                grant(),
                cx,
            )
        })
        .await;
    assert_eq!(
        granted.map(|_| ()),
        Err(crate::grants::GrantError::NotAPerson)
    );
    assert!(!approvals.exists(), "nothing was enrolled or written");
    assert_eq!(store.created(), 1, "only the test's own key exists");

    // The same window signs a pairing for a marker that is not refused.
    let confirmed = cx
        .update(|cx| crate::window::confirm_pairing(&PersonAtKeyboard::for_test(), statement(), cx))
        .await;
    assert!(confirmed.is_ok(), "{confirmed:?}");
}
