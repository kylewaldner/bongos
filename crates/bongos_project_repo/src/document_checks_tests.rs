use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::documents::TaskFolder;
use bongos_project_repo_model::{Author, ChangeMeta, ChangeSummary};
use bongos_work_model::ProjectFile;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::check_fakes::FakeCheck;
use crate::document_checks::{DocumentConfined, DocumentUnchanged, unchanged_outcome};
use crate::landing_checks::{CheckInput, LandingCheck};
use crate::test_support::{
    fixture_project, land, land_as, landed, main_commit, new_copy, request, run_git, start,
    write_definition,
};
use crate::{
    CheckOutcome, CheckPhase, CommitId, DOCUMENT_CONFINED_CHECK, DOCUMENT_UNCHANGED_CHECK,
    LandingResult, LiveFacts, TreeId,
};

/// The document the tests write, relative to `definitions/`.
const NOTES: &str = "tasks/backfill/documents/notes.md";
/// The same document from the repository root.
const NOTES_PATH: &str = "definitions/tasks/backfill/documents/notes.md";

fn author() -> Author {
    Author::agent("chat 1")
}

fn backfill() -> TaskFolder {
    TaskFolder::new("tasks/backfill").unwrap()
}

/// Ten numbered lines, with line `edited` (from 1) replaced by `text`.
fn notes_with(edits: &[(usize, &str)]) -> String {
    (1..=10)
        .map(|line| {
            edits
                .iter()
                .find(|(edited, _)| *edited == line)
                .map_or_else(|| format!("line {line}\n"), |(_, text)| format!("{text}\n"))
        })
        .collect()
}

fn refusals(result: LandingResult) -> Vec<String> {
    match result {
        LandingResult::Refused { reasons } => reasons,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn message_of(repo: &crate::ProjectRepo, commit: &str) -> String {
    run_git(repo, &["log", "-1", "--format=%B", commit])
}

/// Lands the notes on main through a change without a document write; returns main.
fn land_notes(repo: &crate::ProjectRepo, name: &str, text: &str) -> String {
    let copy = new_copy(repo, name, &author());
    write_definition(&copy, NOTES, text);
    landed(land(repo, &copy, &author()))
}

#[test]
fn a_new_document_absent_at_base_and_at_main_lands_with_its_trailers() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &author());
    write_definition(&copy, NOTES, "first notes\n");
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
        .unwrap();

    let commit = landed(land(&repo, &copy, &author()));
    assert_eq!(main_commit(&repo), commit);
    let message = message_of(&repo, &commit);
    assert!(
        message.contains("Bongos-Document-Write: tasks/backfill\n"),
        "{message}"
    );
    assert!(
        message.contains(&format!("Bongos-Document-Base: {base}")),
        "{message}"
    );
    let results = repo.check_results(&copy.change_id).unwrap();
    for name in [DOCUMENT_CONFINED_CHECK, DOCUMENT_UNCHANGED_CHECK] {
        assert!(
            results
                .iter()
                .any(|result| result.check == name && result.outcome == CheckOutcome::Pass),
            "{name}: {results:?}"
        );
    }
}

#[test]
fn a_document_changed_on_main_since_the_base_is_refused_as_document_changed() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_notes(&repo, "amber-otter-0001", &notes_with(&[]));
    let copy = new_copy(&repo, "calm-heron-0002", &author());
    write_definition(&copy, NOTES, &notes_with(&[(10, "the run's line")]));
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base))
        .unwrap();
    // Someone else edits another line of the document on main meanwhile.
    let moved = land_notes(
        &repo,
        "quiet-finch-0003",
        &notes_with(&[(1, "another line")]),
    );

    let reasons = refusals(land(&repo, &copy, &author()));
    assert_eq!(
        reasons,
        vec![format!(
            "{DOCUMENT_UNCHANGED_CHECK}: DOCUMENT_CHANGED: {NOTES_PATH} changed since this run \
             read it; rerun to build on the newer version"
        )]
    );
    assert_eq!(main_commit(&repo), moved);
}

#[test]
fn a_document_write_touching_a_file_outside_its_folder_is_refused_by_document_confined() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &author());
    write_definition(&copy, NOTES, "notes\n");
    write_definition(&copy, "tasks/report/documents/stray.md", "stray\n");
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
        .unwrap();

    let reasons = refusals(land(&repo, &copy, &author()));
    assert_eq!(
        reasons,
        vec![format!(
            "{DOCUMENT_CONFINED_CHECK}: definitions/tasks/report/documents/stray.md is outside \
             definitions/tasks/backfill/documents/; a document write changes only that folder"
        )]
    );
    assert_eq!(main_commit(&repo), base);
}

