use std::path::Path;

use crate::is_user_theme_file;

#[test]
fn json_file_is_a_user_theme() {
    assert!(is_user_theme_file(Path::new("a.json")));
}

#[test]
fn backup_file_is_not_a_user_theme() {
    assert!(!is_user_theme_file(Path::new("a.json.20261214-103005.bak")));
}

#[test]
fn import_temporary_is_not_a_user_theme() {
    assert!(!is_user_theme_file(Path::new(".a.json.bongos-import")));
}
