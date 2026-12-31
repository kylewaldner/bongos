use bongos_checks_model::EvidenceRecord;
use bongos_checks_model::evidence::StartedBy;
use bongos_checks_model::flaky::Platform;
use bongos_checks_model::verdict::Verdict;
use tempfile::TempDir;

use crate::evidence_store::{
    DoneRecord, EVIDENCE_NAMESPACE, delete_done, delete_record, done_record, done_record_in,
    evidence_key, evidence_prefix, landing_key, landing_prefix, next_generation, put_done,
    record_key, scan_records, scan_records_in, scan_task_records, store_record, task_prefix,
};
use crate::test_support::{record, writer};

#[test]
fn keys_hold_the_task_tree_check_and_record_id() {
    let task = record("t1", "tree1", "tests", "r1");
    assert_eq!(record_key(&task), "t1/tree1/tests/r1");
    assert_eq!(
        evidence_key("t1", "tree1", "tests", "r1"),
        "t1/tree1/tests/r1"
    );
    assert_eq!(evidence_prefix("t1", "tree1", "tests"), "t1/tree1/tests/");
    assert_eq!(task_prefix("t1"), "t1/");

    let mut landing = record("t1", "tree1", "tests", "r2");
    landing.started_by = StartedBy::Landing {
        tree: "tree9".to_string(),
    };
    assert_eq!(record_key(&landing), "landing/tree9/tests/r2");
    assert_eq!(
        landing_key("tree9", "tests", "r2"),
        "landing/tree9/tests/r2"
    );
    assert_eq!(landing_prefix("tree9", "tests"), "landing/tree9/tests/");
}

#[test]
fn checks_a_record_round_trips_through_a_transaction_and_a_prefix_scan() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let first = record("t1", "tree1", "tests", "r1");
    let mut unfinished = record("t1", "tree1", "tests", "r2");
    unfinished.ended = None;
    unfinished.duration_ms = None;
    unfinished.verdict = Verdict::Fail;
    unfinished.failing = vec!["a_test".to_string()];
    let other_check = record("t1", "tree1", "tests-slow", "r3");
    let other_tree = record("t1", "tree2", "tests", "r4");
    let other_task = record("t2", "tree1", "tests", "r5");
    let mut landing = record("t1", "tree1", "tests", "r6");
    landing.started_by = StartedBy::Landing {
        tree: "tree1".to_string(),
    };

    writer
        .transact(|tx| {
            for record in [
                &first,
                &unfinished,
                &other_check,
                &other_tree,
                &other_task,
                &landing,
            ] {
                store_record(tx, record)?;
            }
            // The same transaction sees what it wrote.
            let seen = scan_records_in(tx, &evidence_prefix("t1", "tree1", "tests"))?;
            assert_eq!(seen, vec![first.clone(), unfinished.clone()]);
            Ok(())
        })
        .unwrap();

    writer
        .read(|read| {
            // One prefix scan is "the records of check C on tree T of task X", ordered by key;
            // a check whose name only starts the same, another tree, another task and a landing
            // run's record are not in it.
            let found = scan_records(read, &evidence_prefix("t1", "tree1", "tests"))?;
            assert_eq!(found, vec![first.clone(), unfinished.clone()]);
            assert!(!found[1].is_finished());
            assert_eq!(found[1].failing, vec!["a_test".to_string()]);

            // Ordered by key: "tests-slow" sorts before "tests/".
            let of_task = scan_records(read, &task_prefix("t1"))?;
            assert_eq!(
                of_task
                    .iter()
                    .map(|record| record.id.as_str())
                    .collect::<Vec<_>>(),
                ["r3", "r1", "r2", "r4"]
            );
            let of_landing = scan_records(read, &landing_prefix("tree1", "tests"))?;
            assert_eq!(of_landing, vec![landing.clone()]);
            Ok(())
        })
        .unwrap();
}

#[test]
fn checks_storing_again_replaces_the_record_and_delete_removes_it() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let mut running = record("t1", "tree1", "tests", "r1");
    running.ended = None;
    writer.transact(|tx| store_record(tx, &running)).unwrap();
    let finished = record("t1", "tree1", "tests", "r1");
    let key = writer.transact(|tx| store_record(tx, &finished)).unwrap();
    let prefix = evidence_prefix("t1", "tree1", "tests");
    assert_eq!(
        writer.read(|read| scan_records(read, &prefix)).unwrap(),
        vec![finished]
    );
    writer.transact(|tx| delete_record(tx, &key)).unwrap();
    assert!(
        writer
            .read(|read| scan_records(read, &prefix))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn checks_a_row_that_is_not_a_record_is_an_error_naming_its_key() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| {
            tx.kv(crate::EVIDENCE_NAMESPACE)
                .put("t1/tree1/tests/bad", toml::Value::Integer(3))
        })
        .unwrap();
    let error = writer
        .read(|read| scan_records(read, "t1/"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("t1/tree1/tests/bad"), "{error}");
}

