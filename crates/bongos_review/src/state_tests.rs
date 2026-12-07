//! Tests of the view state file of a review task, in a temporary directory.

use std::collections::BTreeMap;

use bongos_review_model::{FileStatus, PrFile, parse_pr_ref};
use settings::{ReviewFileList, ReviewLayout};

use crate::settings::ReviewSettings;
use crate::state::{OpenFile, ViewState, ViewStateStore, blob_pair};

fn settings() -> ReviewSettings {
    ReviewSettings {
        enabled: false,
        gh_command: "gh".into(),
        gh_timeout_seconds: 30,
        layout: ReviewLayout::Bottom,
        file_list: ReviewFileList::Tree,
        show_artifacts_strip: false,
        refresh_after_seconds: 60,
        eager_load_files: 20,
        collapse_changed_lines: 400,
        collapse_file_bytes: 100_000,
        generated_patterns: Vec::new(),
        workflows: Vec::new(),
        mirror_dir: None,
    }
}

fn file(path: &str, old: &str, new: &str) -> PrFile {
    PrFile {
        path: path.into(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: old.repeat(40),
        new_oid: new.repeat(40),
        binary: false,
    }
}

#[test]
fn the_state_round_trips_through_a_new_store() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("review").join("state");
    let mut state = ViewState::from_settings(&settings());
    state.open_pr = Some(parse_pr_ref("acme/billing#418").unwrap());
    state.open_file = Some(OpenFile {
        path: "src/money.rs".into(),
        line: Some(42),
    });
    state.layout = ReviewLayout::Right;
    state.file_list = ReviewFileList::List;
    state.show_artifacts_strip = true;
    state.all_files = true;
    state.description_collapsed = true;
    state.trunk_diff = true;
    state.mark_viewed(&file("src/money.rs", "a", "b"));

    ViewStateStore::new(state_dir.clone())
        .save("l1", &state)
        .unwrap();
    let read = ViewStateStore::new(state_dir.clone()).load("l1", &settings());

    assert_eq!(read, state);
    assert_eq!(
        read.viewed,
        BTreeMap::from([(
            "src/money.rs".to_string(),
            format!("{}..{}", "a".repeat(40), "b".repeat(40))
        )])
    );
    assert!(state_dir.join("l1.json").exists());
    let leftovers: Vec<_> = std::fs::read_dir(&state_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != "l1.json")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn first_use_without_a_state_file_takes_the_settings_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let store = ViewStateStore::new(dir.path().join("state"));

    let state = store.load("l1", &settings());

    assert_eq!(state.layout, ReviewLayout::Bottom);
    assert_eq!(state.file_list, ReviewFileList::Tree);
    assert!(!state.show_artifacts_strip);
    assert_eq!(state.open_pr, None);
    assert_eq!(state.open_file, None);
    assert!(!state.all_files && !state.description_collapsed && !state.trunk_diff);
    assert!(state.viewed.is_empty());
    assert!(!dir.path().join("state").exists(), "loading writes nothing");
}

#[test]
fn an_unreadable_state_file_falls_back_to_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let store = ViewStateStore::new(dir.path().to_path_buf());
    std::fs::write(dir.path().join("l1.json"), "{\"layout\":").unwrap();
    assert_eq!(
        store.load("l1", &settings()),
        ViewState::from_settings(&settings())
    );
}

#[test]
fn a_task_id_that_is_a_path_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = ViewStateStore::new(dir.path().join("state"));
    assert!(store.save("../l1", &ViewState::default()).is_err());
    assert_eq!(store.path("a/b"), None);
    assert!(!dir.path().join("l1.json").exists());
}

#[test]
fn viewed_drops_a_file_whose_blob_pair_changed() {
    let mut state = ViewState::default();
    let money = file("src/money.rs", "a", "b");
    let tax = file("src/tax.rs", "c", "d");
    state.mark_viewed(&money);
    state.mark_viewed(&tax);
    assert!(state.is_viewed(&money) && state.is_viewed(&tax));

    // A new head changed the money diff: same path, another blob pair.
    let money_now = file("src/money.rs", "a", "e");
    assert!(!state.is_viewed(&money_now));
    let dropped = state.drop_stale_viewed(&[money_now.clone(), tax.clone()]);

    assert_eq!(dropped, ["src/money.rs"]);
    assert!(!state.viewed.contains_key("src/money.rs"));
    assert!(state.is_viewed(&tax), "an unchanged file stays viewed");
    assert_eq!(state.viewed.get("src/tax.rs"), Some(&blob_pair(&tax)));

    // Marked again at the new pair, it is viewed until the pair changes again.
    state.mark_viewed(&money_now);
    assert!(state.is_viewed(&money_now));
    assert!(state.drop_stale_viewed(&[money_now]).is_empty());
}
