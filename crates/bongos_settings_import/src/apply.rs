//! Writes a planned import: every new file goes to a temp beside its destination, every
//! destination that exists is backed up, and only then are the temps renamed into place.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::{BackupStamp, ImportKind, ImportOutcome, ImportPlan};

const MAX_LINK_DEPTH: usize = 40;

/// Why an import did not complete.
#[derive(Debug)]
pub enum ApplyError {
    /// A new file could not be written; nothing was replaced.
    Write { path: PathBuf, error: io::Error },
    /// A destination could not be backed up; nothing was replaced.
    Backup { path: PathBuf, error: io::Error },
    /// Some files were replaced before a rename failed.
    Partial {
        replaced: Vec<PathBuf>,
        not_replaced: Vec<PathBuf>,
        /// Each backed-up destination with its backup.
        backups: Vec<(PathBuf, PathBuf)>,
        error: io::Error,
    },
}

fn join_paths<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> String {
    paths
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::Write { path, error } => write!(
                f,
                "Nothing was imported. Could not write {}: {error}",
                path.display()
            ),
            ApplyError::Backup { path, error } => write!(
                f,
                "Nothing was imported. Could not back up {}: {error}",
                path.display()
            ),
            ApplyError::Partial {
                replaced,
                not_replaced,
                backups,
                error,
            } => {
                write!(f, "The import stopped partway: {error}.")?;
                if !replaced.is_empty() {
                    write!(f, " Replaced: {}.", join_paths(replaced.iter()))?;
                }
                if !not_replaced.is_empty() {
                    write!(f, " Not replaced: {}.", join_paths(not_replaced.iter()))?;
                }
                if !backups.is_empty() {
                    let lines: Vec<String> = backups
                        .iter()
                        .map(|(destination, backup)| {
                            format!("{} in {}", destination.display(), backup.display())
                        })
                        .collect();
                    write!(f, " Backups: {}.", lines.join(", "))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ApplyError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Copy,
    Fsync,
    Rename,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct FailAt {
    op: Operation,
    /// 1-based count of operations of this kind.
    nth: usize,
}

#[cfg(test)]
thread_local! {
    static FAIL_AT: std::cell::Cell<Option<FailAt>> = const { std::cell::Cell::new(None) };
    static COUNTS: std::cell::Cell<[usize; 3]> = const { std::cell::Cell::new([0; 3]) };
}

#[cfg(test)]
fn set_fail_at(fail_at: Option<FailAt>) {
    FAIL_AT.with(|cell| cell.set(fail_at));
    COUNTS.with(|cell| cell.set([0; 3]));
}

#[cfg(test)]
fn check_fault(op: Operation) -> io::Result<()> {
    let index = match op {
        Operation::Copy => 0,
        Operation::Fsync => 1,
        Operation::Rename => 2,
    };
    let count = COUNTS.with(|cell| {
        let mut counts = cell.get();
        counts[index] += 1;
        cell.set(counts);
        counts[index]
    });
    match FAIL_AT.with(|cell| cell.get()) {
        Some(fail_at) if fail_at.op == op && fail_at.nth == count => {
            Err(io::Error::other(format!("injected {op:?} failure")))
        }
        _ => Ok(()),
    }
}

#[cfg(not(test))]
#[inline(always)]
fn check_fault(_op: Operation) -> io::Result<()> {
    Ok(())
}

/// Cleanup after a failure is best effort: the failure being reported matters more than a
/// leftover file, and a missing file is already the wanted state.
fn remove_best_effort(path: &Path) {
    fs::remove_file(path).ok();
}

fn file_name(path: &Path) -> io::Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::other(format!("{} has no file name", path.display())))
}

/// A symlinked destination is written through: the file that receives the new contents is
/// the link's final target, so the link itself stays.
fn resolve_write_path(destination: &Path) -> io::Result<PathBuf> {
    let mut path = destination.to_path_buf();
    for _ in 0..MAX_LINK_DEPTH {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::read_link(&path)?;
                path = match path.parent() {
                    Some(parent) => parent.join(target),
                    None => target,
                };
            }
            _ => return Ok(path),
        }
    }
    Err(io::Error::other(format!(
        "{} has too many levels of symbolic links",
        destination.display()
    )))
}

fn temp_path(write_path: &Path) -> io::Result<PathBuf> {
    let name = file_name(write_path)?;
    Ok(write_path.with_file_name(format!(".{name}.bongos-import")))
}

fn write_temp(temp: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = temp.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::remove_file(temp) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)?;
    file.write_all(contents)?;
    check_fault(Operation::Fsync)?;
    file.sync_all()
}

