use tempfile::TempDir;

use crate::flaky_state::{
    CLOSING_NAMESPACE, ChangeKind, ClosingRow, ClosingSource, HISTORY_NAMESPACE, HistoryRow,
    PENDING_NAMESPACE, PROOF_NAMESPACE, PendingRow, ProofRow, delete_closing, delete_history,
    delete_pending, delete_proof, get_closing, get_closing_in, get_history, get_history_in,
    get_pending, get_pending_in, get_proof, get_proof_in, put_closing, put_history, put_pending,
    put_proof, scan_closing, scan_closing_in, scan_history, scan_history_in, scan_pending,
    scan_pending_in, scan_proof, scan_proof_in,
};
use crate::test_support::writer;

fn pending(kind: &str) -> PendingRow {
    PendingRow {
        kind: kind.to_string(),
        check: "tests".to_string(),
        key: "suite::case".to_string(),
        group: Some("g1".to_string()),
        task: "t1".to_string(),
        run: None,
        run_name: None,
        evidence: "r1".to_string(),
        earlier: Vec::new(),
        earlier_labels: Default::default(),
        first_time: true,
        note: Some("seen twice".to_string()),
        queue: None,
        error: Some("no fix queue is available".to_string()),
        item: None,
        sent: None,
    }
}

#[test]
fn the_namespaces_and_change_kinds_have_their_names() {
    assert_eq!(HISTORY_NAMESPACE, "checks.flaky.history");
    assert_eq!(PROOF_NAMESPACE, "checks.flaky.proof");
    assert_eq!(PENDING_NAMESPACE, "checks.flaky.pending");
    assert_eq!(CLOSING_NAMESPACE, "checks.flaky.closing");
    assert_eq!(ChangeKind::Add.as_str(), "add");
    assert_eq!(ChangeKind::Relink.as_str(), "relink");
    assert_eq!(ChangeKind::Remove.as_str(), "remove");
}

#[test]
fn history_rows_round_trip() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let row = HistoryRow {
        outcomes: vec![false, true, false],
    };
    store
        .transact(|tx| {
            put_history(tx, "sig-a", &row)?;
            put_history(tx, "sig-b", &HistoryRow::default())?;
            assert_eq!(get_history_in(tx, "sig-a")?, Some(row.clone()));
            assert_eq!(scan_history_in(tx)?.len(), 2);
            Ok(())
        })
        .unwrap();
    store
        .read(|read| {
            assert_eq!(get_history(read, "sig-a")?, Some(row.clone()));
            assert_eq!(get_history(read, "missing")?, None);
            assert_eq!(
                scan_history(read)?,
                [
                    ("sig-a".to_string(), row.clone()),
                    ("sig-b".to_string(), HistoryRow::default())
                ]
            );
            Ok(())
        })
        .unwrap();
    store.transact(|tx| delete_history(tx, "sig-a")).unwrap();
    store
        .read(|read| {
            assert_eq!(get_history(read, "sig-a")?, None);
            Ok(())
        })
        .unwrap();
}

#[test]
fn proof_rows_round_trip_under_their_change_kind() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let row = ProofRow {
        change: "add".to_string(),
        record_ids: vec!["r1".to_string(), "r2".to_string()],
        at: "2026-03-01T10:00:00Z".to_string(),
        check: "tests".to_string(),
        key: "suite::case".to_string(),
        item: Some("fixes#1".to_string()),
    };
    store
        .transact(|tx| {
            put_proof(tx, "sig-a", ChangeKind::Add, &row)?;
            assert_eq!(
                get_proof_in(tx, "sig-a", ChangeKind::Add)?,
                Some(row.clone())
            );
            assert_eq!(scan_proof_in(tx)?.len(), 1);
            Ok(())
        })
        .unwrap();
    store
        .read(|read| {
            assert_eq!(
                get_proof(read, "sig-a", ChangeKind::Add)?,
                Some(row.clone())
            );
            assert_eq!(get_proof(read, "sig-a", ChangeKind::Remove)?, None);
            assert_eq!(scan_proof(read)?, [("sig-a/add".to_string(), row.clone())]);
            Ok(())
        })
        .unwrap();
    store
        .transact(|tx| delete_proof(tx, "sig-a", ChangeKind::Add))
        .unwrap();
    store
        .read(|read| {
            assert!(scan_proof(read)?.is_empty());
            Ok(())
        })
        .unwrap();
}

