//! Plans an import without writing anything: every source is checked and read
//! before the first file is touched, so a refusal leaves the config folder as it was.

use std::fs;
use std::io::Read;
use std::path::Path;

use crate::{ImportPlan, PlannedFile, Problem, SourceFile, SourceValidator};

const MAX_SOURCE_BYTES: u64 = 4 * 1024 * 1024;

fn problem(file: &Path, message: impl Into<String>) -> Problem {
    Problem {
        file: file.to_path_buf(),
        message: message.into(),
    }
}

fn read_source(path: &Path) -> Result<Vec<u8>, Problem> {
    let too_large = || problem(path, "larger than the 4 MiB limit");
    let metadata = fs::metadata(path).map_err(|error| problem(path, error.to_string()))?;
    if metadata.len() > MAX_SOURCE_BYTES {
        return Err(too_large());
    }
    let file = fs::File::open(path).map_err(|error| problem(path, error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| problem(path, error.to_string()))?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Checks and reads every source and returns what an import would write.
/// Nothing is written or created; the first problem refuses the whole import.
pub fn plan_import(
    sources: &[SourceFile],
    config_dir: &Path,
    validator: &dyn SourceValidator,
) -> Result<ImportPlan, Problem> {
    let canonical_config = fs::canonicalize(config_dir).ok();
    let mut files = Vec::with_capacity(sources.len());
    for source in sources {
        let destination = config_dir.join(source.destination_name());

        if let Some(canonical_config) = &canonical_config {
            let parent = source.path.parent().map(|parent| {
                if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                }
            });
            if let Some(canonical_parent) = parent.and_then(|parent| fs::canonicalize(parent).ok())
                && &canonical_parent == canonical_config
            {
                return Err(problem(&source.path, "this is the current config folder"));
            }
        }
        if let (Ok(canonical_source), Ok(canonical_destination)) = (
            fs::canonicalize(&source.path),
            fs::canonicalize(&destination),
        ) && canonical_source == canonical_destination
        {
            return Err(problem(
                &source.path,
                "this file is already the destination",
            ));
        }

        let bytes = read_source(&source.path)?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| problem(&source.path, "not valid UTF-8"))?;
        validator
            .check(source.kind, text)
            .map_err(|message| problem(&source.path, message))?;

        files.push(PlannedFile {
            kind: source.kind,
            source: source.path.clone(),
            replaces: fs::symlink_metadata(&destination).is_ok(),
            destination,
            contents: bytes,
        });
    }
    Ok(ImportPlan {
        config_dir: config_dir.to_path_buf(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ImportKind;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    struct Fake;

    impl SourceValidator for Fake {
        fn check(&self, kind: ImportKind, text: &str) -> Result<(), String> {
            if text.contains("INVALID") || (kind == ImportKind::Theme && text.contains("BADTHEME"))
            {
                Err("rejected by the validator".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn source(kind: ImportKind, path: PathBuf) -> SourceFile {
        SourceFile { kind, path }
    }

    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut map = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    map.insert(path.clone(), None);
                    stack.push(path);
                } else {
                    let contents = fs::read(&path).unwrap();
                    map.insert(path, Some(contents));
                }
            }
        }
        map
    }

    fn three_sources(dir: &Path) -> Vec<SourceFile> {
        write(&dir.join("settings.json"), "{}");
        write(&dir.join("keymap.json"), "[]");
        write(&dir.join("themes/a.json"), "{}");
        vec![
            source(ImportKind::Settings, dir.join("settings.json")),
            source(ImportKind::Keymap, dir.join("keymap.json")),
            source(ImportKind::Theme, dir.join("themes/a.json")),
        ]
    }

    #[test]
    fn plans_each_kind_and_marks_existing_destinations_as_replaced() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let config = root.path().join("config");
        let sources = three_sources(&src);
        write(&config.join("settings.json"), "old");
        write(&config.join("themes/a.json"), "old");

        let plan = plan_import(&sources, &config, &Fake).unwrap();
        assert_eq!(plan.config_dir, config);
        let kinds: Vec<_> = plan.files.iter().map(|file| file.kind).collect();
        assert_eq!(
            kinds,
            [ImportKind::Settings, ImportKind::Keymap, ImportKind::Theme]
        );
        let replaces: Vec<_> = plan.files.iter().map(|file| file.replaces).collect();
        assert_eq!(replaces, [true, false, true]);
        assert_eq!(plan.files[1].destination, config.join("keymap.json"));
        assert_eq!(plan.files[2].destination, config.join("themes/a.json"));
        assert_eq!(plan.files[1].contents, b"[]");
    }

    #[test]
    fn an_invalid_second_file_refuses_and_leaves_the_config_folder_unchanged() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let config = root.path().join("config");
        let sources = three_sources(&src);
        write(&src.join("keymap.json"), "INVALID");
        write(&config.join("settings.json"), "old");
        write(&config.join("themes/b.json"), "other");
        let before = snapshot(&config);

        let error = plan_import(&sources, &config, &Fake).unwrap_err();
        assert_eq!(error.file, src.join("keymap.json"));
        assert_eq!(error.message, "rejected by the validator");
        assert_eq!(snapshot(&config), before);
    }

    #[test]
    fn a_source_over_4_mib_or_not_utf8_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let big = root.path().join("settings.json");
        fs::write(&big, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
        let error =
            plan_import(&[source(ImportKind::Settings, big.clone())], &config, &Fake).unwrap_err();
        assert_eq!(error.file, big);
        assert!(error.message.contains("4 MiB"), "{}", error.message);

        let binary = root.path().join("keymap.json");
        fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        let error = plan_import(&[source(ImportKind::Keymap, binary)], &config, &Fake).unwrap_err();
        assert!(error.message.contains("UTF-8"), "{}", error.message);
    }

    #[test]
    fn a_source_folder_that_is_the_config_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("settings.json"), "{}");
        let respelled = config.join("..").join("config").join("settings.json");
        let error =
            plan_import(&[source(ImportKind::Settings, respelled)], &config, &Fake).unwrap_err();
        assert!(
            error.message.contains("current config folder"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_source_file_that_is_its_own_destination_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("themes/a.json"), "{}");
        let respelled = config
            .join("themes")
            .join("..")
            .join("themes")
            .join("a.json");
        let error =
            plan_import(&[source(ImportKind::Theme, respelled)], &config, &Fake).unwrap_err();
        assert!(
            error.message.contains("already the destination"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_theme_the_validator_rejects_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let theme = root.path().join("bad.json");
        fs::write(&theme, "BADTHEME").unwrap();
        let error =
            plan_import(&[source(ImportKind::Theme, theme.clone())], &config, &Fake).unwrap_err();
        assert_eq!(error.file, theme);
    }

    #[test]
    fn planning_creates_nothing_under_the_config_folder() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        let sources = three_sources(&src);

        let missing = root.path().join("missing");
        assert!(plan_import(&sources, &missing, &Fake).is_ok());
        assert!(!missing.exists());

        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(plan_import(&sources, &empty, &Fake).is_ok());
        assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);

        write(&src.join("themes/a.json"), "INVALID");
        assert!(plan_import(&sources, &empty, &Fake).is_err());
        assert!(plan_import(&sources, &missing, &Fake).is_err());
        assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);
        assert!(!missing.exists());
    }
}
