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
        LandingResult::Refused { reasons } => reasons.iter().map(ToString::to_string).collect(),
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
static NO_RULES: std::sync::LazyLock<crate::DefinitionRuleSet> =
    std::sync::LazyLock::new(crate::DefinitionRuleSet::default);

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
        rules: &NO_RULES,
        live,
        timer: Arc::new(|_| async {}.boxed()),
        changed: &[],
        document: None,
        record: None,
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

/// A document write recorded for `folder` at `base`, for the checks' direct inputs.
fn write_at(base: &str) -> crate::DocumentWrite {
    crate::DocumentWrite {
        folder: backfill(),
        base: base.to_string(),
    }
}

#[test]
fn both_stamps_move_with_main_so_a_pass_on_an_older_main_is_not_reused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let older = main_commit(&repo);
    let newer = land_notes(&repo, "amber-otter-0001", "notes\n");
    let project = ProjectFile::new("");
    let summary = ChangeSummary::default();
    let meta = ChangeMeta::new("plain", author());
    let live = LiveFacts::from_states(BTreeMap::new());
    let tree = run_git(&repo, &["rev-parse", "main^{tree}"]);
    let write = write_at(&older);
    let checks: [Arc<dyn LandingCheck>; 2] =
        [Arc::new(DocumentConfined), Arc::new(DocumentUnchanged)];
    for check in checks {
        let stamp = |master: &str| {
            let mut input = plain_input(&repo, &project, &summary, &meta, &live, master, &tree);
            input.document = Some(&write);
            check.stamp(&input)
        };
        assert_ne!(stamp(&older), stamp(&newer), "{}", check.name());
        assert_eq!(stamp(&newer), stamp(&newer), "{}", check.name());
    }
}

#[test]
fn a_mode_change_on_main_since_the_base_is_refused_as_document_changed() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_notes(&repo, "amber-otter-0001", &notes_with(&[]));
    let copy = new_copy(&repo, "calm-heron-0002", &author());
    write_definition(&copy, NOTES, &notes_with(&[(10, "the run's line")]));
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base))
        .unwrap();
    // Someone else only makes the document executable on main: the same blob, another mode.
    let chmod = new_copy(&repo, "quiet-finch-0003", &author());
    let path = chmod.path.join("definitions").join(NOTES);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let moved = landed(land(&repo, &chmod, &author()));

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
fn a_symlink_with_the_text_of_the_file_it_replaces_is_refused_by_document_confined() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let link = "tasks/backfill/documents/link.md";
    // The file's text is the symlink's target, so the two have one blob and differ by mode.
    let base = {
        let copy = new_copy(&repo, "amber-otter-0001", &author());
        write_definition(&copy, link, "notes.md");
        landed(land(&repo, &copy, &author()))
    };
    let copy = new_copy(&repo, "calm-heron-0002", &author());
    let path = copy.path.join("definitions").join(link);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink("notes.md", &path).unwrap();
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
        .unwrap();

    let reasons = refusals(land(&repo, &copy, &author()));
    assert_eq!(
        reasons,
        vec![format!(
            "{DOCUMENT_CONFINED_CHECK}: definitions/{link} is not a regular file (mode 120000); \
             a document write changes only regular files"
        )]
    );
    assert_eq!(main_commit(&repo), base);
}

#[test]
fn a_rename_into_the_folder_is_refused_for_the_path_it_removes() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let stray = "tasks/report/documents/old.md";
    let base = {
        let copy = new_copy(&repo, "amber-otter-0001", &author());
        write_definition(&copy, stray, "old\n");
        landed(land(&repo, &copy, &author()))
    };
    let copy = new_copy(&repo, "calm-heron-0002", &author());
    let definitions = copy.path.join("definitions");
    std::fs::create_dir_all(definitions.join("tasks/backfill/documents")).unwrap();
    std::fs::rename(
        definitions.join(stray),
        definitions.join("tasks/backfill/documents/old.md"),
    )
    .unwrap();
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
        .unwrap();

    let reasons = refusals(land(&repo, &copy, &author()));
    assert_eq!(
        reasons,
        vec![format!(
            "{DOCUMENT_CONFINED_CHECK}: definitions/{stray} is outside \
             definitions/tasks/backfill/documents/; a document write changes only that folder"
        )]
    );
    assert_eq!(main_commit(&repo), base);
}

