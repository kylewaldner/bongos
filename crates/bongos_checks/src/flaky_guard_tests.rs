use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_checks_model::flaky::{
    self, Entry, FlakeId, FlakyOutcome, Platform, Registry, TestOutcome, TestVerdict,
};
use bongos_project_repo::{CheckOutcome, LandingCheck as _, StateWriter};
use bongos_project_repo_model::{AuthorKind, ChangeSummary, FileChange};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;
use tempfile::TempDir;

use crate::definitions::{folder_diagnostics, validate_folder_with_registry};
use crate::engine_tests::World;
use crate::evidence_store::store_record;
use crate::flaky_guard::{
    FlakyRegistryGuard, GuardInput, ProofFacts, ProofSource, guard, judged_kind, proof_row,
    prune_proofs, read_facts,
};
use crate::flaky_state::{ClosingRow, put_closing, put_proof, scan_proof};
use crate::flaky_writer::RegistryChange;
use crate::test_support::{
    fixture_project, land, new_copy, person, record, write_definition, writer,
};

/// Master's registry: one entry, `suite::old`, whose `[[test]]` table is on line 6.
const MASTER: &str = "version = 1\n\n[registry]\nqueue = \"fixes\"\n\n\
                      [[test]]\ncheck = \"tests\"\nkey = \"suite::old\"\nitem = \"fixes#1\"\n";

/// The `[[test]]` table of `key` with `item`, after a blank line.
fn table(key: &str, item: &str) -> String {
    format!(
        "\n[[test]]\ncheck = \"tests\"\nkey = \"{key}\"\nevidence = [\"r1\"]\nitem = \"{item}\"\n"
    )
}

/// Master with `suite::new` added; its table is on line 11.
fn with_new() -> String {
    format!("{MASTER}{}", table("suite::new", "fixes#2"))
}

/// Master without its entry.
const EMPTY: &str = "version = 1\n\n[registry]\nqueue = \"fixes\"\n";

/// The proofs of an engine's state, read once; counts how often the guard asked.
struct Fixed {
    facts: Result<ProofFacts, String>,
    asked: AtomicUsize,
}

impl Fixed {
    fn of(store: &StateWriter) -> Arc<Self> {
        Self::answer(Ok(store.read(read_facts).unwrap()))
    }

    fn answer(facts: Result<ProofFacts, String>) -> Arc<Self> {
        Arc::new(Self {
            facts,
            asked: AtomicUsize::new(0),
        })
    }
}

impl ProofSource for Fixed {
    fn facts(
        &self,
        project_id: &str,
    ) -> BoxFuture<'static, Result<ProofFacts, crate::ChecksError>> {
        assert_eq!(project_id, "project-1");
        self.asked.fetch_add(1, Ordering::SeqCst);
        let facts = self
            .facts
            .clone()
            .map_err(|error| crate::ChecksError::Failed(anyhow::anyhow!(error)));
        async move { facts }.boxed()
    }
}

fn judge(
    master: Option<&str>,
    change: Option<&str>,
    author: AuthorKind,
    proofs: &Fixed,
) -> CheckOutcome {
    block_on(guard(
        GuardInput {
            master,
            change,
            author,
            project_id: Some("project-1"),
        },
        proofs,
    ))
}