/// Creates the backup file and returns its path; the caller owns it from the moment it exists,
/// so a failed copy still reports the path for cleanup.
fn create_backup(
    destination: &Path,
    source: &Path,
    stamp: &BackupStamp,
    created: &mut Option<PathBuf>,
) -> io::Result<PathBuf> {
    let name = file_name(destination)?;
    let mut attempt = 1usize;
    let (backup, mut file) = loop {
        let backup_name = if attempt == 1 {
            format!("{name}.{}.bak", stamp.as_str())
        } else {
            format!("{name}.{}-{attempt}.bak", stamp.as_str())
        };
        let backup = destination.with_file_name(backup_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(file) => break (backup, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    };
    *created = Some(backup.clone());
    check_fault(Operation::Copy)?;
    let mut reader = fs::File::open(source)?;
    io::copy(&mut reader, &mut file)?;
    check_fault(Operation::Fsync)?;
    file.sync_all()?;
    Ok(backup)
}

fn rename_order(kind: ImportKind) -> u8 {
    match kind {
        ImportKind::Theme => 0,
        ImportKind::Keymap => 1,
        ImportKind::Settings => 2,
    }
}

struct Staged {
    kind: ImportKind,
    destination: PathBuf,
    write_path: PathBuf,
    temp: PathBuf,
    backup: Option<PathBuf>,
}

/// Writes the plan into the config directory, backing up every file it replaces.
pub fn apply(plan: &ImportPlan, stamp: &BackupStamp) -> Result<ImportOutcome, ApplyError> {
    let mut staged: Vec<Staged> = Vec::with_capacity(plan.files.len());
    for file in &plan.files {
        let destination = file.destination.clone();
        let result = resolve_write_path(&destination).and_then(|write_path| {
            let temp = temp_path(&write_path)?;
            Ok((write_path, temp))
        });
        let (write_path, temp) = match result {
            Ok(paths) => paths,
            Err(error) => {
                remove_staged(&staged);
                return Err(ApplyError::Write {
                    path: destination,
                    error,
                });
            }
        };
        if let Err(error) = write_temp(&temp, &file.contents) {
            remove_best_effort(&temp);
            remove_staged(&staged);
            return Err(ApplyError::Write {
                path: destination,
                error,
            });
        }
        staged.push(Staged {
            kind: file.kind,
            destination,
            write_path,
            temp,
            backup: None,
        });
    }

    // Whatever exists now is backed up, even if planning saw nothing there.
    for index in 0..staged.len() {
        let entry = &staged[index];
        if fs::symlink_metadata(&entry.write_path).is_err() {
            continue;
        }
        let mut created = None;
        match create_backup(&entry.destination, &entry.write_path, stamp, &mut created) {
            Ok(backup) => staged[index].backup = Some(backup),
            Err(error) => {
                let path = entry.destination.clone();
                if let Some(created) = created {
                    remove_best_effort(&created);
                }
                remove_staged(&staged);
                return Err(ApplyError::Backup { path, error });
            }
        }
    }

    staged.sort_by_key(|entry| rename_order(entry.kind));
    let mut replaced_so_far = Vec::new();
    for index in 0..staged.len() {
        let entry = &staged[index];
        let result = check_fault(Operation::Rename)
            .and_then(|()| fs::rename(&entry.temp, &entry.write_path));
        if let Err(error) = result {
            let remaining = &staged[index..];
            for entry in remaining {
                remove_best_effort(&entry.temp);
            }
            return Err(ApplyError::Partial {
                replaced: replaced_so_far,
                not_replaced: remaining
                    .iter()
                    .map(|entry| entry.destination.clone())
                    .collect(),
                backups: staged
                    .iter()
                    .filter_map(|entry| {
                        let backup = entry.backup.clone()?;
                        Some((entry.destination.clone(), backup))
                    })
                    .collect(),
                error,
            });
        }
        replaced_so_far.push(entry.destination.clone());
    }

    let mut outcome = ImportOutcome {
        replaced: Vec::new(),
        added: Vec::new(),
    };
    for entry in staged {
        match entry.backup {
            Some(backup) => outcome.replaced.push((entry.destination, backup)),
            None => outcome.added.push(entry.destination),
        }
    }
    Ok(outcome)
}

/// Removes the temps and the backups this run created; never any other file.
fn remove_staged(staged: &[Staged]) {
    for entry in staged {
        remove_best_effort(&entry.temp);
        if let Some(backup) = &entry.backup {
            remove_best_effort(backup);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlannedFile;
    use time::{Date, Month, PrimitiveDateTime, Time};

    struct ClearFault;

    impl Drop for ClearFault {
        fn drop(&mut self) {
            set_fail_at(None);
        }
    }

    fn fail_at(op: Operation, nth: usize) -> ClearFault {
        set_fail_at(Some(FailAt { op, nth }));
        ClearFault
    }

    fn stamp() -> BackupStamp {
        let date = Date::from_calendar_date(2026, Month::December, 14).unwrap();
        let time = Time::from_hms(10, 30, 5).unwrap();
        BackupStamp::new(PrimitiveDateTime::new(date, time).assume_utc())
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn planned(config: &Path, kind: ImportKind, name: &str, text: &str) -> PlannedFile {
        let destination = config.join(name);
        PlannedFile {
            kind,
            source: PathBuf::from("/src").join(name),
            replaces: fs::symlink_metadata(&destination).is_ok(),
            destination,
            contents: text.as_bytes().to_vec(),
        }
    }

    fn plan(config: &Path, files: Vec<PlannedFile>) -> ImportPlan {
        ImportPlan {
            config_dir: config.to_path_buf(),
            files,
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    const BACKUP: &str = "settings.json.20261214-103005.bak";

    #[test]
    fn backup_holds_the_old_contents_before_the_destination_is_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("settings.json"), "old");
        let plan = plan(
            &config,
            vec![planned(
                &config,
                ImportKind::Settings,
                "settings.json",
                "new",
            )],
        );

        {
            let _fault = fail_at(Operation::Rename, 1);
            let error = apply(&plan, &stamp()).unwrap_err();
            assert!(matches!(error, ApplyError::Partial { .. }), "{error}");
            assert_eq!(read(&config.join(BACKUP)), "old");
            assert_eq!(read(&config.join("settings.json")), "old");
            fs::remove_file(config.join(BACKUP)).unwrap();
        }

        let outcome = apply(&plan, &stamp()).unwrap();
        assert_eq!(
            outcome.replaced,
            vec![(config.join("settings.json"), config.join(BACKUP))]
        );
        assert!(outcome.added.is_empty());
        assert_eq!(read(&config.join(BACKUP)), "old");
        assert_eq!(read(&config.join("settings.json")), "new");
        assert_eq!(names(&config), vec!["settings.json", BACKUP]);
    }

    #[test]
    fn an_added_file_has_no_backup() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        fs::create_dir_all(&config).unwrap();
        let plan = plan(
            &config,
            vec![planned(&config, ImportKind::Keymap, "keymap.json", "[]")],
        );
        let outcome = apply(&plan, &stamp()).unwrap();
        assert!(outcome.replaced.is_empty());
        assert_eq!(outcome.added, vec![config.join("keymap.json")]);
        assert_eq!(names(&config), vec!["keymap.json"]);
        assert_eq!(read(&config.join("keymap.json")), "[]");
    }

    #[test]
    fn a_destination_that_appears_after_planning_is_backed_up() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let plan = plan(
            &config,
            vec![planned(
                &config,
                ImportKind::Settings,
                "settings.json",
                "new",
            )],
        );
        assert!(!plan.files[0].replaces);
        write(&config.join("settings.json"), "appeared");

        let outcome = apply(&plan, &stamp()).unwrap();
        assert_eq!(
            outcome.replaced,
            vec![(config.join("settings.json"), config.join(BACKUP))]
        );
        assert_eq!(read(&config.join(BACKUP)), "appeared");
        assert_eq!(read(&config.join("settings.json")), "new");
    }

    #[test]
    fn two_applies_with_one_stamp_number_the_second_backup() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("settings.json"), "first");
        let plan = plan(
            &config,
            vec![planned(
                &config,
                ImportKind::Settings,
                "settings.json",
                "second",
            )],
        );
        apply(&plan, &stamp()).unwrap();
        let outcome = apply(&plan, &stamp()).unwrap();
        let second = config.join("settings.json.20261214-103005-2.bak");
        assert_eq!(
            outcome.replaced,
            vec![(config.join("settings.json"), second.clone())]
        );
        assert_eq!(read(&config.join(BACKUP)), "first");
        assert_eq!(read(&second), "second");
        assert_eq!(read(&config.join("settings.json")), "second");
    }

    #[test]
    fn a_stale_temp_is_removed() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let stale = config.join(".keymap.json.bongos-import");
        write(
            &stale,
            "stale leftover that is longer than the new contents",
        );
        let plan = plan(
            &config,
            vec![planned(&config, ImportKind::Keymap, "keymap.json", "[]")],
        );
        apply(&plan, &stamp()).unwrap();
        assert_eq!(read(&config.join("keymap.json")), "[]");
        assert_eq!(names(&config), vec!["keymap.json"]);
    }

    #[test]
    fn a_failed_backup_removes_the_backups_made_and_replaces_nothing() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("settings.json"), "old settings");
        write(&config.join("keymap.json"), "old keymap");
        write(&config.join("themes/a.json"), "old theme");
        let earlier = config.join("keymap.json.20200101-000000.bak");
        write(&earlier, "an earlier backup");
        let plan = plan(
            &config,
            vec![
                planned(&config, ImportKind::Settings, "settings.json", "new"),
                planned(&config, ImportKind::Keymap, "keymap.json", "new"),
                planned(&config, ImportKind::Theme, "themes/a.json", "new"),
            ],
        );

        let _fault = fail_at(Operation::Copy, 2);
        let error = apply(&plan, &stamp()).unwrap_err();
        match &error {
            ApplyError::Backup { path, .. } => assert_eq!(path, &config.join("keymap.json")),
            other => panic!("unexpected error: {other}"),
        }
        assert!(error.to_string().starts_with("Nothing was imported."));
        assert_eq!(
            names(&config),
            vec![
                "keymap.json",
                "keymap.json.20200101-000000.bak",
                "settings.json",
                "themes"
            ]
        );
        assert_eq!(names(&config.join("themes")), vec!["a.json"]);
        assert_eq!(read(&config.join("settings.json")), "old settings");
        assert_eq!(read(&config.join("keymap.json")), "old keymap");
        assert_eq!(read(&config.join("themes/a.json")), "old theme");
        assert_eq!(read(&earlier), "an earlier backup");
    }

    #[test]
    fn a_failed_rename_reports_what_was_replaced_and_the_backups() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        write(&config.join("settings.json"), "old settings");
        write(&config.join("themes/a.json"), "old theme");
        let plan = plan(
            &config,
            vec![
                planned(
                    &config,
                    ImportKind::Settings,
                    "settings.json",
                    "new settings",
                ),
                planned(&config, ImportKind::Keymap, "keymap.json", "new keymap"),
                planned(&config, ImportKind::Theme, "themes/a.json", "new theme"),
            ],
        );

        let _fault = fail_at(Operation::Rename, 2);
        let error = apply(&plan, &stamp()).unwrap_err();
        let theme_backup = config.join("themes/a.json.20261214-103005.bak");
        let settings_backup = config.join(BACKUP);
        match &error {
            ApplyError::Partial {
                replaced,
                not_replaced,
                backups,
                ..
            } => {
                assert_eq!(replaced, &vec![config.join("themes/a.json")]);
                assert_eq!(
                    not_replaced,
                    &vec![config.join("keymap.json"), config.join("settings.json")]
                );
                assert_eq!(
                    backups,
                    &vec![
                        (config.join("themes/a.json"), theme_backup.clone()),
                        (config.join("settings.json"), settings_backup.clone()),
                    ]
                );
            }
            other => panic!("unexpected error: {other}"),
        }
        let message = error.to_string();
        assert!(
            message.contains(&format!(
                "Replaced: {}.",
                config.join("themes/a.json").display()
            )),
            "{message}"
        );
        assert!(
            message.contains(&theme_backup.display().to_string()),
            "{message}"
        );
        assert!(
            message.contains(&settings_backup.display().to_string()),
            "{message}"
        );
        assert_eq!(read(&config.join("themes/a.json")), "new theme");
        assert_eq!(read(&config.join("settings.json")), "old settings");
        assert_eq!(read(&theme_backup), "old theme");
        assert_eq!(read(&settings_backup), "old settings");
        assert_eq!(names(&config), vec!["settings.json", BACKUP, "themes"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_destination_is_written_through() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let dotfiles = root.path().join("dotfiles");
        let target = dotfiles.join("settings.json");
        write(&target, "old");
        fs::create_dir_all(&config).unwrap();
        std::os::unix::fs::symlink(&target, config.join("settings.json")).unwrap();
        let plan = plan(
            &config,
            vec![planned(
                &config,
                ImportKind::Settings,
                "settings.json",
                "new",
            )],
        );

        let outcome = apply(&plan, &stamp()).unwrap();
        assert_eq!(
            outcome.replaced,
            vec![(config.join("settings.json"), config.join(BACKUP))]
        );
        assert!(
            fs::symlink_metadata(config.join("settings.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(read(&target), "new");
        assert_eq!(read(&config.join(BACKUP)), "old");
        assert_eq!(names(&dotfiles), vec!["settings.json"]);
    }

    #[test]
    fn a_missing_themes_folder_is_created() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let plan = plan(
            &config,
            vec![planned(&config, ImportKind::Theme, "themes/a.json", "{}")],
        );
        let outcome = apply(&plan, &stamp()).unwrap();
        assert_eq!(outcome.added, vec![config.join("themes/a.json")]);
        assert_eq!(read(&config.join("themes/a.json")), "{}");
    }
}