#[test]
fn checks_done_records_are_put_read_and_deleted() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let done = DoneRecord {
        tree_key: "tree1".to_string(),
        generation: 4,
        at: "2026-03-01T10:00:05Z".to_string(),
        evidence: vec!["r1".to_string(), "r3".to_string()],
    };
    assert_eq!(writer.read(|read| done_record(read, "t1")).unwrap(), None);
    writer
        .transact(|tx| {
            put_done(tx, "t1", &done)?;
            assert_eq!(done_record_in(tx, "t1")?, Some(done.clone()));
            Ok(())
        })
        .unwrap();
    assert_eq!(
        writer.read(|read| done_record(read, "t1")).unwrap(),
        Some(done)
    );
    writer.transact(|tx| delete_done(tx, "t1")).unwrap();
    assert_eq!(writer.read(|read| done_record(read, "t1")).unwrap(), None);
}

#[test]
fn checks_the_generation_counts_up_and_a_rolled_back_transaction_does_not_count() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    assert_eq!(writer.transact(next_generation).unwrap(), 1);
    assert_eq!(writer.transact(next_generation).unwrap(), 2);
    let failed: anyhow::Result<()> = writer.transact(|tx| {
        next_generation(tx)?;
        anyhow::bail!("stop")
    });
    assert!(failed.is_err());
    assert_eq!(writer.transact(next_generation).unwrap(), 3);
}

// A later tree's key may sort before an earlier one's: a task's records still come oldest first,
// by their ids, and another task's records are not among them.
#[test]
fn a_tasks_records_come_oldest_first_whatever_their_trees_keys() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let older = record(
        "t1",
        "ffff",
        "tests",
        "01a2a1f0-0000-7000-8000-000000000001",
    );
    let newer = record(
        "t1",
        "0000",
        "tests",
        "01a2a1f0-0000-7000-8000-000000000002",
    );
    let other = record(
        "t2",
        "0000",
        "tests",
        "01a2a1f0-0000-7000-8000-000000000000",
    );
    writer
        .transact(|tx| {
            for record in [&newer, &older, &other] {
                store_record(tx, record)?;
            }
            Ok(())
        })
        .unwrap();
    let by_key = writer
        .read(|read| scan_records(read, &task_prefix("t1")))
        .unwrap();
    assert_eq!(by_key[0].id, newer.id, "keys order by tree first");
    let records = writer.read(|read| scan_task_records(read, "t1")).unwrap();
    let ids: Vec<&str> = records.iter().map(|record| record.id.as_str()).collect();
    assert_eq!(ids, [older.id.as_str(), newer.id.as_str()]);
}

const FIXTURE_EVIDENCE: &str =
    include_str!("../../bongos_checks_model/test-fixtures/evidence_record.json");

/// Stores `record` and reads back its row as written and the record it decodes to.
fn stored_row(record: &EvidenceRecord) -> (toml::Value, EvidenceRecord) {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| store_record(tx, record).map(drop))
        .unwrap();
    let prefix = evidence_prefix(&record.task_id, &record.tree_key, &record.check);
    let rows = writer
        .read(|read| read.kv(EVIDENCE_NAMESPACE).scan(&prefix))
        .unwrap();
    let records = writer.read(|read| scan_records(read, &prefix)).unwrap();
    assert_eq!((rows.len(), records.len()), (1, 1));
    (
        rows.into_iter().next().unwrap().1,
        records.into_iter().next().unwrap(),
    )
}

#[test]
fn the_fixture_record_round_trips_byte_identically_through_the_store() {
    let record: EvidenceRecord = serde_json::from_str(FIXTURE_EVIDENCE).unwrap();
    assert_eq!(
        record.platform,
        Platform::LinuxX86_64,
        "no field reads as linux"
    );
    let (row, read) = stored_row(&record);
    assert!(row.get("platform").is_none(), "{row}");
    assert_eq!(read, record);
    assert_eq!(serde_json::to_string(&read).unwrap(), FIXTURE_EVIDENCE);
}

#[test]
fn a_stored_record_of_another_platform_keeps_its_platform() {
    let mut record: EvidenceRecord = serde_json::from_str(FIXTURE_EVIDENCE).unwrap();
    record.platform = Platform::TestOther;
    let (row, read) = stored_row(&record);
    assert_eq!(
        row.get("platform").and_then(toml::Value::as_str),
        Some("test-other")
    );
    assert_eq!(read, record);
}