fn message(outcome: &CheckOutcome) -> String {
    match outcome {
        CheckOutcome::Fail { message, .. } => message.clone(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn entry(key: &str, item: &str) -> Entry {
    Entry {
        check: "tests".to_string(),
        key: key.to_string(),
        evidence: vec!["r1".to_string()],
        item: Some(item.to_string()),
        ..Entry::default()
    }
}

/// Stores the record `id` whose flaky outcome gives `key` of check `tests` `verdict`.
fn store_outcome(store: &StateWriter, id: &str, key: &str, verdict: TestVerdict) {
    let mut evidence = record("l1", "tree-1", "tests", id);
    evidence.flaky = Some(FlakyOutcome {
        pin_commit: "c1".to_string(),
        tests: vec![TestOutcome {
            check: "tests".to_string(),
            key: key.to_string(),
            signature: Registry::signature(&FlakeId::new("tests", key), Platform::default()),
            verdict,
        }],
        skipped: None,
    });
    store
        .transact(|tx| store_record(tx, &evidence).map(|_| ()))
        .unwrap();
}

fn first_time() -> TestVerdict {
    TestVerdict::FirstTime {
        tip: vec!["t1".to_string()],
        base: vec!["b1".to_string()],
    }
}

/// Puts the proof of `change` with `record_ids`.
fn prove(store: &StateWriter, change: &RegistryChange, record_ids: &[&str]) {
    let ids = record_ids.iter().map(|id| id.to_string()).collect();
    let (signature, kind, row) = proof_row(change, ids, "2026-03-01T10:00:00Z");
    store
        .transact(|tx| put_proof(tx, &signature, kind, &row))
        .unwrap();
}

/// An engine's state with the first-time record `r1` of `suite::new` and the add proof of it.
fn proven_add(root: &TempDir) -> Arc<StateWriter> {
    let store = writer(root);
    store_outcome(&store, "r1", "suite::new", first_time());
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["r1"],
    );
    store
}

#[test]
fn a_person_removes_an_entry_and_passes() {
    let proofs = Fixed::answer(Err("never read".to_string()));
    let outcome = judge(Some(MASTER), Some(EMPTY), AuthorKind::Person, &proofs);
    assert_eq!(outcome, CheckOutcome::Pass);
    assert_eq!(proofs.asked.load(Ordering::SeqCst), 0);
    // A person landing a job's change judges it as the job's.
    assert_eq!(
        judged_kind(Some(AuthorKind::Workflow), AuthorKind::Person),
        AuthorKind::Workflow
    );
    assert_eq!(
        judged_kind(Some(AuthorKind::Person), AuthorKind::Person),
        AuthorKind::Person
    );
    assert_eq!(
        judged_kind(Some(AuthorKind::PersonClaimed), AuthorKind::Agent),
        AuthorKind::Agent
    );
}

#[test]
fn a_job_adds_an_entry_with_no_proof_and_is_refused_with_its_line() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let outcome = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Agent,
        &Fixed::of(&store),
    );
    assert_eq!(
        message(&outcome),
        "flaky.toml: line 11: a job may add an entry only with the engine's rerun evidence for that test"
    );
}

#[test]
fn a_proof_whose_key_differs_by_one_byte_is_refused() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    // The engine proved `suite::nex`, one byte from the entry's `suite::new`.
    store_outcome(&store, "r1", "suite::nex", first_time());
    prove(
        &store,
        &RegistryChange::Add(entry("suite::nex", "fixes#2")),
        &["r1"],
    );
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert!(
        message(&refused).starts_with("flaky.toml: line 11: "),
        "{refused:?}"
    );

    // A row under the entry's own signature that names a key one byte off proves nothing.
    let other = TempDir::new().unwrap();
    let store = writer(&other);
    store_outcome(&store, "r1", "suite::new", first_time());
    let (signature, kind, mut row) = proof_row(
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        vec!["r1".to_string()],
        "2026-03-01T10:00:00Z",
    );
    row.key = "suite::nex".to_string();
    store
        .transact(|tx| put_proof(tx, &signature, kind, &row))
        .unwrap();
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert!(
        message(&refused).starts_with("flaky.toml: line 11: "),
        "{refused:?}"
    );
}

