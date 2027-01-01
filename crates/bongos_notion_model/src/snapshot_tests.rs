use std::fs;
use std::path::Path;

use serde_json::json;
use tempfile::TempDir;

use crate::snapshot::{
    Recovery, Snapshot, SnapshotBlock, SnapshotError, SnapshotPaths, block_hash, creating_path,
    has_local_edits, local_hash, pending_path, promote, recover, sidecar_path, stable_hash,
    write_pending,
};
use crate::types::Block;

const URL: &str = "https://www.notion.so/Design-1a2b3c4d5e6f40718293a4b5c6d7e8f9";

const SIDECAR: &str = r#"schema = 1
url = "https://www.notion.so/Design-1a2b3c4d5e6f40718293a4b5c6d7e8f9"
page_id = "1a2b3c4d5e6f40718293a4b5c6d7e8f9"
title = "Design"
pulled_at = "2026-12-06T10:00:00Z"
page_edited = "2026-12-06T09:58:00Z"
local_hash = "sha256:00"
future_key = "kept"

[future_table]
depth = 2

[[block]]
id = "3c4d5e6f708192a3b4c5d6e7f8091a2b"
parent = ""
kind = "paragraph"
markdown = "First paragraph."
hash = "sha256:11"
lossy = false
opaque = false
future_block_key = 7
"#;

fn snapshot(local: &str) -> Snapshot {
    let mut snapshot = Snapshot::new(URL, "1a2b3c4d5e6f40718293a4b5c6d7e8f9");
    snapshot.title = "Design".into();
    snapshot.local_hash = local_hash(local);
    snapshot.blocks.push(SnapshotBlock {
        id: "3c4d5e6f708192a3b4c5d6e7f8091a2b".into(),
        parent: String::new(),
        kind: "paragraph".into(),
        markdown: "First paragraph.".into(),
        hash: "sha256:11".into(),
        lossy: false,
        opaque: false,
        extra: toml::Table::new(),
    });
    snapshot
}

struct Note {
    _dir: TempDir,
    paths: SnapshotPaths,
}

fn note() -> Note {
    let dir = TempDir::new().unwrap();
    let paths = SnapshotPaths::for_note(&dir.path().join("Design.md"));
    Note { _dir: dir, paths }
}

#[test]
fn round_trip_keeps_unknown_keys_and_url() {
    let parsed = Snapshot::parse(SIDECAR).unwrap();
    assert_eq!(parsed.url, URL);
    assert_eq!(parsed.blocks.len(), 1);
    let text = parsed.to_toml_string().unwrap();
    let again = Snapshot::parse(&text).unwrap();
    assert_eq!(again, parsed);
    assert_eq!(again.extra["future_key"].as_str(), Some("kept"));
    assert_eq!(again.extra["future_table"]["depth"].as_integer(), Some(2));
    assert_eq!(
        again.blocks[0].extra["future_block_key"].as_integer(),
        Some(7)
    );
    assert!(text.contains(&format!("url = \"{URL}\"")));
}

#[test]
fn read_and_write_through_a_file() {
    let note = note();
    let snapshot = snapshot("body");
    snapshot.write(&note.paths.sidecar).unwrap();
    assert_eq!(Snapshot::read(&note.paths.sidecar).unwrap(), snapshot);
}

#[cfg(unix)]
#[test]
fn a_new_sidecar_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("note.snapshot.toml");
    snapshot("body").write(&path).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn paths_follow_the_sidecar_name() {
    let markdown = Path::new("/n/notes/Design.md");
    let sidecar = sidecar_path(markdown);
    assert_eq!(sidecar, Path::new("/n/notes/.Design.md.notion.toml"));
    assert_eq!(
        sidecar.file_name().unwrap().to_str().unwrap(),
        bongos_notes_model::scan::sidecar_name("Design.md")
    );
    assert_eq!(
        pending_path(&sidecar),
        Path::new("/n/notes/.Design.md.notion.toml.pending")
    );
    assert_eq!(
        creating_path(&sidecar),
        Path::new("/n/notes/.Design.md.notion.creating")
    );
}

fn image(file_url: &str, expiry: &str, caption: &str) -> serde_json::Value {
    json!({
        "object": "block",
        "id": "3c4d5e6f-7081-92a3-b4c5-d6e7f8091a2b",
        "type": "image",
        "last_edited_time": "2026-12-06T09:58:00.000Z",
        "has_children": false,
        "image": {
            "caption": [{"type": "text", "text": {"content": caption}, "plain_text": caption}],
            "type": "file",
            "file": {"url": file_url, "expiry_time": expiry}
        }
    })
}