#[test]
fn pending_rows_round_trip() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let sighting = pending("sighting");
    let mut bare = pending("remove");
    bare.group = None;
    bare.note = None;
    bare.error = None;
    bare.queue = Some("flaky".to_string());
    bare.run = Some("run-1".to_string());
    store
        .transact(|tx| {
            put_pending(tx, "sig-a", &sighting)?;
            put_pending(tx, "sig-b", &bare)?;
            assert_eq!(get_pending_in(tx, "sig-b")?, Some(bare.clone()));
            assert_eq!(scan_pending_in(tx)?.len(), 2);
            Ok(())
        })
        .unwrap();
    store
        .read(|read| {
            assert_eq!(get_pending(read, "sig-a")?, Some(sighting.clone()));
            assert_eq!(
                scan_pending(read)?,
                [
                    ("sig-a".to_string(), sighting.clone()),
                    ("sig-b".to_string(), bare.clone())
                ]
            );
            Ok(())
        })
        .unwrap();
    store.transact(|tx| delete_pending(tx, "sig-a")).unwrap();
    store
        .read(|read| {
            assert_eq!(get_pending(read, "sig-a")?, None);
            assert_eq!(scan_pending(read)?.len(), 1);
            Ok(())
        })
        .unwrap();
}

#[test]
fn closing_rows_round_trip() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    let row = ClosingRow {
        record_ids: vec!["r7".to_string()],
        attempts: 2,
        ..ClosingRow::default()
    };
    store
        .transact(|tx| {
            put_closing(tx, "sig-a", &row)?;
            assert_eq!(get_closing_in(tx, "sig-a")?, Some(row.clone()));
            assert_eq!(scan_closing_in(tx)?.len(), 1);
            Ok(())
        })
        .unwrap();
    store
        .read(|read| {
            assert_eq!(get_closing(read, "sig-a")?, Some(row.clone()));
            assert_eq!(scan_closing(read)?, [("sig-a".to_string(), row.clone())]);
            Ok(())
        })
        .unwrap();
    store.transact(|tx| delete_closing(tx, "sig-a")).unwrap();
    store
        .read(|read| {
            assert_eq!(get_closing(read, "sig-a")?, None);
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_row_that_does_not_read_names_its_namespace_and_key() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    store
        .transact(|tx| {
            tx.kv(HISTORY_NAMESPACE)
                .put("sig-a", toml::Value::String("nope".to_string()))
        })
        .unwrap();
    let error = store.read(|read| get_history(read, "sig-a")).unwrap_err();
    let shown = format!("{error:#}");
    assert!(
        shown.contains("sig-a") && shown.contains(HISTORY_NAMESPACE),
        "{shown}"
    );
    assert!(store.read(scan_history).is_err());
}

#[test]
fn a_closing_row_written_before_sources_reads_as_tasks() {
    let old = r#"record_ids = ["r1"]
attempts = 2
"#;
    let row: ClosingRow = toml::from_str(old).unwrap();
    assert_eq!(row.source, ClosingSource::Tasks);
    let text = toml::to_string(&row).unwrap();
    assert!(!text.contains("source"), "{text}");
    let project = ClosingRow {
        source: ClosingSource::ProjectRuns,
        ..row
    };
    let back: ClosingRow = toml::from_str(&toml::to_string(&project).unwrap()).unwrap();
    assert_eq!(back.source, ClosingSource::ProjectRuns);
}