#[test]
fn a_job_removes_an_entry_with_no_closing_proof_and_is_refused() {
    let removal = "flaky.toml: line 6 of master: a job may remove an entry only with the engine's \
                   closing evidence for that test";
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let refused = judge(
        Some(MASTER),
        Some(EMPTY),
        AuthorKind::Healer,
        &Fixed::of(&store),
    );
    assert_eq!(message(&refused), removal);

    // A remove proof whose records are not a closing record of the test is no proof either.
    let remove = RegistryChange::Remove {
        check: "tests".to_string(),
        key: "suite::old".to_string(),
    };
    prove(&store, &remove, &["c1", "c2"]);
    let refused = judge(
        Some(MASTER),
        Some(EMPTY),
        AuthorKind::Healer,
        &Fixed::of(&store),
    );
    assert_eq!(message(&refused), removal);
    let signature = Registry::signature(&FlakeId::new("tests", "suite::old"), Platform::default());
    let closing = ClosingRow {
        record_ids: vec!["c1".to_string()],
        attempts: 0,
        ..ClosingRow::default()
    };
    store
        .transact(|tx| put_closing(tx, &signature, &closing))
        .unwrap();
    let refused = judge(
        Some(MASTER),
        Some(EMPTY),
        AuthorKind::Healer,
        &Fixed::of(&store),
    );
    assert_eq!(message(&refused), removal);
}

#[test]
fn an_engine_remove_with_its_closing_proof_passes() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let remove = RegistryChange::Remove {
        check: "tests".to_string(),
        key: "suite::old".to_string(),
    };
    prove(&store, &remove, &["c1", "c2"]);
    let closing = ClosingRow {
        record_ids: vec!["c1".to_string(), "c2".to_string()],
        attempts: 1,
        ..ClosingRow::default()
    };
    store
        .transact(|tx| {
            put_closing(
                tx,
                &Registry::signature(&FlakeId::new("tests", "suite::old"), Platform::default()),
                &closing,
            )
        })
        .unwrap();
    let outcome = judge(
        Some(MASTER),
        Some(EMPTY),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn a_job_edits_another_entrys_item_or_the_queue_and_is_refused() {
    let root = TempDir::new().unwrap();
    let store = proven_add(&root);
    let proofs = Fixed::of(&store);
    // The item of `suite::old` pointed elsewhere, with no relink proof.
    let relinked = MASTER.replace("fixes#1", "fixes#9");
    assert_eq!(
        message(&judge(
            Some(MASTER),
            Some(&relinked),
            AuthorKind::Agent,
            &proofs
        )),
        "flaky.toml: line 6: a job may relink an entry only with the engine's proof of its new item"
    );
    // The queue of the registry.
    let queue = MASTER.replace("queue = \"fixes\"", "queue = \"other\"");
    assert_eq!(
        message(&judge(
            Some(MASTER),
            Some(&queue),
            AuthorKind::Agent,
            &proofs
        )),
        "flaky.toml: line 3: a job may not change [registry]"
    );
    // Any other field of an existing entry, even beside a proven add.
    let grouped = with_new().replace(
        "key = \"suite::old\"\n",
        "key = \"suite::old\"\ngroup = \"suite\"\n",
    );
    assert_eq!(
        message(&judge(
            Some(MASTER),
            Some(&grouped),
            AuthorKind::Agent,
            &proofs
        )),
        "flaky.toml: line 6: a job may change only the item of an existing entry"
    );
    // The version, which makes the file invalid.
    let version = MASTER.replace("version = 1", "version = 2");
    assert_eq!(
        message(&judge(
            Some(MASTER),
            Some(&version),
            AuthorKind::Agent,
            &proofs
        )),
        "flaky.toml: line 1: version must be 1, found 2"
    );
}

#[test]
fn an_engine_relink_with_its_proof_passes() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    store_outcome(
        &store,
        "k1",
        "suite::old",
        TestVerdict::Known {
            reruns: vec!["t1".to_string()],
        },
    );
    let relink = RegistryChange::Relink {
        check: "tests".to_string(),
        key: "suite::old".to_string(),
        item: "fixes#9".to_string(),
    };
    prove(&store, &relink, &["k1"]);
    let relinked = MASTER.replace("fixes#1", "fixes#9");
    let outcome = judge(
        Some(MASTER),
        Some(&relinked),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert_eq!(outcome, CheckOutcome::Pass);
    // The proof is of that item only.
    let elsewhere = MASTER.replace("fixes#1", "fixes#8");
    let refused = judge(
        Some(MASTER),
        Some(&elsewhere),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert!(
        message(&refused).starts_with("flaky.toml: line 6: "),
        "{refused:?}"
    );
}

#[test]
fn an_engine_add_with_its_proof_passes() {
    let root = TempDir::new().unwrap();
    let store = proven_add(&root);
    let outcome = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn an_add_whose_records_are_not_a_first_time_flake_is_refused() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    store_outcome(
        &store,
        "r1",
        "suite::new",
        TestVerdict::Regression {
            rerun: "t1".to_string(),
        },
    );
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["r1"],
    );
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert!(
        message(&refused).starts_with("flaky.toml: line 11: "),
        "{refused:?}"
    );
    // A proof naming a record this engine does not have.
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["gone"],
    );
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert!(
        message(&refused).starts_with("flaky.toml: line 11: "),
        "{refused:?}"
    );
}

