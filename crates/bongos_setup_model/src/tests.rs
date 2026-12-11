use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::{
    FirstRun, KeymapChoice, MARKER_FILE_NAME, Marker, MarkerRead, MarkerState, PickedRepository,
    ProbeInputs, PromptStyleChoice, SetupAnswers, exists, marker_path, probe, read_marker,
    write_marker,
};

fn sample_answers() -> SetupAnswers {
    SetupAnswers {
        keymap: KeymapChoice::VsCode,
        prompt_style: PromptStyleChoice::Minibuffer,
        repositories: vec![
            PickedRepository {
                path: PathBuf::from("/work/first"),
            },
            PickedRepository {
                path: PathBuf::from("/work/second"),
            },
        ],
    }
}

fn nothing_exists(marker: MarkerRead) -> ProbeInputs {
    ProbeInputs {
        marker,
        settings_file: false,
        global_settings_file: false,
        keymap_file: false,
        bongos_dir: false,
        active_profile: false,
        repositories_dir: false,
    }
}

fn applying_marker_without_answers(state_dir: &std::path::Path) -> MarkerRead {
    fs::write(
        marker_path(state_dir),
        r#"{ "version": 1, "state": "applying", "answers": null }"#,
    )
    .expect("write marker");
    read_marker(state_dir)
}

#[test]
fn probe_follows_every_rule_in_order() {
    let state_dir = TempDir::new().expect("temp dir");
    let applying_without_answers = applying_marker_without_answers(state_dir.path());

    let mut rows: Vec<(&str, ProbeInputs, FirstRun)> = vec![
        (
            "done marker",
            nothing_exists(MarkerRead::Valid(Marker::done())),
            FirstRun::SetUp,
        ),
        (
            "unreadable marker",
            nothing_exists(MarkerRead::Unreadable),
            FirstRun::SetUp,
        ),
        (
            "applying marker",
            nothing_exists(MarkerRead::Valid(Marker::applying(sample_answers()))),
            FirstRun::Resume(sample_answers()),
        ),
        (
            "applying marker without answers",
            nothing_exists(applying_without_answers),
            FirstRun::SetUp,
        ),
        (
            "pending marker",
            nothing_exists(MarkerRead::Valid(Marker::pending())),
            FirstRun::Show,
        ),
        (
            "no marker and nothing exists",
            nothing_exists(MarkerRead::Missing),
            FirstRun::Show,
        ),
    ];

    let setters: [(&str, fn(&mut ProbeInputs)); 6] = [
        ("settings file", |inputs| inputs.settings_file = true),
        ("global settings file", |inputs| {
            inputs.global_settings_file = true
        }),
        ("keymap file", |inputs| inputs.keymap_file = true),
        ("bongos dir", |inputs| inputs.bongos_dir = true),
        ("active profile", |inputs| inputs.active_profile = true),
        ("repositories dir", |inputs| inputs.repositories_dir = true),
    ];
    for (name, set) in setters {
        let mut missing = nothing_exists(MarkerRead::Missing);
        set(&mut missing);
        rows.push((name, missing, FirstRun::SetUpExisting));

        // A marker decides before any existing configuration does.
        let mut pending = nothing_exists(MarkerRead::Valid(Marker::pending()));
        set(&mut pending);
        rows.push((name, pending, FirstRun::Show));
        let mut done = nothing_exists(MarkerRead::Valid(Marker::done()));
        set(&mut done);
        rows.push((name, done, FirstRun::SetUp));
    }

    for (name, inputs, expected) in rows {
        assert_eq!(probe(&inputs), expected, "row: {name}");
    }
}

#[test]
fn exists_counts_metadata_errors_as_existing() {
    let root = TempDir::new().expect("temp dir");
    let regular_file = root.path().join("file");
    fs::write(&regular_file, "x").expect("write file");

    assert!(exists(&regular_file));
    assert!(exists(root.path()));
    assert!(!exists(&root.path().join("absent")));
    // A path under a regular file fails with a not-a-directory error, which is not not-found.
    assert!(exists(&regular_file.join("child")));
}

#[test]
fn marker_round_trips_every_state() {
    let state_dir = TempDir::new().expect("temp dir");
    for marker in [
        Marker::pending(),
        Marker::applying(sample_answers()),
        Marker::applying(SetupAnswers::defaults()),
        Marker::done(),
    ] {
        write_marker(state_dir.path(), &marker).expect("write marker");
        assert_eq!(
            read_marker(state_dir.path()),
            MarkerRead::Valid(marker.clone())
        );
    }

    let applying = Marker::applying(sample_answers());
    assert_eq!(applying.state(), MarkerState::Applying);
    assert_eq!(applying.answers(), Some(&sample_answers()));
    assert_eq!(Marker::pending().answers(), None);
    assert_eq!(Marker::done().answers(), None);
}

