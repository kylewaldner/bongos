use bongos_project_repo_model::records::{LogName, MAX_LINE_LIMIT, MAX_LOGS, RecordLine};
use bongos_project_repo_model::{Author, AuthorKind};
use chrono::Duration;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::record_checks::{
    RecordAppend, WrittenFile, by_append_outcome, confined_outcome, confined_stamp,
    unchanged_outcome,
};
use crate::test_support::{
    fixture_project, land, landed, main_commit, new_copy, person, run_git, start, write_definition,
};
use crate::{
    CheckOutcome, CommitId, LandingResult, RECORD_CONFINED_CHECK, RECORD_UNCHANGED_CHECK,
    RECORDS_BY_APPEND_CHECK,
};

/// The log the tests append to.
const LOG: &str = "builds";
/// Its older segment, relative to `definitions/`.
const OLD: &str = "records/builds/2026-02-27.jsonl";
/// Its segment of the day before the fixed test time, relative to `definitions/`.
const DAY: &str = "records/builds/2026-02-28.jsonl";
/// Its segment of the fixed test time's day, relative to `definitions/`.
const TODAY: &str = "records/builds/2026-03-01.jsonl";

fn root_path(relative: &str) -> String {
    format!("definitions/{relative}")
}

fn workflow() -> Author {
    Author::workflow("records run")
}

fn builds() -> LogName {
    LogName::parse(LOG).unwrap()
}

/// The line of record `seq`, appended `seq` minutes after the fixed test time.
fn line(seq: u64) -> String {
    let record = RecordLine {
        seq,
        at: start() + Duration::minutes(seq as i64),
        id: format!("r{seq}"),
        fields: serde_json::Map::new(),
    };
    format!("{}\n", record.encode())
}

/// The lines of records `seqs`, in order.
fn lines(seqs: impl IntoIterator<Item = u64>) -> String {
    seqs.into_iter().map(line).collect()
}

fn refusals(result: LandingResult) -> Vec<String> {
    match result {
        LandingResult::Refused { reasons } => reasons.iter().map(ToString::to_string).collect(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Lands `files` (relative to `definitions/`) on main as a person, who may edit the logs by
/// hand; returns main.
fn land_by_hand(repo: &crate::ProjectRepo, name: &str, files: &[(&str, &str)]) -> String {
    let copy = new_copy(repo, name, &person());
    for (path, text) in files {
        write_definition(&copy, path, text);
    }
    landed(land(repo, &copy, &person()))
}

/// Records that `copy` appends record `id` to `builds`, read at `base`, pruning `prune`.
fn record(
    repo: &crate::ProjectRepo,
    copy: &crate::WorkingCopy,
    base: &str,
    id: &str,
    prune: &[&str],
) {
    let prune: Vec<String> = prune.iter().map(|path| root_path(path)).collect();
    repo.record_record_append(
        &copy.change_id,
        &builds(),
        &CommitId(base.to_string()),
        id,
        &prune,
    )
    .unwrap();
}

fn append_at(base: &str, id: &str, prune: &[&str]) -> RecordAppend {
    RecordAppend {
        name: LOG.to_string(),
        base: base.to_string(),
        id: id.to_string(),
        prune: prune.iter().map(|path| root_path(path)).collect(),
    }
}

fn written(relative: &str, text: &str) -> WrittenFile {
    WrittenFile {
        path: root_path(relative),
        mode: Some("100644".to_string()),
        bytes: Some(text.as_bytes().to_vec()),
    }
}

fn removed(relative: &str) -> WrittenFile {
    WrittenFile {
        path: root_path(relative),
        mode: None,
        bytes: None,
    }
}

/// `record-confined` run directly on `files` against `main`.
fn confined(
    repo: &crate::ProjectRepo,
    main: &str,
    append: RecordAppend,
    files: Vec<WrittenFile>,
) -> CheckOutcome {
    block_on(confined_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        main.to_string(),
        append,
        files,
    ))
}

fn failure(outcome: CheckOutcome) -> String {
    match outcome {
        CheckOutcome::Fail { message, .. } => message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_new_log_absent_at_base_and_at_main_lands() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &workflow());
    write_definition(&copy, TODAY, &line(1));
    record(&repo, &copy, &base, "r1", &[]);

    let commit = landed(land(&repo, &copy, &workflow()));
    assert_eq!(main_commit(&repo), commit);
    let results = repo.check_results(&copy.change_id).unwrap();
    for name in [
        RECORD_CONFINED_CHECK,
        RECORD_UNCHANGED_CHECK,
        RECORDS_BY_APPEND_CHECK,
    ] {
        assert!(
            results
                .iter()
                .any(|result| result.check == name && result.outcome == CheckOutcome::Pass),
            "{name}: {results:?}"
        );
    }
}

#[test]
fn the_log_past_the_cap_is_refused_naming_the_cap() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let full: Vec<(String, String)> = (1..=MAX_LOGS)
        .map(|n| (format!("records/log-{n}/2026-03-01.jsonl"), line(1)))
        .collect();
    let files: Vec<(&str, &str)> = full
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let base = land_by_hand(&repo, "amber-otter-0001", &files);

    // An append to a log that exists still lands at the cap.
    let copy = new_copy(&repo, "calm-heron-0002", &workflow());
    write_definition(&copy, "records/log-1/2026-03-01.jsonl", &lines([1, 2]));
    repo.record_record_append(
        &copy.change_id,
        &LogName::parse("log-1").unwrap(),
        &CommitId(base),
        "r2",
        &[],
    )
    .unwrap();
    let base = landed(land(&repo, &copy, &workflow()));

    let copy = new_copy(&repo, "quiet-finch-0003", &workflow());
    write_definition(&copy, TODAY, &line(1));
    record(&repo, &copy, &base, "r1", &[]);
    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORD_CONFINED_CHECK}: creating log {LOG} would make {} logs; a project has at \
             most {MAX_LOGS} logs",
            MAX_LOGS + 1
        )]
    );
    assert_eq!(main_commit(&repo), base);
}