#[test]
fn an_add_resting_only_on_a_not_accepted_record_is_refused() {
    // A first-time flake past the cap is not accepted: its record proves no add.
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    store_outcome(
        &store,
        "r1",
        "suite::new",
        TestVerdict::NotAccepted {
            why: "past the first-time cap".to_string(),
        },
    );
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["r1"],
    );
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&store),
    );
    assert_eq!(
        message(&refused),
        "flaky.toml: line 11: a job may add an entry only with the engine's rerun evidence for that test"
    );
}

#[test]
fn an_engine_add_whose_proof_is_only_in_another_engines_state_is_refused() {
    let other_root = TempDir::new().unwrap();
    let _other = proven_add(&other_root);
    let landing_root = TempDir::new().unwrap();
    let landing = writer(&landing_root);
    let refused = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &Fixed::of(&landing),
    );
    assert_eq!(
        message(&refused),
        "flaky.toml: line 11: a job may add an entry only with the engine's rerun evidence for that test"
    );
}

#[test]
fn with_no_file_on_either_side_the_check_does_not_apply() {
    let check = FlakyRegistryGuard::new(Fixed::answer(Err("never read".to_string())));
    let other = ChangeSummary::default().with_files(vec![(
        "checks/sets/rust.toml".to_string(),
        FileChange::Added,
    )]);
    assert!(!check.applies(&ChangeSummary::default()));
    assert!(!check.applies(&other));
    let touched = ChangeSummary::default()
        .with_files(vec![(flaky::REGISTRY_PATH.to_string(), FileChange::Added)]);
    assert!(check.applies(&touched));
    let proofs = Fixed::answer(Err("never read".to_string()));
    assert_eq!(
        judge(None, None, AuthorKind::Agent, &proofs),
        CheckOutcome::Pass
    );
    // A job may neither create nor delete the file.
    assert!(message(&judge(None, Some(MASTER), AuthorKind::Agent, &proofs)).contains("create"));
    assert!(message(&judge(Some(MASTER), None, AuthorKind::Agent, &proofs)).contains("delete"));
    assert_eq!(proofs.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn a_state_read_that_fails_is_a_no_verdict() {
    let proofs = Fixed::answer(Err("database is locked".to_string()));
    let outcome = judge(
        Some(MASTER),
        Some(&with_new()),
        AuthorKind::Workflow,
        &proofs,
    );
    assert_eq!(
        outcome,
        CheckOutcome::no_verdict("the flaky proofs could not be read: database is locked")
    );
    let no_id = block_on(guard(
        GuardInput {
            master: Some(MASTER),
            change: Some(&with_new()),
            author: AuthorKind::Workflow,
            project_id: None,
        },
        &*proofs,
    ));
    assert!(matches!(no_id, CheckOutcome::NoVerdict { .. }), "{no_id:?}");
}

#[test]
fn a_proof_without_its_landing_proves_only_that_change() {
    let root = TempDir::new().unwrap();
    // The proof of `suite::new` with `fixes#2` was put and its landing never happened.
    let store = proven_add(&root);
    let proofs = Fixed::of(&store);
    let other = format!("{MASTER}{}", table("suite::other", "fixes#2"));
    assert!(
        message(&judge(
            Some(MASTER),
            Some(&other),
            AuthorKind::Agent,
            &proofs
        ))
        .starts_with("flaky.toml: line 11: ")
    );
    let other_item = format!("{MASTER}{}", table("suite::new", "fixes#3"));
    assert!(
        message(&judge(
            Some(MASTER),
            Some(&other_item),
            AuthorKind::Agent,
            &proofs
        ))
        .starts_with("flaky.toml: line 11: ")
    );
    // Both the proven add and an unproven one: the unproven is refused.
    let both = format!("{}{}", with_new(), table("suite::other", "fixes#4"));
    assert_eq!(
        message(&judge(
            Some(MASTER),
            Some(&both),
            AuthorKind::Agent,
            &proofs
        )),
        "flaky.toml: line 17: a job may add an entry only with the engine's rerun evidence for that test"
    );
}

#[test]
fn proof_rows_are_deleted_once_master_holds_the_change() {
    let root = TempDir::new().unwrap();
    let store = proven_add(&root);
    let remove = RegistryChange::Remove {
        check: "tests".to_string(),
        key: "suite::old".to_string(),
    };
    prove(&store, &remove, &["c1"]);
    let rows = |store: &StateWriter| -> Vec<String> {
        store
            .read(|read| Ok(scan_proof(read)?.into_iter().map(|(key, _)| key).collect()))
            .unwrap()
    };
    assert_eq!(rows(&store).len(), 2);

    // Master as it was: neither change is held, nothing goes.
    let (master, _) = flaky::parse(MASTER);
    assert_eq!(store.transact(|tx| prune_proofs(tx, &master)).unwrap(), 0);
    assert_eq!(rows(&store).len(), 2);

    // The add landed: its proof goes, the remove's stays.
    let (master, _) = flaky::parse(&with_new());
    assert_eq!(store.transact(|tx| prune_proofs(tx, &master)).unwrap(), 1);
    let signature = Registry::signature(&FlakeId::new("tests", "suite::old"), Platform::default());
    assert_eq!(rows(&store), [format!("{signature}/remove")]);

    // The remove landed too.
    let removed = format!("{EMPTY}{}", table("suite::new", "fixes#2"));
    let (master, _) = flaky::parse(&removed);
    assert_eq!(store.transact(|tx| prune_proofs(tx, &master)).unwrap(), 1);
    assert!(rows(&store).is_empty());
}

#[test]
fn two_proofs_of_one_signature_are_one_change_and_either_landing_passes() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    // Two lanes classified the same test and got the same item from the queue's dedupe fold.
    store_outcome(&store, "r1", "suite::new", first_time());
    store_outcome(&store, "r2", "suite::new", first_time());
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["r1"],
    );
    prove(
        &store,
        &RegistryChange::Add(entry("suite::new", "fixes#2")),
        &["r2"],
    );
    let proofs = Fixed::of(&store);
    let lane_one = with_new();
    let lane_two = with_new().replace("evidence = [\"r1\"]", "evidence = [\"r2\"]");
    assert_eq!(
        judge(Some(MASTER), Some(&lane_one), AuthorKind::Workflow, &proofs),
        CheckOutcome::Pass
    );
    assert_eq!(
        judge(Some(MASTER), Some(&lane_two), AuthorKind::Workflow, &proofs),
        CheckOutcome::Pass
    );
}