#[test]
fn hosted_file_url_and_expiry_do_not_change_the_hash() {
    let first = Block::from_json(&image(
        "https://s3/a?sig=1",
        "2026-12-06T11:00:00.000Z",
        "Cat",
    ))
    .unwrap();
    let second = Block::from_json(&image(
        "https://s3/b?sig=2",
        "2026-12-06T12:00:00.000Z",
        "Cat",
    ))
    .unwrap();
    assert_eq!(block_hash(&first), block_hash(&second));
    assert!(block_hash(&first).starts_with("sha256:"));

    let recaptioned = Block::from_json(&image(
        "https://s3/a?sig=1",
        "2026-12-06T11:00:00.000Z",
        "Dog",
    ))
    .unwrap();
    assert_ne!(block_hash(&first), block_hash(&recaptioned));
}

#[test]
fn external_url_changes_the_hash_and_key_order_does_not() {
    let a =
        json!({"caption": [], "type": "external", "external": {"url": "https://a.example/x.png"}});
    let b =
        json!({"caption": [], "type": "external", "external": {"url": "https://a.example/y.png"}});
    assert_ne!(stable_hash("image", &a), stable_hash("image", &b));

    let reordered: serde_json::Value = serde_json::from_str(
        r#"{"external": {"url": "https://a.example/x.png"}, "type": "external", "caption": []}"#,
    )
    .unwrap();
    assert_eq!(stable_hash("image", &a), stable_hash("image", &reordered));
    assert_ne!(stable_hash("image", &a), stable_hash("video", &a));
}

#[test]
fn notes_scan_reads_the_url_of_a_written_sidecar() {
    let dir = TempDir::new().unwrap();
    let notes = dir.path().join("notes");
    fs::create_dir(&notes).unwrap();
    let markdown = notes.join("Design.md");
    fs::write(&markdown, "# Design\n").unwrap();
    snapshot("# Design\n")
        .write(&sidecar_path(&markdown))
        .unwrap();
    let listing = bongos_notes_model::scan::scan(dir.path());
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(
        listing.entries[0].kind,
        bongos_notes_model::scan::NoteKind::NotionLocal { url: URL.into() }
    );
}

#[test]
fn first_use_is_a_no_op() {
    let note = note();
    fs::write(&note.paths.markdown, "plain").unwrap();
    assert!(recover(&note.paths).unwrap().is_nothing());
    assert!(!note.paths.sidecar.exists());
}

#[test]
fn pending_that_does_not_match_is_deleted_and_old_sidecar_kept() {
    let note = note();
    fs::write(&note.paths.markdown, "old body").unwrap();
    let old = snapshot("old body");
    old.write(&note.paths.sidecar).unwrap();
    write_pending(&note.paths.sidecar, &snapshot("new body")).unwrap();

    let recovery = recover(&note.paths).unwrap();
    assert_eq!(
        recovery,
        Recovery {
            pending_discarded: true,
            ..Recovery::default()
        }
    );
    assert!(!note.paths.pending.exists());
    assert_eq!(Snapshot::read(&note.paths.sidecar).unwrap(), old);
}

#[test]
fn pending_that_matches_is_promoted() {
    let note = note();
    snapshot("old body").write(&note.paths.sidecar).unwrap();
    let new = snapshot("new body");
    write_pending(&note.paths.sidecar, &new).unwrap();
    fs::write(&note.paths.markdown, "new body").unwrap();

    let recovery = recover(&note.paths).unwrap();
    assert!(recovery.promoted);
    assert!(!recovery.pending_discarded);
    assert!(!note.paths.pending.exists());
    assert_eq!(Snapshot::read(&note.paths.sidecar).unwrap(), new);
}

#[test]
fn older_retained_pending_follows_the_same_rules() {
    // A pending file left by an earlier interrupted pull, against a markdown that has since
    // been edited by hand: it no longer matches and goes.
    let note = note();
    snapshot("v1").write(&note.paths.sidecar).unwrap();
    write_pending(&note.paths.sidecar, &snapshot("v2")).unwrap();
    fs::write(&note.paths.markdown, "v2 then edited").unwrap();
    assert!(recover(&note.paths).unwrap().pending_discarded);
    assert!(note.paths.sidecar.exists());
    assert!(!note.paths.pending.exists());

    // The same retained pending with the markdown still as it wrote it is promoted, even
    // without a sidecar.
    let note = self::note();
    write_pending(&note.paths.sidecar, &snapshot("v2")).unwrap();
    fs::write(&note.paths.markdown, "v2").unwrap();
    assert!(recover(&note.paths).unwrap().promoted);
    assert!(note.paths.sidecar.exists());
    assert!(!note.paths.pending.exists());
}