#[test]
fn a_change_to_the_same_segment_on_main_since_the_base_is_refused_as_record_changed() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(TODAY, &line(1))]);
    let moved = land_by_hand(&repo, "calm-heron-0002", &[(TODAY, &lines([1, 2]))]);
    // Built on the newer main, but recorded as read at the older one: only the compare-and-swap
    // tells them apart.
    let copy = new_copy(&repo, "quiet-finch-0003", &workflow());
    write_definition(&copy, TODAY, &lines([1, 2, 3]));
    record(&repo, &copy, &base, "r3", &[]);

    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORD_UNCHANGED_CHECK}: RECORD_CHANGED: log {LOG} changed on main since this \
             append read it; append again on the newer version"
        )]
    );
    assert_eq!(main_commit(&repo), moved);
}

#[test]
fn a_change_to_another_segment_of_the_log_on_main_is_refused_as_record_changed() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(DAY, &line(1))]);
    let copy = new_copy(&repo, "calm-heron-0002", &workflow());
    write_definition(&copy, TODAY, &line(2));
    record(&repo, &copy, &base, "r2", &[]);
    // Someone edits the older segment by hand meanwhile; the rebase is clean.
    let moved = land_by_hand(&repo, "quiet-finch-0003", &[(DAY, &lines([1, 5]))]);

    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORD_UNCHANGED_CHECK}: RECORD_CHANGED: log {LOG} changed on main since this \
             append read it; append again on the newer version"
        )]
    );
    assert_eq!(main_commit(&repo), moved);
}

#[test]
fn editing_truncating_or_adding_two_lines_is_refused_by_record_confined() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let main = land_by_hand(&repo, "amber-otter-0001", &[(TODAY, &lines([1, 2]))]);
    let append = || append_at(&main, "r3", &[]);

    let edited = lines([1, 2]).replace("\"r1\"", "\"r9\"") + &line(3);
    let message = failure(confined(
        &repo,
        &main,
        append(),
        vec![written(TODAY, &edited)],
    ));
    assert!(
        message.contains("the lines already in the segment changed"),
        "{message}"
    );
    let message = failure(confined(
        &repo,
        &main,
        append(),
        vec![written(TODAY, &line(1))],
    ));
    assert!(
        message.contains("the lines already in the segment changed"),
        "{message}"
    );
    let message = failure(confined(
        &repo,
        &main,
        append(),
        vec![written(TODAY, &lines([1, 2, 3, 4]))],
    ));
    assert!(
        message.contains("more than one line was added"),
        "{message}"
    );
    let message = failure(confined(
        &repo,
        &main,
        append(),
        vec![written(TODAY, &(lines([1, 2]) + "not json\n"))],
    ));
    assert!(message.contains(TODAY), "{message}");
    let message = failure(confined(
        &repo,
        &main,
        append_at(&main, "other", &[]),
        vec![written(TODAY, &lines([1, 2, 3]))],
    ));
    assert!(message.contains("not the recorded \"other\""), "{message}");
    // One more well-formed line of the recorded record passes.
    assert_eq!(
        confined(
            &repo,
            &main,
            append(),
            vec![written(TODAY, &lines([1, 2, 3]))]
        ),
        CheckOutcome::Pass
    );

    // The same refusal through a landing: an edit of an earlier line never lands.
    let copy = new_copy(&repo, "calm-heron-0002", &workflow());
    write_definition(&copy, TODAY, &edited);
    record(&repo, &copy, &main, "r3", &[]);
    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(
        reasons[0].starts_with(&format!("{RECORD_CONFINED_CHECK}: definitions/{TODAY}: ")),
        "{reasons:?}"
    );
    assert_eq!(main_commit(&repo), main);
}