#[test]
fn a_change_of_layout_or_comments_alone_passes_without_reading_proofs() {
    let proofs = Fixed::answer(Err("never read".to_string()));
    let commented = format!("# the flaky tests\n{MASTER}");
    assert_eq!(
        judge(Some(MASTER), Some(&commented), AuthorKind::Agent, &proofs),
        CheckOutcome::Pass
    );
    assert_eq!(proofs.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn the_folder_validator_parses_the_registry_with_its_lines_only_when_on() {
    let path = Path::new(flaky::REGISTRY_PATH);
    assert_eq!(validate_folder_with_registry(path, MASTER), vec![]);
    let duplicate = format!("{MASTER}{}", table("suite::old", "fixes#2"));
    let problems = validate_folder_with_registry(path, &duplicate);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].path, "checks/flaky.toml");
    assert_eq!(
        problems[0].reason,
        "line 11: duplicate entry for check `tests` and key `suite::old`"
    );
    let broken = validate_folder_with_registry(path, "version = 1\n[registry\n");
    assert_eq!(broken.len(), 1, "{broken:?}");
    assert!(broken[0].reason.starts_with("line 2: "), "{broken:?}");
    // Off, the registry is not the validator's to judge, as on main.
    assert_eq!(folder_diagnostics(path, &duplicate), vec![]);
    // The named sets are still judged.
    assert_eq!(
        validate_folder_with_registry(Path::new("checks/sets/x.toml"), "[[check]]\nname = \n")
            .len(),
        1
    );
}

