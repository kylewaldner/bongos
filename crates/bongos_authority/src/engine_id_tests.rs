use std::collections::HashMap;

use tempfile::TempDir;

use crate::engine_id::{ENGINE_ID_VARIABLE, engine_id_path, load_or_create};

fn no_env(_: &str) -> Option<String> {
    None
}

#[test]
fn the_engine_id_is_created_once_and_reused() {
    let state = TempDir::new().unwrap();
    let path = engine_id_path(state.path());
    assert!(!path.exists());
    let first = load_or_create(state.path(), no_env).unwrap();
    assert!(path.exists());
    let parsed = uuid::Uuid::parse_str(first.as_str()).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
    let written = std::fs::read_to_string(&path).unwrap();
    let second = load_or_create(state.path(), no_env).unwrap();
    assert_eq!(first, second);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    // Only the id file is left behind; no temporary file remains.
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from("engine-id")]);
}

#[test]
fn the_environment_wins_and_is_never_written() {
    let state = TempDir::new().unwrap();
    let env: HashMap<&str, String> = [(ENGINE_ID_VARIABLE, "engine-from-env".to_string())].into();
    let lookup = |name: &str| env.get(name).cloned();
    let id = load_or_create(state.path(), lookup).unwrap();
    assert_eq!(id.as_str(), "engine-from-env");
    assert!(!engine_id_path(state.path()).exists());

    // With an id already kept, the environment still wins and the kept one is unchanged.
    let kept = load_or_create(state.path(), no_env).unwrap();
    let written = std::fs::read_to_string(engine_id_path(state.path())).unwrap();
    assert_eq!(load_or_create(state.path(), lookup).unwrap(), id);
    assert_eq!(
        std::fs::read_to_string(engine_id_path(state.path())).unwrap(),
        written
    );
    assert_eq!(load_or_create(state.path(), no_env).unwrap(), kept);
}

#[test]
fn an_empty_engine_id_file_is_made_again_and_garbage_is_refused() {
    let state = TempDir::new().unwrap();
    let path = engine_id_path(state.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "").unwrap();
    let id = load_or_create(state.path(), no_env).unwrap();
    assert_eq!(
        uuid::Uuid::parse_str(id.as_str())
            .unwrap()
            .get_version_num(),
        7
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), id.as_str());
    assert_eq!(load_or_create(state.path(), no_env).unwrap(), id);

    std::fs::write(&path, "a/b\n").unwrap();
    assert!(load_or_create(state.path(), no_env).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a/b\n");
}

#[test]
fn an_invalid_engine_id_in_the_environment_is_refused() {
    let state = TempDir::new().unwrap();
    let error = load_or_create(state.path(), |_| Some("a/b".to_string())).unwrap_err();
    assert!(error.to_string().contains(ENGINE_ID_VARIABLE), "{error}");
}
