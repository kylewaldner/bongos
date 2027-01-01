//! Tests of the `heal` state exporter over real state stores in unique temp dirs.

use std::sync::Arc;

use bongos_project_repo::{Location, StateApplyHooks, StateExporter, StateStore, StateWriter};
use bongos_supervision_model::heal::{HealLine, HealLogRow, line_key, log_key};
use tempfile::TempDir;
use util::rel_path::RelPath;

use crate::core::heal_store::{HEAL_NAMESPACE, json_value};
use crate::heal::heal_approval::Switch;
use crate::heal::heal_exporter::HealExporter;

fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn log(at: i64, cause: &str) -> HealLogRow {
    HealLogRow {
        at,
        run: "run-1".to_string(),
        workflow: "build".to_string(),
        key: "k".to_string(),
        action: "would fix".to_string(),
        cause: cause.to_string(),
        outcome: "landed".to_string(),
        commit: Some("abc123".to_string()),
        ..HealLogRow::default()
    }
}

fn put(writer: &StateWriter, key: String, json: String) {
    writer
        .transact(|tx| tx.kv(HEAL_NAMESPACE).put(&key, json_value(json)))
        .unwrap();
}

fn scan(writer: &StateWriter, prefix: &str) -> Vec<(String, toml::Value)> {
    writer
        .read(|read| read.kv(HEAL_NAMESPACE).scan(prefix))
        .unwrap()
}

#[test]
fn the_exporter_writes_a_file_per_month_and_restores_rows_and_lines() {
    let root = TempDir::new().unwrap();
    let source = writer(&root);
    // 2026-02-28 and 2026-03-01 (UTC).
    put(
        &source,
        log_key(1),
        log(1_772_323_100_000, "tab\there\nline").to_json(),
    );
    put(
        &source,
        log_key(2),
        log(1_772_323_200_000, "plain").to_json(),
    );
    let line = HealLine {
        generation: 3,
        assigned_at: 10,
        notes_lines: 4,
        context_peak: 50,
        last_heal: Some(9),
    };
    put(
        &source,
        line_key("build"),
        serde_json::to_string(&line).unwrap(),
    );
    put(&source, "paused".to_string(), "{}".to_string());

    let exporter = HealExporter::new(Switch::new(true));
    assert_eq!(exporter.namespace(), "heal");
    let files = source.read(|read| exporter.export(read)).unwrap();
    let names: Vec<&str> = files.iter().map(|(path, _)| path.as_unix_str()).collect();
    assert_eq!(
        names,
        [
            "heal/log-2026-02.tsv",
            "heal/log-2026-03.tsv",
            "heal/lines.tsv"
        ]
    );
    // A tab or newline in a field stays inside its row.
    assert_eq!(files[0].1.lines().count(), 2, "{}", files[0].1);

    let other_root = TempDir::new().unwrap();
    let target = writer(&other_root);
    put(&target, log_key(9), log(5, "stale").to_json());
    put(
        &target,
        line_key("stale"),
        "{\"generation\":1,\"assigned_at\":1,\"notes_lines\":0,\"context_peak\":0}".to_string(),
    );
    target.transact(|tx| exporter.import(tx, &files)).unwrap();
    assert_eq!(scan(&source, "log/"), scan(&target, "log/"));
    assert_eq!(scan(&source, "line/"), scan(&target, "line/"));
    let restored = scan(&target, "log/");
    assert_eq!(restored.len(), 2);
    assert!(
        crate::core::heal_store::json_of(&restored[0].1)
            .unwrap()
            .contains("tab\\there\\nline"),
    );
}

#[test]
fn a_malformed_file_leaves_the_state_alone_and_off_writes_nothing() {
    let root = TempDir::new().unwrap();
    let store = writer(&root);
    put(&store, log_key(1), log(1_772_323_100_000, "x").to_json());
    let bad = vec![(
        RelPath::unix("heal/log-2026-02.tsv")
            .unwrap()
            .to_rel_path_buf(),
        "not a header\n".to_string(),
    )];
    let exporter = HealExporter::new(Switch::new(true));
    assert!(store.transact(|tx| exporter.import(tx, &bad)).is_err());
    assert_eq!(scan(&store, "log/").len(), 1);

    let off = HealExporter::new(Switch::new(false));
    assert!(store.read(|read| off.export(read)).unwrap().is_empty());
}
