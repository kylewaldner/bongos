//! Import of settings, keymap and theme files into the bongos config directory.

mod apply;
pub use apply::{ApplyError, apply};
mod discover;
pub use discover::discover;
mod plan;
pub use plan::plan_import;

use std::fmt;
use std::path::{Path, PathBuf};

/// The kind of file being imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    Settings,
    Keymap,
    Theme,
}

/// A file found in the source directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub kind: ImportKind,
    pub path: PathBuf,
}

impl SourceFile {
    /// The destination path relative to the config directory.
    pub fn destination_name(&self) -> PathBuf {
        match self.kind {
            ImportKind::Settings => PathBuf::from("settings.json"),
            ImportKind::Keymap => PathBuf::from("keymap.json"),
            ImportKind::Theme => {
                let mut name = PathBuf::from("themes");
                if let Some(file_name) = self.path.file_name() {
                    name.push(file_name);
                }
                name
            }
        }
    }
}

/// A file that will be written by the import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub kind: ImportKind,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub contents: Vec<u8>,
    pub replaces: bool,
}

/// Everything an import will do, computed before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPlan {
    pub config_dir: PathBuf,
    pub files: Vec<PlannedFile>,
}

/// A source file that cannot be imported, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: PathBuf,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.message)
    }
}

impl std::error::Error for Problem {}

/// Checks that source text is acceptable for its kind.
pub trait SourceValidator {
    fn check(&self, kind: ImportKind, text: &str) -> Result<(), String>;
}

/// A backup folder stamp of the form `YYYYMMDD-HHMMSS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupStamp(String);

impl BackupStamp {
    pub fn new(time: time::OffsetDateTime) -> Self {
        Self(format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            time.year(),
            u8::from(time.month()),
            time.day(),
            time.hour(),
            time.minute(),
            time.second()
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What an import did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    /// Each replaced file with its backup.
    pub replaced: Vec<(PathBuf, PathBuf)>,
    pub added: Vec<PathBuf>,
}

/// The text of the confirmation prompt: files replaced, then files added.
pub fn confirm_detail(plan: &ImportPlan) -> String {
    let mut replaced = Vec::new();
    let mut added = Vec::new();
    for file in &plan.files {
        let relative = file
            .destination
            .strip_prefix(&plan.config_dir)
            .unwrap_or(&file.destination);
        let line = format!("- `{}`", relative.display());
        if file.replaces {
            replaced.push(line);
        } else {
            added.push(line);
        }
    }
    let mut sections = Vec::new();
    if !replaced.is_empty() {
        sections.push(format!("Replaced:\n\n{}", replaced.join("\n")));
    }
    if !added.is_empty() {
        sections.push(format!("Added:\n\n{}", added.join("\n")));
    }
    sections.join("\n\n")
}

/// The message shown after a successful import.
pub fn success_message(outcome: &ImportOutcome) -> String {
    let count = outcome.replaced.len() + outcome.added.len();
    let noun = if count == 1 { "file" } else { "files" };
    let mut message = format!("Imported {count} {noun}.");
    let mut folders: Vec<PathBuf> = Vec::new();
    for (_, backup) in &outcome.replaced {
        if let Some(parent) = backup.parent() {
            let parent = parent.to_path_buf();
            if !folders.contains(&parent) {
                folders.push(parent);
            }
        }
    }
    if !folders.is_empty() {
        let names: Vec<String> = folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect();
        let folder_noun = if names.len() == 1 {
            "folder"
        } else {
            "folders"
        };
        message.push_str(&format!(
            " Backups of the replaced files are in {folder_noun} {}.",
            names.join(", ")
        ));
    }
    message
}

/// The message shown when the source directory holds nothing to import.
pub fn nothing_found_message(path: &Path) -> String {
    format!(
        "No bongos settings, keymap or theme files were found in {}.",
        path.display()
    )
}

/// The message shown when an import is refused before anything is written.
pub fn refusal_message(problem: &Problem) -> String {
    format!("Nothing was imported. {problem}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month, PrimitiveDateTime, Time};

    fn sample_plan() -> ImportPlan {
        let file = |name: &str, replaces: bool| PlannedFile {
            kind: ImportKind::Settings,
            source: PathBuf::from("/src").join(name),
            destination: PathBuf::from("/cfg").join(name),
            contents: Vec::new(),
            replaces,
        };
        ImportPlan {
            config_dir: PathBuf::from("/cfg"),
            files: vec![
                file("themes/new.json", false),
                file("settings.json", true),
                file("keymap.json", true),
            ],
        }
    }

    fn sample_outcome() -> ImportOutcome {
        ImportOutcome {
            replaced: vec![(
                PathBuf::from("/cfg/settings.json"),
                PathBuf::from("/cfg/backups/20261214-103005/settings.json"),
            )],
            added: vec![PathBuf::from("/cfg/themes/new.json")],
        }
    }

    fn sample_problem() -> Problem {
        Problem {
            file: PathBuf::from("/src/settings.json"),
            message: "expected a value at line 3".to_string(),
        }
    }

    #[test]
    fn stamp_uses_the_value_fields_zero_padded() {
        let date = Date::from_calendar_date(2026, Month::December, 4).unwrap();
        let time = Time::from_hms(10, 3, 5).unwrap();
        let stamp = BackupStamp::new(PrimitiveDateTime::new(date, time).assume_utc());
        assert_eq!(stamp.as_str(), "20261204-100305");
        let date = Date::from_calendar_date(2026, Month::December, 14).unwrap();
        let time = Time::from_hms(10, 30, 5).unwrap();
        let stamp = BackupStamp::new(PrimitiveDateTime::new(date, time).assume_utc());
        assert_eq!(stamp.as_str(), "20261214-103005");
    }

    #[test]
    fn confirm_detail_lists_replaced_before_added_relative_to_config() {
        let detail = confirm_detail(&sample_plan());
        assert_eq!(
            detail,
            "Replaced:\n\n- `settings.json`\n- `keymap.json`\n\nAdded:\n\n- `themes/new.json`"
        );
    }

    #[test]
    fn success_message_names_the_backup_folder() {
        let message = success_message(&sample_outcome());
        assert!(message.starts_with("Imported 2 files."), "{message}");
        assert!(
            message.contains("/cfg/backups/20261214-103005"),
            "{message}"
        );
    }

    #[test]
    fn refusal_message_names_file_and_problem() {
        let message = refusal_message(&sample_problem());
        assert_eq!(
            message,
            "Nothing was imported. /src/settings.json: expected a value at line 3"
        );
    }

    #[test]
    fn no_message_contains_the_banned_word() {
        let messages = [
            confirm_detail(&sample_plan()),
            success_message(&sample_outcome()),
            nothing_found_message(Path::new("/src")),
            refusal_message(&sample_problem()),
        ];
        let banned = ["z", "ed"].concat();
        for message in messages {
            assert!(
                !message.to_lowercase().contains(banned.as_str()),
                "{message}"
            );
        }
    }
}
