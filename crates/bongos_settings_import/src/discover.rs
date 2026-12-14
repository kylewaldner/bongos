//! Finds the importable files in a source path from directory listings only.
//! File contents are never opened, so credentials next to them are never read.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{ImportKind, Problem, SourceFile};

fn problem(file: &Path, message: impl Into<String>) -> Problem {
    Problem {
        file: file.to_path_buf(),
        message: message.into(),
    }
}

fn is_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Lists the settings, keymap and theme files at `source`, which is a folder
/// or a single file. Settings come first, then the keymap, then themes by name.
pub fn discover(source: &Path) -> Result<Vec<SourceFile>, Problem> {
    let metadata = fs::metadata(source).map_err(|error| problem(source, error.to_string()))?;
    if metadata.is_file() {
        let kind = match source.file_name().and_then(|name| name.to_str()) {
            Some("settings.json") => ImportKind::Settings,
            Some("keymap.json") => ImportKind::Keymap,
            Some(name) if name.ends_with(".json") => ImportKind::Theme,
            _ => {
                return Err(problem(
                    source,
                    "not a bongos settings, keymap or theme file",
                ));
            }
        };
        return Ok(vec![SourceFile {
            kind,
            path: source.to_path_buf(),
        }]);
    }
    if !metadata.is_dir() {
        return Err(problem(
            source,
            "not a bongos settings, keymap or theme file",
        ));
    }

    let mut has_settings = false;
    let mut has_keymap = false;
    let mut has_themes = false;
    for entry in fs::read_dir(source).map_err(|error| problem(source, error.to_string()))? {
        let entry = entry.map_err(|error| problem(source, error.to_string()))?;
        match entry.file_name().to_str() {
            Some("settings.json") => has_settings = is_file(&entry.path()),
            Some("keymap.json") => has_keymap = is_file(&entry.path()),
            Some("themes") => has_themes = true,
            _ => {}
        }
    }

    let mut files = Vec::new();
    if has_settings {
        files.push(SourceFile {
            kind: ImportKind::Settings,
            path: source.join("settings.json"),
        });
    }
    if has_keymap {
        files.push(SourceFile {
            kind: ImportKind::Keymap,
            path: source.join("keymap.json"),
        });
    }
    if has_themes {
        let themes_dir = source.join("themes");
        let mut themes: Vec<PathBuf> = match fs::read_dir(&themes_dir) {
            Ok(entries) => entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "json")
                })
                .filter(|path| is_file(path))
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) if !themes_dir.is_dir() => Vec::new(),
            Err(error) => return Err(problem(&themes_dir, error.to_string())),
        };
        themes.sort();
        files.extend(themes.into_iter().map(|path| SourceFile {
            kind: ImportKind::Theme,
            path,
        }));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn kinds(files: &[SourceFile]) -> Vec<(ImportKind, String)> {
        files
            .iter()
            .map(|file| {
                let name = file.path.file_name().unwrap().to_str().unwrap();
                (file.kind, name.to_string())
            })
            .collect()
    }

    #[test]
    fn folder_lists_settings_keymap_and_themes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), "{}").unwrap();
        fs::write(dir.path().join("keymap.json"), "[]").unwrap();
        fs::create_dir(dir.path().join("themes")).unwrap();
        fs::write(dir.path().join("themes/b.json"), "{}").unwrap();
        fs::write(dir.path().join("themes/a.json"), "{}").unwrap();
        let files = discover(dir.path()).unwrap();
        assert_eq!(
            kinds(&files),
            vec![
                (ImportKind::Settings, "settings.json".to_string()),
                (ImportKind::Keymap, "keymap.json".to_string()),
                (ImportKind::Theme, "a.json".to_string()),
                (ImportKind::Theme, "b.json".to_string()),
            ]
        );
    }

    #[test]
    fn other_files_are_never_listed_or_touched() {
        let dir = tempfile::tempdir().unwrap();
        let credentials = dir.path().join("credentials.json");
        fs::write(&credentials, "secret").unwrap();
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o000)).unwrap();
        fs::write(dir.path().join(".env"), "KEY=1").unwrap();
        fs::create_dir(dir.path().join("secrets")).unwrap();
        fs::write(dir.path().join("secrets/token"), "t").unwrap();
        fs::create_dir(dir.path().join("themes")).unwrap();
        fs::write(dir.path().join("themes/notes.txt"), "n").unwrap();
        let files = discover(dir.path()).expect("discover succeeds");
        assert!(files.is_empty(), "{files:?}");
    }

    #[test]
    fn single_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, "{}").unwrap();
        let files = discover(&path).unwrap();
        assert_eq!(
            files,
            vec![SourceFile {
                kind: ImportKind::Settings,
                path
            }]
        );
    }

    #[test]
    fn single_theme_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.json");
        fs::write(&path, "{}").unwrap();
        let files = discover(&path).unwrap();
        assert_eq!(
            files,
            vec![SourceFile {
                kind: ImportKind::Theme,
                path
            }]
        );
    }

    #[test]
    fn non_json_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, "x").unwrap();
        let problem = discover(&path).unwrap_err();
        assert_eq!(problem.file, path);
        assert_eq!(
            problem.message,
            "not a bongos settings, keymap or theme file"
        );
    }

    #[test]
    fn empty_folder_gives_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(discover(dir.path()).unwrap(), Vec::new());
    }
}
