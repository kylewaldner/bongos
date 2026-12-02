use std::path::Path;

use bongos_project_repo::{Location, StateApplyHooks, StateExporter, StateStore, StateWriter};
use util::rel_path::RelPath;

use crate::exporter::{
    ACTIONS_KEY, ACTIVE_KEY, EXPORT_FILE, EXPORT_NAMESPACE, Exported, INSTALLED_KEY, KV_NAMESPACE,
    ProfileExporter, RESTORED_NOTE_KEY,
};

fn writer(root: &Path) -> StateWriter {
    let folder = root.join("project");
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
    StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap()
}

fn put(writer: &StateWriter, key: &str, value: toml::Value) {
    writer
        .transact(|tx| tx.kv(KV_NAMESPACE).put(key, value))
        .unwrap();
}

fn file(text: &str) -> Vec<(util::rel_path::RelPathBuf, String)> {
    vec![(
        RelPath::unix(EXPORT_FILE).unwrap().to_rel_path_buf(),
        text.to_string(),
    )]
}

fn strings(items: &[&str]) -> toml::Value {
    toml::Value::Array(
        items
            .iter()
            .map(|item| toml::Value::String(item.to_string()))
            .collect(),
    )
}

#[test]
fn the_export_has_only_names_and_action_ids() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    put(&writer, ACTIVE_KEY, "desk".into());
    put(&writer, INSTALLED_KEY, "desk".into());
    put(
        &writer,
        ACTIONS_KEY,
        strings(&["make-trees", "nightly-timer"]),
    );
    // State of the feature that is not exported, a path among it.
    put(&writer, "applied/build-1", "/data/lanes/build-1".into());
    put(
        &writer,
        "last-refusal",
        "drive fast is not mounted at /data".into(),
    );

    let exported = writer.read(|read| ProfileExporter.export(read)).unwrap();
    assert_eq!(exported.len(), 1);
    let (path, text) = &exported[0];
    assert_eq!(path.as_unix_str(), EXPORT_FILE);
    let table: toml::Table = toml::from_str(text).unwrap();
    assert_eq!(
        table.keys().map(String::as_str).collect::<Vec<_>>(),
        ["actions", "active", "installed"]
    );
    assert_eq!(table["active"].as_str(), Some("desk"));
    assert_eq!(table["installed"].as_str(), Some("desk"));
    assert_eq!(
        table["actions"].as_array().unwrap(),
        &[
            toml::Value::from("make-trees"),
            toml::Value::from("nightly-timer")
        ]
    );
    assert!(
        !text.contains("/data") && !text.contains("mounted"),
        "{text}"
    );
    assert_eq!(ProfileExporter.namespace(), EXPORT_NAMESPACE);
}

#[test]
fn a_value_that_is_not_a_name_is_not_exported() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    put(&writer, ACTIVE_KEY, "/home/someone/profile".into());
    put(&writer, INSTALLED_KEY, "desk".into());
    put(
        &writer,
        ACTIONS_KEY,
        strings(&["ok-id", "rm -rf /", "/etc/passwd"]),
    );
    let exported = writer.read(|read| ProfileExporter.export(read)).unwrap();
    let parsed = Exported::parse(&exported[0].1).unwrap();
    assert_eq!(
        parsed,
        Exported {
            active: None,
            installed: Some("desk".to_string()),
            actions: vec!["ok-id".to_string()],
        }
    );
}

#[test]
fn with_nothing_installed_nothing_is_exported() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    put(&writer, "applied/build-1", "x".into());
    let exported = writer.read(|read| ProfileExporter.export(read)).unwrap();
    assert!(exported.is_empty());
}

#[test]
fn an_import_writes_a_note_and_installs_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    put(&writer, "applied/build-1", "/data/lanes/build-1".into());
    let text = "active = \"desk\"\ninstalled = \"desk\"\nactions = [\"make-trees\"]\n";
    writer
        .transact(|tx| ProfileExporter.import(tx, &file(text)))
        .unwrap();

    writer
        .read(|read| {
            let kv = read.kv(KV_NAMESPACE);
            assert_eq!(
                kv.get(RESTORED_NOTE_KEY)?,
                Some(toml::Value::String(
                    "restored from a snapshot made on another machine: profile 'desk' was installed there"
                        .to_string()
                ))
            );
            // Nothing is marked active or installed here, and the local rows stay as they were.
            assert_eq!(kv.get(ACTIVE_KEY)?, None);
            assert_eq!(kv.get(INSTALLED_KEY)?, None);
            assert_eq!(kv.get(ACTIONS_KEY)?, None);
            assert_eq!(
                kv.get("applied/build-1")?,
                Some(toml::Value::String("/data/lanes/build-1".to_string()))
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn an_import_of_a_snapshot_that_says_none_names_none() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    writer
        .transact(|tx| {
            ProfileExporter.import(
                tx,
                &file("active = \"desk\"\ninstalled = \"none\"\nactions = []\n"),
            )
        })
        .unwrap();
    let note = writer
        .read(|read| read.kv(KV_NAMESPACE).get(RESTORED_NOTE_KEY))
        .unwrap();
    assert_eq!(
        note,
        Some(toml::Value::String(
            "restored from a snapshot made on another machine: no profile was installed there"
                .to_string()
        ))
    );
}

#[test]
fn an_import_refuses_a_file_with_anything_but_names() {
    let temp = tempfile::tempdir().unwrap();
    let writer = writer(temp.path());
    for text in [
        "active = \"desk\"\ncommand = \"rm -rf /\"\n",
        "active = \"/home/someone\"\n",
        "actions = [\"a b\"]\n",
        "actions = \"x\"\n",
        "installed = [",
    ] {
        let result = writer.transact(|tx| ProfileExporter.import(tx, &file(text)));
        assert!(result.is_err(), "{text}");
    }
    let other = vec![(
        RelPath::unix("elsewhere.toml").unwrap().to_rel_path_buf(),
        String::new(),
    )];
    assert!(
        writer
            .transact(|tx| ProfileExporter.import(tx, &other))
            .is_err()
    );
    let note = writer
        .read(|read| read.kv(KV_NAMESPACE).get(RESTORED_NOTE_KEY))
        .unwrap();
    assert_eq!(note, None);
}