#[test]
fn the_flaky_registry_is_validated_through_the_contributed_rules_with_no_app() {
    let mut rules = bongos_project_repo::DefinitionRuleSet::default();
    crate::contribute(&mut rules, &bongos_project_repo::RuleContext::default());
    let folder_problems = |text: &str| {
        bongos_project_repo::schema_check_files(
            ["definitions/checks/flaky.toml"],
            Vec::new(),
            &[(flaky::REGISTRY_PATH.to_string(), text.as_bytes().to_vec())],
            &rules,
            &[],
        )
        .into_iter()
        .filter(|problem| problem.path == flaky::REGISTRY_PATH)
        .map(|problem| problem.reason)
        .collect::<Vec<_>>()
    };
    assert_eq!(folder_problems(MASTER), Vec::<String>::new());
    let duplicate = format!("{MASTER}{}", table("suite::old", "fixes#2"));
    assert_eq!(
        folder_problems(&duplicate),
        vec!["line 11: duplicate entry for check `tests` and key `suite::old`".to_string()]
    );
}

/// The registry writer's author, as `flaky_writer` makes it.
fn writer_author() -> bongos_work_model::Author {
    bongos_work_model::Author::workflow(crate::flaky_writer::WRITER)
}

// The writer's change of entries alone is approved; the proof is the landing check's to read.
#[test]
fn the_writer_scope_approves_the_writer_changing_only_entries_of_the_registry() {
    use crate::flaky_guard::writer_opinion;
    use bongos_project_repo::ApprovalOpinion;

    let paths = [flaky::REGISTRY_PATH];
    let added = with_new();
    for (master, change) in [(MASTER, added.as_str()), (MASTER, EMPTY)] {
        assert!(
            matches!(
                writer_opinion(&writer_author(), &paths, Some(master), Some(change)),
                ApprovalOpinion::Approve(_)
            ),
            "{change}"
        );
    }
}