#[test]
fn deleting_a_segment_outside_the_prune_list_or_the_newest_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let main = land_by_hand(
        &repo,
        "amber-otter-0001",
        &[(OLD, &line(1)), (DAY, &line(2))],
    );
    let append = lines([3]);

    // The older segment, not in the prune list.
    let message = failure(confined(
        &repo,
        &main,
        append_at(&main, "r3", &[]),
        vec![removed(OLD), written(TODAY, &append)],
    ));
    assert!(
        message.contains(&format!(
            "definitions/{OLD} is deleted, but the record append prunes only nothing"
        )),
        "{message}"
    );
    // Main's newest segment, even when the prune list names it.
    let message = failure(confined(
        &repo,
        &main,
        append_at(&main, "r3", &[DAY]),
        vec![removed(DAY), written(TODAY, &append)],
    ));
    assert!(
        message.contains(&format!(
            "definitions/{DAY} is the newest segment of log {LOG}"
        )),
        "{message}"
    );
    // Writing an older segment than the newest.
    let message = failure(confined(
        &repo,
        &main,
        append_at(&main, "r3", &[]),
        vec![written(OLD, &(line(1) + &append))],
    ));
    assert!(message.contains("is not the newest segment"), "{message}");
    // A pruned segment, with the append to the newest, passes.
    assert_eq!(
        confined(
            &repo,
            &main,
            append_at(&main, "r3", &[OLD]),
            vec![removed(OLD), written(TODAY, &append)],
        ),
        CheckOutcome::Pass
    );

    // Through a landing, the pruned one goes and the append lands.
    let copy = new_copy(&repo, "calm-heron-0002", &workflow());
    std::fs::remove_file(copy.path.join("definitions").join(OLD)).unwrap();
    write_definition(&copy, TODAY, &append);
    record(&repo, &copy, &main, "r3", &[OLD]);
    landed(land(&repo, &copy, &workflow()));
    let listed = run_git(
        &repo,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            "main",
            "definitions/records",
        ],
    );
    assert_eq!(
        listed.lines().collect::<Vec<_>>(),
        vec![root_path(DAY), root_path(TODAY)]
    );
}

#[test]
fn a_persons_change_to_the_logs_passes_and_a_workflows_without_a_record_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let by_hand = new_copy(&repo, "amber-otter-0001", &person());
    write_definition(&by_hand, TODAY, &line(1));
    let base = landed(land(&repo, &by_hand, &person()));
    let results = repo.check_results(&by_hand.change_id).unwrap();
    assert!(
        results
            .iter()
            .any(|result| result.check == RECORDS_BY_APPEND_CHECK
                && result.outcome == CheckOutcome::Pass),
        "{results:?}"
    );
    assert!(
        results
            .iter()
            .all(|result| result.check != RECORD_CONFINED_CHECK),
        "{results:?}"
    );

    let copy = new_copy(&repo, "calm-heron-0002", &workflow());
    write_definition(&copy, TODAY, &lines([1, 2]));
    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORDS_BY_APPEND_CHECK}: a workflow changes definitions/records/ only by \
             appending a record; only a person edits the logs by hand"
        )]
    );
    assert_eq!(main_commit(&repo), base);

    // The verdict alone: only a person, a recorded append, or a change elsewhere passes.
    let paths = [root_path(TODAY)];
    let paths = || paths.iter().map(String::as_str);
    assert_eq!(
        by_append_outcome(false, AuthorKind::Person, paths()),
        CheckOutcome::Pass
    );
    assert_eq!(
        by_append_outcome(true, AuthorKind::Workflow, paths()),
        CheckOutcome::Pass
    );
    assert_eq!(
        by_append_outcome(false, AuthorKind::Agent, ["definitions/plan.md"]),
        CheckOutcome::Pass
    );
    for kind in [
        AuthorKind::Agent,
        AuthorKind::Workflow,
        AuthorKind::Healer,
        AuthorKind::Unattributed,
    ] {
        assert!(
            matches!(
                by_append_outcome(false, kind, paths()),
                CheckOutcome::Fail { .. }
            ),
            "{kind:?}"
        );
    }
}

