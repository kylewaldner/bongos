use std::path::PathBuf;
use util::paths::{PathMatcher, PathStyle};

fn default_value() -> serde_json::Value {
    serde_json_lenient::from_str(&crate::default_settings()).unwrap()
}

fn globs_at(value: &serde_json::Value, pointer: &str) -> Vec<String> {
    value
        .pointer(pointer)
        .and_then(|globs| globs.as_array())
        .unwrap_or_else(|| panic!("missing {pointer} in default.json"))
        .iter()
        .map(|glob| glob.as_str().unwrap().to_string())
        .collect()
}

fn user_config_files() -> Vec<(&'static str, PathBuf)> {
    vec![
        ("settings", paths::settings_file().clone()),
        ("keymap", paths::keymap_file().clone()),
        ("tasks", paths::tasks_file().clone()),
        ("debug", paths::debug_scenarios_file().clone()),
    ]
}

#[test]
fn default_file_types_open_user_config_files_as_jsonc() {
    let value = default_value();
    let matcher =
        PathMatcher::new(globs_at(&value, "/file_types/JSONC"), PathStyle::Posix).unwrap();
    for (name, path) in user_config_files() {
        assert!(
            matcher.is_match_std_path(&path),
            "default file_types JSONC does not match the {name} file {path:?}"
        );
    }
}

#[test]
fn default_disabled_globs_cover_user_settings_and_keymap() {
    let value = default_value();
    let matcher = PathMatcher::new(
        globs_at(&value, "/edit_predictions/disabled_globs"),
        PathStyle::Posix,
    )
    .unwrap();
    for (name, path) in user_config_files() {
        if name == "settings" || name == "keymap" {
            assert!(
                matcher.is_match_std_path(&path),
                "default edit_predictions.disabled_globs does not match the {name} file {path:?}"
            );
        }
    }
}

#[test]
fn default_server_settings_parse() {
    let content: crate::SettingsContent =
        crate::parse_json_with_comments(&crate::default_settings()).unwrap();
    let server = content.server.expect("default.json has a server group");
    assert_eq!(server.enabled, Some(false));
    assert_eq!(server.tray, Some(true));
}