#[test]
fn pending_without_markdown_or_unparsable_is_deleted() {
    let note = note();
    snapshot("body").write(&note.paths.sidecar).unwrap();
    write_pending(&note.paths.sidecar, &snapshot("body")).unwrap();
    assert!(recover(&note.paths).unwrap().pending_discarded);
    assert!(!note.paths.pending.exists());
    assert!(note.paths.sidecar.exists());

    fs::write(&note.paths.markdown, "body").unwrap();
    fs::write(&note.paths.pending, "not = [toml").unwrap();
    assert!(recover(&note.paths).unwrap().pending_discarded);
    assert!(!note.paths.pending.exists());
    assert!(note.paths.sidecar.exists());
}

#[test]
fn creating_marker_beside_a_sidecar_is_deleted() {
    let note = note();
    fs::write(&note.paths.markdown, "body").unwrap();
    snapshot("body").write(&note.paths.sidecar).unwrap();
    fs::write(&note.paths.creating, "").unwrap();
    let recovery = recover(&note.paths).unwrap();
    assert_eq!(
        recovery,
        Recovery {
            marker_deleted: true,
            ..Recovery::default()
        }
    );
    assert!(!note.paths.creating.exists());
}

#[test]
fn creating_marker_without_a_sidecar_is_kept() {
    let note = note();
    fs::write(&note.paths.creating, "").unwrap();
    assert!(recover(&note.paths).unwrap().is_nothing());
    assert!(note.paths.creating.exists());
}

#[test]
fn unreadable_sidecar_refuses_and_changes_nothing() {
    let note = note();
    fs::write(&note.paths.markdown, "body").unwrap();
    fs::write(&note.paths.sidecar, "schema = [broken").unwrap();
    write_pending(&note.paths.sidecar, &snapshot("body")).unwrap();
    fs::write(&note.paths.creating, "").unwrap();

    let error = recover(&note.paths).unwrap_err();
    assert!(matches!(&error, SnapshotError::Parse { path, .. } if *path == note.paths.sidecar));
    assert!(error.to_string().contains(".Design.md.notion.toml"));
    assert_eq!(
        fs::read_to_string(&note.paths.sidecar).unwrap(),
        "schema = [broken"
    );
    assert!(note.paths.pending.exists());
    assert!(note.paths.creating.exists());

    let error = Snapshot::read(&note.paths.sidecar).unwrap_err();
    assert!(matches!(error, SnapshotError::Parse { path, .. } if path == note.paths.sidecar));
}

#[test]
fn promote_renames_pending_over_the_sidecar() {
    let note = note();
    snapshot("a").write(&note.paths.sidecar).unwrap();
    let pending = write_pending(&note.paths.sidecar, &snapshot("b")).unwrap();
    assert_eq!(pending, note.paths.pending);
    promote(&note.paths.sidecar).unwrap();
    assert!(!pending.exists());
    assert_eq!(
        Snapshot::read(&note.paths.sidecar).unwrap().local_hash,
        local_hash("b")
    );
}

#[test]
fn local_edits_follow_the_hash() {
    let snapshot = snapshot("body");
    assert!(!has_local_edits("body", &snapshot));
    assert!(has_local_edits("body edited", &snapshot));
    assert!(local_hash(b"body").starts_with("sha256:"));
}

#[test]
fn a_written_snapshot_holds_no_token() {
    let token = format!("secret_{}", "abc123def456ghi789jkl012mno345pqr678stu");
    let note = note();
    let snapshot = snapshot("body");
    snapshot.write(&note.paths.sidecar).unwrap();
    let text = fs::read_to_string(&note.paths.sidecar).unwrap();
    assert!(!token.is_empty());
    assert!(!text.contains(&token));
    assert!(!text.contains("secret_"));
    let table: toml::Table = toml::from_str(&text).unwrap();
    for key in table.keys() {
        let key = key.to_lowercase();
        assert!(
            !key.contains("token") && !key.contains("authorization"),
            "{key}"
        );
    }
    assert!(!text.to_lowercase().contains("authorization"));
    assert!(!text.to_lowercase().contains("token"));
}