#[test]
fn a_failed_read_of_main_fails_closed_with_no_verdict() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(TODAY, &line(1))]);
    let unreadable = "0".repeat(40);
    let no_verdict = |outcome: &CheckOutcome| matches!(outcome, CheckOutcome::NoVerdict { reason, .. } if reason.contains("land again"));

    let outcome = block_on(unchanged_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        unreadable.clone(),
        base.clone(),
        vec![LOG.to_string()],
    ));
    assert!(no_verdict(&outcome), "{outcome:?}");
    let outcome = confined(
        &repo,
        &unreadable,
        append_at(&base, "r2", &[]),
        vec![written(TODAY, &lines([1, 2]))],
    );
    assert!(no_verdict(&outcome), "{outcome:?}");

    // The same reads of a readable main pass.
    let outcome = block_on(unchanged_outcome(
        repo.git().clone(),
        repo.location().repository.clone(),
        base.clone(),
        base.clone(),
        vec![LOG.to_string()],
    ));
    assert_eq!(outcome, CheckOutcome::Pass);
    let outcome = confined(
        &repo,
        &base,
        append_at(&base, "r2", &[]),
        vec![written(TODAY, &lines([1, 2]))],
    );
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn the_second_of_two_appends_from_one_base_is_refused_after_its_rebase() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(DAY, &line(1))]);
    let first = new_copy(&repo, "calm-heron-0002", &workflow());
    let second = new_copy(&repo, "quiet-finch-0003", &workflow());
    write_definition(&first, DAY, &lines([1, 2]));
    // Another segment, so the rebase onto the first is clean and only the checks judge it.
    write_definition(&second, TODAY, &line(2));
    record(&repo, &first, &base, "r2", &[]);
    record(&repo, &second, &base, "r2", &[]);

    let first_commit = landed(land(&repo, &first, &workflow()));
    let reasons = refusals(land(&repo, &second, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORD_UNCHANGED_CHECK}: RECORD_CHANGED: log {LOG} changed on main since this \
             append read it; append again on the newer version"
        )]
    );
    assert_eq!(main_commit(&repo), first_commit);
}

/// The line of record `seq` whose encoded form is `size` bytes (without its newline) or a little
/// more, with a newline.
fn big_line(seq: u64, size: usize) -> String {
    let mut fields = serde_json::Map::new();
    fields.insert("k".to_string(), serde_json::json!("x".repeat(size)));
    let record = RecordLine {
        seq,
        at: start() + Duration::minutes(seq as i64),
        id: format!("r{seq}"),
        fields,
    };
    format!("{}\n", record.encode())
}

#[test]
fn a_large_append_is_accepted_up_to_the_largest_line() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(DAY, &line(1))]);
    let large = big_line(2, 100 * 1024);
    assert!(large.len() > 100 * 1024);
    let outcome = confined(
        &repo,
        &base,
        append_at(&base, "r2", &[]),
        vec![written(DAY, &(line(1) + &large))],
    );
    assert_eq!(outcome, CheckOutcome::Pass);
    // A log with no segment yet takes a large first record of the day.
    let outcome = confined(
        &repo,
        &base,
        append_at(&base, "r2", &[]),
        vec![written(TODAY, &big_line(2, 100 * 1024))],
    );
    assert_eq!(outcome, CheckOutcome::Pass);

    let too_long = big_line(2, MAX_LINE_LIMIT);
    assert!(too_long.len() - 1 > MAX_LINE_LIMIT);
    let message = failure(confined(
        &repo,
        &base,
        append_at(&base, "r2", &[]),
        vec![written(DAY, &(line(1) + &too_long))],
    ));
    assert!(
        message.contains(&format!("limit {MAX_LINE_LIMIT}")),
        "{message}"
    );
}

#[test]
fn two_large_lines_added_at_once_are_still_refused() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(TODAY, &line(1))]);
    let both = line(1) + &big_line(2, 50 * 1024) + &big_line(3, 50 * 1024);
    let message = failure(confined(
        &repo,
        &base,
        append_at(&base, "r3", &[]),
        vec![written(TODAY, &both)],
    ));
    assert!(
        message.contains("more than one line was added"),
        "{message}"
    );
}