// Anything else by the writer waits for a person: another file, a change of `[registry]`, no
// entry changed.
#[test]
fn the_writer_scope_holds_the_writer_changing_anything_else() {
    use crate::flaky_guard::writer_opinion;
    use bongos_project_repo::ApprovalOpinion;

    let registry = [flaky::REGISTRY_PATH];
    let added = with_new();
    let needs = |opinion: ApprovalOpinion| matches!(opinion, ApprovalOpinion::NeedsPerson(_));
    assert!(needs(writer_opinion(
        &writer_author(),
        &[flaky::REGISTRY_PATH, "project.toml"],
        Some(MASTER),
        Some(&added),
    )));
    assert!(needs(writer_opinion(
        &writer_author(),
        &[],
        Some(MASTER),
        Some(MASTER)
    )));
    let requeued = MASTER.replace("queue = \"fixes\"", "queue = \"other\"");
    assert!(needs(writer_opinion(
        &writer_author(),
        &registry,
        Some(MASTER),
        Some(&requeued),
    )));
    assert!(needs(writer_opinion(
        &writer_author(),
        &registry,
        Some(MASTER),
        Some(MASTER),
    )));
}

// Any other author gets no opinion: a run's change, another workflow, an agent, a person.
#[test]
fn the_writer_scope_has_no_opinion_of_other_authors() {
    use crate::flaky_guard::writer_opinion;
    use bongos_project_repo::ApprovalOpinion;
    use bongos_work_model::Author;

    let paths = [flaky::REGISTRY_PATH];
    let added = with_new();
    let mut by_run = writer_author();
    by_run.run = Some("01900000-0000-7000-8000-000000000001".to_string());
    let person = bongos_work_model::commands::Context::at_keyboard(
        bongos_work_model::PersonAtKeyboard::for_test(),
    )
    .author;
    for author in [
        by_run,
        Author::workflow("planner"),
        Author::agent(crate::flaky_writer::WRITER),
        person,
    ] {
        assert_eq!(
            writer_opinion(&author, &paths, Some(MASTER), Some(&added)),
            ApprovalOpinion::NoOpinion,
            "{author:?}"
        );
    }
}

/// The guard is registered whatever the setting says at startup: with it off at registration and
/// on at run time, a job's landed edit of the registry is refused.
#[gpui::test]
fn the_guard_is_registered_with_the_setting_off_and_refuses_a_forged_edit_once_on(
    cx: &mut gpui::TestAppContext,
) {
    use ::settings::{Settings as _, SettingsStore};
    use gpui::BorrowAppContext as _;

    // The world only supplies an engine; the project the changes land in is a fresh one, whose
    // master holds nothing an outside change put there.
    let world = World::new(cx, false);
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let person = person();
    let copy = new_copy(&repo, "amber-otter-0001", &person);
    write_definition(&copy, flaky::REGISTRY_PATH, MASTER);
    let set = |cx: &mut gpui::App, on: bool| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().flaky_registry = Some(on);
            });
        });
    };
    cx.update(|cx| {
        set(cx, false);
        assert!(!crate::settings::TaskChecksSettings::get_global(cx).flaky_registry);
        crate::definitions::register(cx);
        crate::flaky_guard::register(&world.engine, cx);
        repo.use_registered_checks(cx);
        set(cx, true);
    });
    // A person may put the registry on master.
    let landed = land(&repo, &copy, &person);
    assert!(
        matches!(landed, bongos_project_repo::LandingResult::Landed { .. }),
        "{landed:?}"
    );
    let author = bongos_work_model::Author::workflow("sneaky");
    let copy = new_copy(&repo, "amber-otter-0002", &author);
    write_definition(
        &copy,
        flaky::REGISTRY_PATH,
        &MASTER.replace("queue = \"fixes\"", "queue = \"elsewhere\""),
    );
    // The checks only: a job's change would otherwise wait for an approval.
    let checked = block_on(repo.land_as_person(
        &copy.change_id,
        bongos_project_repo::LandRequest {
            meta: bongos_project_repo_model::ChangeMeta::new("check it", author),
            mode: bongos_project_repo::LandMode::CheckOnly,
        },
        crate::test_support::keyboard(),
        crate::test_support::start(),
    ))
    .unwrap();
    let shown = format!("{checked:?}");
    assert!(shown.contains("a job may not change [registry]"), "{shown}");
}