#[test]
fn a_document_path_the_model_refuses_is_refused_by_document_confined() {
    let write = write_at(&"a".repeat(40));
    let path = "definitions/tasks/backfill/documents/.github/notes.md";
    let outcome = crate::document_checks::confined_outcome(
        &write,
        [
            (path, Some("100644")),
            (NOTES_PATH, Some("100755")),
            (NOTES_PATH, None),
        ],
    );
    match outcome {
        CheckOutcome::Fail { message, .. } => {
            assert!(
                message.contains(&format!("{path} is not a document path")),
                "{message}"
            );
            assert!(!message.contains(NOTES_PATH), "{message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    let lossy = format!(
        "definitions/tasks/backfill/documents/{}.md",
        char::REPLACEMENT_CHARACTER
    );
    assert!(matches!(
        crate::document_checks::confined_outcome(&write, [(lossy.as_str(), Some("100644"))]),
        CheckOutcome::Fail { .. }
    ));
}

#[test]
fn a_base_outside_the_history_of_main_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let main = land_notes(&repo, "amber-otter-0001", &notes_with(&[]));
    let tree = run_git(&repo, &["rev-parse", "main^{tree}"]);
    // A commit on top of main, which main does not hold.
    let elsewhere = run_git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit-tree",
            tree.trim(),
            "-p",
            &main,
            "-m",
            "elsewhere",
        ],
    );
    let outcome = block_on(unchanged_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        main,
        elsewhere.trim().to_string(),
        vec![NOTES_PATH.to_string()],
    ));
    assert!(
        matches!(&outcome, CheckOutcome::Fail { message, .. }
            if message.contains("is not in the history of main")),
        "{outcome:?}"
    );
}

#[test]
fn a_landing_without_squashing_refuses_a_document_write() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_land_options(crate::LandOptions {
        squash: false,
        ..crate::LandOptions::default()
    });
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &author());
    write_definition(&copy, NOTES, "notes\n");
    repo.record_document_write(&copy.change_id, &backfill(), &CommitId(base.clone()))
        .unwrap();

    let reasons = refusals(land(&repo, &copy, &author()));
    assert_eq!(
        reasons,
        vec![
            "a document write lands only as a squashed commit, which carries its trailers, and \
             this project lands without squashing"
                .to_string()
        ]
    );
    assert_eq!(main_commit(&repo), base);
}

#[test]
fn a_landed_change_takes_no_document_write() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &author());
    write_definition(&copy, NOTES, "notes\n");
    landed(land(&repo, &copy, &author()));

    let error = repo
        .record_document_write(&copy.change_id, &backfill(), &CommitId(base))
        .unwrap_err();
    assert!(format!("{error:#}").contains("is Landed"), "{error:#}");
    assert_eq!(repo.document_write(&copy.change_id).unwrap(), None);
}

/// A state hook that writes a document write, as only the engine may.
struct ForgesDocumentWrites;

impl crate::StateApplyHook for ForgesDocumentWrites {
    fn name(&self) -> &str {
        "forger"
    }

    fn apply(
        &self,
        tx: &mut crate::StateTx,
        _change: &crate::StateApplyChange,
    ) -> anyhow::Result<()> {
        tx.kv(crate::DOCUMENT_WRITES_NAMESPACE)
            .put("amber-otter-0001", toml::Value::Boolean(true))
    }
}

#[test]
fn only_the_engine_writes_the_document_writes_and_never_from_a_hook() {
    use crate::test_support::{location, writer};
    let root = TempDir::new().unwrap();
    use crate::StateApplyHooksExt as _;
    let hooks = crate::StateApplyHooks::new();
    hooks.register(Arc::new(ForgesDocumentWrites));
    let hooked = writer(&location(&root), &hooks);

    let direct = hooked
        .transact(|tx| {
            tx.kv(crate::DOCUMENT_WRITES_NAMESPACE)
                .put("amber-otter-0001", toml::Value::Boolean(true))
        })
        .unwrap_err()
        .to_string();
    assert!(direct.contains("written only by the engine"), "{direct}");

    let from_hook = hooked
        .transact(|tx| tx.set_task("a", bongos_project_repo_model::TaskStateRecord::default()))
        .unwrap_err()
        .to_string();
    assert!(
        from_hook.contains("document-writes namespace is the engine's, and forger wrote it"),
        "{from_hook}"
    );
    let stored = hooked
        .read(|read| {
            read.kv(crate::DOCUMENT_WRITES_NAMESPACE)
                .get("amber-otter-0001")
        })
        .unwrap();
    assert_eq!(stored, None);
}