#[test]
fn marker_file_has_the_documented_shape() {
    let state_dir = TempDir::new().expect("temp dir");
    write_marker(state_dir.path(), &Marker::applying(sample_answers())).expect("write marker");
    let content = fs::read_to_string(marker_path(state_dir.path())).expect("read marker");
    let value: serde_json::Value = serde_json::from_str(&content).expect("parse marker");
    assert_eq!(value["version"], 1);
    assert_eq!(value["state"], "applying");
    assert_eq!(value["answers"]["keymap"], "vs_code");
    assert_eq!(value["answers"]["prompt_style"], "minibuffer");
    assert_eq!(value["answers"]["repositories"][0]["path"], "/work/first");

    write_marker(state_dir.path(), &Marker::done()).expect("write marker");
    let content = fs::read_to_string(marker_path(state_dir.path())).expect("read marker");
    let value: serde_json::Value = serde_json::from_str(&content).expect("parse marker");
    assert_eq!(value["state"], "done");
    assert!(value["answers"].is_null());
}

#[test]
fn unknown_version_bad_json_and_a_directory_read_as_unreadable() {
    let state_dir = TempDir::new().expect("temp dir");
    let path = marker_path(state_dir.path());

    for content in [
        r#"{ "version": 2, "state": "done", "answers": null }"#,
        r#"{ "version": 0, "state": "pending", "answers": null }"#,
        r#"{ "state": "done", "answers": null }"#,
        r#"{ "version": 1, "state": "finished", "answers": null }"#,
        "{ not json",
        "",
    ] {
        fs::write(&path, content).expect("write marker");
        assert_eq!(
            read_marker(state_dir.path()),
            MarkerRead::Unreadable,
            "content: {content}"
        );
    }

    fs::remove_file(&path).expect("remove marker");
    fs::create_dir(&path).expect("create directory");
    assert_eq!(read_marker(state_dir.path()), MarkerRead::Unreadable);
}

#[test]
fn stale_temp_file_is_ignored() {
    let state_dir = TempDir::new().expect("temp dir");
    let other_pid = std::process::id().wrapping_add(1);
    let stale = state_dir
        .path()
        .join(format!("{MARKER_FILE_NAME}.{other_pid}.tmp"));
    fs::write(
        &stale,
        r#"{ "version": 1, "state": "pending", "answers": null }"#,
    )
    .expect("write stale temp");

    assert_eq!(read_marker(state_dir.path()), MarkerRead::Missing);

    write_marker(state_dir.path(), &Marker::done()).expect("write marker");
    assert_eq!(
        read_marker(state_dir.path()),
        MarkerRead::Valid(Marker::done())
    );
    assert!(stale.exists(), "another process's temp file is left alone");
}

#[test]
fn write_creates_the_state_dir_and_failures_leave_the_earlier_marker_whole() {
    let root = TempDir::new().expect("temp dir");
    let state_dir = root.path().join("nested").join("state");

    assert_eq!(read_marker(&state_dir), MarkerRead::Missing);
    write_marker(&state_dir, &Marker::pending()).expect("write marker");
    assert_eq!(
        read_marker(&state_dir),
        MarkerRead::Valid(Marker::pending())
    );

    write_marker(&state_dir, &Marker::applying(sample_answers())).expect("write marker");
    assert_eq!(
        read_marker(&state_dir),
        MarkerRead::Valid(Marker::applying(sample_answers()))
    );
    let earlier = fs::read(marker_path(&state_dir)).expect("read marker");

    // This process's temp path is taken by a directory, so creating the temp file fails.
    let own_temp = state_dir.join(format!("{MARKER_FILE_NAME}.{}.tmp", std::process::id()));
    fs::create_dir(&own_temp).expect("create blocking directory");
    assert!(write_marker(&state_dir, &Marker::done()).is_err());
    assert_eq!(
        fs::read(marker_path(&state_dir)).expect("read marker"),
        earlier
    );
    fs::remove_dir(&own_temp).expect("remove blocking directory");

    let regular_file = root.path().join("file");
    fs::write(&regular_file, "x").expect("write file");
    assert!(write_marker(&regular_file.join("state"), &Marker::done()).is_err());

    write_marker(&state_dir, &Marker::done()).expect("write marker");
    assert_eq!(read_marker(&state_dir), MarkerRead::Valid(Marker::done()));
    let leftovers: Vec<_> = fs::read_dir(&state_dir)
        .expect("list state dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .filter(|name| name != MARKER_FILE_NAME)
        .collect();
    assert!(leftovers.is_empty(), "leftover files: {leftovers:?}");
}

#[test]
fn failed_rename_removes_own_temp_file() {
    let state_dir = TempDir::new().expect("temp dir");
    let marker_dir = marker_path(state_dir.path());
    fs::create_dir(&marker_dir).expect("create directory at marker path");
    fs::write(marker_dir.join("keep"), "x").expect("fill directory");

    assert!(write_marker(state_dir.path(), &Marker::done()).is_err());
    let own_temp = state_dir
        .path()
        .join(format!("{MARKER_FILE_NAME}.{}.tmp", std::process::id()));
    assert!(!own_temp.exists());
    assert!(marker_dir.join("keep").exists());
}

#[test]
fn defaults_are_emacs_modal_and_no_repositories() {
    let defaults = SetupAnswers::defaults();
    assert_eq!(defaults.keymap, KeymapChoice::Emacs);
    assert_eq!(defaults.prompt_style, PromptStyleChoice::Modal);
    assert!(defaults.repositories.is_empty());
}