#[test]
fn the_second_of_two_large_appends_from_one_base_is_refused_as_record_changed() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let base = land_by_hand(&repo, "amber-otter-0001", &[(DAY, &line(1))]);
    let first = new_copy(&repo, "calm-heron-0002", &workflow());
    let second = new_copy(&repo, "quiet-finch-0003", &workflow());
    write_definition(&first, DAY, &(line(1) + &big_line(2, 100 * 1024)));
    write_definition(&second, TODAY, &big_line(2, 100 * 1024));
    record(&repo, &first, &base, "r2", &[]);
    record(&repo, &second, &base, "r2", &[]);

    let first_commit = landed(land(&repo, &first, &workflow()));
    let reasons = refusals(land(&repo, &second, &workflow()));
    assert_eq!(
        reasons,
        vec![format!(
            "{RECORD_UNCHANGED_CHECK}: RECORD_CHANGED: log {LOG} changed on main since this \
             append read it; append again on the newer version"
        )]
    );
    assert_eq!(main_commit(&repo), first_commit);
}

#[test]
fn recording_again_replaces_the_append_of_the_change() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let stale = land_by_hand(&repo, "amber-otter-0001", &[(DAY, &line(1))]);
    let base = land_by_hand(&repo, "calm-heron-0002", &[(DAY, &lines([1, 2]))]);
    let copy = new_copy(&repo, "quiet-finch-0003", &workflow());
    write_definition(&copy, DAY, &lines([1, 2, 3]));
    // A first record from an older read, as a crash before landing would leave it.
    record(&repo, &copy, &stale, "r9", &[OLD]);
    record(&repo, &copy, &base, "r3", &[]);

    assert_eq!(
        repo.record_append(&copy.change_id).unwrap(),
        Some(append_at(&base, "r3", &[]))
    );
    let commit = landed(land(&repo, &copy, &workflow()));
    assert_eq!(main_commit(&repo), commit);
    // A landed change's append is fixed.
    let error = repo
        .record_record_append(&copy.change_id, &builds(), &CommitId(base), "r4", &[])
        .unwrap_err();
    assert!(format!("{error:#}").contains("is Landed"), "{error:#}");
}

#[test]
fn a_landing_without_squashing_refuses_a_record_append() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_land_options(crate::LandOptions {
        squash: false,
        ..crate::LandOptions::default()
    });
    let base = main_commit(&repo);
    let copy = new_copy(&repo, "amber-otter-0001", &workflow());
    write_definition(&copy, TODAY, &line(1));
    record(&repo, &copy, &base, "r1", &[]);

    let reasons = refusals(land(&repo, &copy, &workflow()));
    assert_eq!(
        reasons,
        vec![
            "a record append lands only as one squashed commit, the one its checks judged, and \
             this project lands without squashing"
                .to_string()
        ]
    );
    assert_eq!(main_commit(&repo), base);
}

#[test]
fn a_non_person_change_adding_the_records_path_itself_is_refused_by_records_by_append() {
    for kind in [AuthorKind::Agent, AuthorKind::Workflow] {
        assert!(
            matches!(
                by_append_outcome(false, kind, ["definitions/records"]),
                CheckOutcome::Fail { .. }
            ),
            "{kind:?}"
        );
    }
    assert_eq!(
        by_append_outcome(false, AuthorKind::Person, ["definitions/records"]),
        CheckOutcome::Pass
    );
    // A neighbor with the same prefix is not the records folder.
    assert_eq!(
        by_append_outcome(false, AuthorKind::Agent, ["definitions/records-old"]),
        CheckOutcome::Pass
    );
}

#[test]
fn the_record_confined_stamp_changes_with_the_prune_list() {
    let full = append_at("b", "r1", &[OLD, DAY]);
    let smaller = append_at("b", "r1", &[OLD]);
    let none = append_at("b", "r1", &[]);
    let stamps = [
        confined_stamp("t", "m", Some(&full)),
        confined_stamp("t", "m", Some(&smaller)),
        confined_stamp("t", "m", Some(&none)),
        confined_stamp("t", "m", None),
    ];
    for (index, stamp) in stamps.iter().enumerate() {
        for other in &stamps[index + 1..] {
            assert_ne!(stamp, other);
        }
    }
    assert_eq!(stamps[0], confined_stamp("t", "m", Some(&full)));
}