/// The input of a check on the change `tree` against `master`, without a document write.
fn plain_input<'a>(
    repo: &'a crate::ProjectRepo,
    project: &'a ProjectFile,
    summary: &'a ChangeSummary,
    meta: &'a ChangeMeta,
    live: &'a LiveFacts,
    master: &str,
    tree: &str,
) -> CheckInput<'a> {
    let root = Path::new(&repo.location().repository);
    CheckInput {
        project,
        master: CommitId(master.to_string()),
        tree: TreeId(tree.to_string()),
        root,
        master_root: root,
        summary,
        meta,
        live,
        timer: Arc::new(|_| async {}.boxed()),
        changed: &[],
        document: None,
        git: repo.git(),
        repository: &repo.location().repository,
    }
}

#[test]
fn a_change_without_a_document_write_passes_both_checks_untouched() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let copy = new_copy(&repo, "amber-otter-0001", &author());
    write_definition(&copy, NOTES, "notes\n");
    write_definition(&copy, "tasks/report/documents/other.md", "other\n");
    // A caller's own document trailers are never taken as a document write.
    let mut ask = request("land it", &author());
    ask.meta.body = "Bongos-Document-Write: tasks/report\nBongos-Document-Base: 0000".to_string();

    let commit = landed(block_on(land_as(&repo, &copy.change_id, ask, start())).unwrap());
    let message = message_of(&repo, &commit);
    assert!(!message.contains("Bongos-Document-"), "{message}");
    let results = repo.check_results(&copy.change_id).unwrap();
    assert!(
        results
            .iter()
            .all(|result| result.check != DOCUMENT_CONFINED_CHECK
                && result.check != DOCUMENT_UNCHANGED_CHECK),
        "{results:?}"
    );

    // Run directly on a change without a document write, both pass.
    let project = ProjectFile::new("");
    let summary = ChangeSummary::default();
    let meta = ChangeMeta::new("plain", author());
    let live = LiveFacts::from_states(BTreeMap::new());
    let tree = run_git(&repo, &["rev-parse", "main^{tree}"]);
    let checks: [Arc<dyn LandingCheck>; 2] =
        [Arc::new(DocumentConfined), Arc::new(DocumentUnchanged)];
    for check in checks {
        let input = plain_input(&repo, &project, &summary, &meta, &live, &commit, &tree);
        assert_eq!(
            block_on(check.run(input)),
            CheckOutcome::Pass,
            "{}",
            check.name()
        );
    }
}

#[test]
fn a_failed_read_of_main_fails_closed_with_no_verdict() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_notes(&repo, "amber-otter-0001", &notes_with(&[]));
    let unreadable = "0".repeat(40);

    let outcome = block_on(unchanged_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        unreadable,
        base.clone(),
        vec![NOTES_PATH.to_string()],
    ));
    assert!(
        matches!(&outcome, CheckOutcome::NoVerdict { reason, .. } if reason.contains("land again")),
        "{outcome:?}"
    );
    // The same read of a readable main passes.
    let outcome = block_on(unchanged_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        base.clone(),
        base,
        vec![NOTES_PATH.to_string()],
    ));
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn the_second_of_two_document_writes_on_one_path_is_refused_after_its_rebase() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_notes(&repo, "amber-otter-0001", &notes_with(&[]));
    // Holds the second write's landing before the queue while the first lands.
    let slow = Arc::new(FakeCheck::new("slow", CheckPhase::BeforeQueue));
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    *slow.gate.lock() = Some((started_tx, release_rx));
    repo.add_landing_check(slow);
    let first = new_copy(&repo, "calm-heron-0002", &author());
    let second = new_copy(&repo, "quiet-finch-0003", &author());
    write_definition(&first, NOTES, &notes_with(&[(1, "the first run's line")]));
    write_definition(
        &second,
        NOTES,
        &notes_with(&[(10, "the second run's line")]),
    );
    for copy in [&first, &second] {
        repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
            .unwrap();
    }

    let land_second = land_as(
        &repo,
        &second.change_id,
        request("second", &author()),
        start(),
    );
    let land_first = async {
        started_rx.await.unwrap();
        let result = land_as(
            &repo,
            &first.change_id,
            request("first", &author()),
            start(),
        )
        .await;
        release_tx.send(()).unwrap();
        result
    };
    let (second_result, first_result) = block_on(async { futures::join!(land_second, land_first) });
    let first_commit = landed(first_result.unwrap());
    let reasons = refusals(second_result.unwrap());
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(
        reasons[0].starts_with(&format!(
            "{DOCUMENT_UNCHANGED_CHECK}: DOCUMENT_CHANGED: {NOTES_PATH} changed"
        )),
        "{reasons:?}"
    );
    assert_eq!(main_commit(&repo), first_commit);
}
