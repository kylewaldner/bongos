use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Barrier;

use tempfile::TempDir;

use crate::fs::{
    FileMode, WriteOptions, create_atomic, write_atomic, write_atomic_checked,
    write_atomic_checked_with_options, write_atomic_with, write_atomic_with_options,
    write_if_absent,
};

fn names_in(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn write_atomic_creates_and_replaces_without_leaving_temp_files() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    write_atomic(&path, b"first").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"first");
    write_atomic(&path, b"second, longer").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second, longer");
    write_atomic(&path, b"").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"");
    assert_eq!(names_in(directory.path()), ["task.toml"]);
}

#[test]
fn write_atomic_names_its_temp_file() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    let mut seen = None;
    write_atomic_with(&path, |file| {
        seen = Some(names_in(directory.path()));
        file.write_all(b"new")
    })
    .unwrap();
    let seen = seen.unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].starts_with(&format!(".task.toml.tmp-{}-", std::process::id())),
        "{}",
        seen[0]
    );
    // The random part is 8 characters.
    let random = seen[0]
        .strip_prefix(&format!(".task.toml.tmp-{}-", std::process::id()))
        .unwrap();
    assert_eq!(random.len(), 8, "{random}");
    assert_eq!(names_in(directory.path()), ["task.toml"]);
}

#[test]
fn failed_temp_write_leaves_the_old_file_and_no_temp_file() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    fs::write(&path, "old").unwrap();
    let error = write_atomic_with(&path, |file| {
        file.write_all(b"partial")?;
        Err(io::Error::other("disk full"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "disk full");
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(names_in(directory.path()), ["task.toml"]);
}

#[test]
fn failed_temp_write_of_a_new_file_creates_nothing() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    let error = write_atomic_with(&path, |_| Err(io::Error::other("disk full"))).unwrap_err();
    assert_eq!(error.to_string(), "disk full");
    assert!(names_in(directory.path()).is_empty());
}

#[test]
fn write_atomic_into_a_missing_directory_fails_cleanly() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("absent").join("task.toml");
    assert!(write_atomic(&path, b"x").is_err());
    assert!(names_in(directory.path()).is_empty());
}

#[test]
fn write_atomic_to_a_path_without_a_file_name_fails() {
    let error = write_atomic(Path::new("/"), b"x").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_failing_check_leaves_the_target_untouched_and_no_temp_file() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    fs::write(&path, "old").unwrap();
    let error =
        write_atomic_checked(&path, b"new", || Err(io::Error::other("changed"))).unwrap_err();
    assert_eq!(error.to_string(), "changed");
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(names_in(directory.path()), ["task.toml"]);

    let absent = directory.path().join("other.toml");
    write_atomic_checked(&absent, b"new", || Err(io::Error::other("changed"))).unwrap_err();
    assert_eq!(names_in(directory.path()), ["task.toml"]);
}

#[test]
fn a_passing_check_runs_once_and_the_write_lands() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    let mut runs = 0;
    write_atomic_checked(&path, b"new", || {
        runs += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(runs, 1);
    assert_eq!(fs::read(&path).unwrap(), b"new");
    assert_eq!(names_in(directory.path()), ["task.toml"]);
}

#[test]
fn the_check_runs_after_the_temp_file_is_written() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("task.toml");
    fs::write(&path, "old").unwrap();
    write_atomic_checked(&path, b"new", || {
        // The target still has the old content and the new bytes wait in a temp file.
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let names = names_in(directory.path());
        let temp = names.iter().find(|name| name.starts_with('.')).unwrap();
        assert_eq!(fs::read(directory.path().join(temp)).unwrap(), b"new");
        Ok(())
    })
    .unwrap();
}

#[test]
fn concurrent_writers_use_distinct_temp_files_and_the_last_rename_wins() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("shared.json");
    // Both writers hold a temp file at the same moment: neither can start renaming before the
    // other has created its own.
    let barrier = Barrier::new(2);
    let seen = std::thread::scope(|scope| {
        let writers: Vec<_> = [b"from the first".as_slice(), b"from the second".as_slice()]
            .into_iter()
            .map(|bytes| {
                let (path, barrier, directory) = (&path, &barrier, directory.path());
                scope.spawn(move || {
                    let mut names = Vec::new();
                    write_atomic_with(path, |file| {
                        file.write_all(bytes)?;
                        barrier.wait();
                        names = names_in(directory);
                        barrier.wait();
                        Ok(())
                    })
                    .unwrap();
                    names
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect::<Vec<_>>()
    });
    for names in &seen {
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(
            names
                .iter()
                .all(|name| name.starts_with(".shared.json.tmp-"))
        );
        assert_ne!(names[0], names[1]);
    }
    let content = fs::read(&path).unwrap();
    assert!(
        content == b"from the first" || content == b"from the second",
        "{}",
        String::from_utf8_lossy(&content)
    );
    assert_eq!(names_in(directory.path()), ["shared.json"]);
}

#[test]
fn many_concurrent_writes_leave_one_whole_file_and_no_temp_files() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("shared.json");
    let barrier = Barrier::new(4);
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let (path, barrier) = (&path, &barrier);
            scope.spawn(move || {
                barrier.wait();
                for round in 0..8 {
                    let text = format!("writer {writer} round {round}\n").repeat(50);
                    write_atomic(path, text.as_bytes()).unwrap();
                }
            });
        }
    });
    let content = fs::read_to_string(&path).unwrap();
    let first_line = content.lines().next().unwrap();
    assert_eq!(content, format!("{first_line}\n").repeat(50));
    assert_eq!(names_in(directory.path()), ["shared.json"]);
}

#[cfg(unix)]
mod modes {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn options(mode: FileMode) -> WriteOptions {
        WriteOptions { mode }
    }

    /// The mode `File::create` gives a new file here: 0666 less the umask.
    fn umask_mode(directory: &Path) -> u32 {
        let probe = directory.join("probe");
        fs::File::create(&probe).unwrap();
        let mode = mode_of(&probe);
        fs::remove_file(&probe).unwrap();
        mode
    }

    fn existing(directory: &Path, mode: u32) -> std::path::PathBuf {
        let path = directory.join("task.toml");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn the_default_mode_is_keep_or_private() {
        assert_eq!(FileMode::default(), FileMode::KeepOrPrivate);
        assert_eq!(WriteOptions::default().mode, FileMode::KeepOrPrivate);
    }

    #[test]
    fn keep_or_private_makes_a_new_file_private() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("task.toml");
        write_atomic_with_options(&path, b"new", options(FileMode::KeepOrPrivate)).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        let path = directory.path().join("plain.toml");
        write_atomic(&path, b"new").unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    fn keep_or_private_keeps_the_mode_of_an_existing_file() {
        let directory = TempDir::new().unwrap();
        let path = existing(directory.path(), 0o644);
        write_atomic_with_options(&path, b"new", options(FileMode::KeepOrPrivate)).unwrap();
        assert_eq!(mode_of(&path), 0o644);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        write_atomic(&path, b"newer").unwrap();
        assert_eq!(mode_of(&path), 0o644);
    }

    #[test]
    fn keep_or_umask_gives_a_new_file_the_umask_mode() {
        let directory = TempDir::new().unwrap();
        let expected = umask_mode(directory.path());
        let path = directory.path().join("task.toml");
        write_atomic_with_options(&path, b"new", options(FileMode::KeepOrUmask)).unwrap();
        assert_eq!(mode_of(&path), expected);
        assert_eq!(names_in(directory.path()), ["task.toml"]);
    }

    #[test]
    fn keep_or_umask_keeps_the_mode_of_an_existing_file() {
        let directory = TempDir::new().unwrap();
        let path = existing(directory.path(), 0o640);
        write_atomic_with_options(&path, b"new", options(FileMode::KeepOrUmask)).unwrap();
        assert_eq!(mode_of(&path), 0o640);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn keep_or_umask_does_not_copy_the_mode_of_a_symlink_target() {
        let directory = TempDir::new().unwrap();
        let expected = umask_mode(directory.path());
        let pointed_at = existing(directory.path(), 0o4755);
        let path = directory.path().join("link.toml");
        std::os::unix::fs::symlink(&pointed_at, &path).unwrap();
        write_atomic_with_options(&path, b"new", options(FileMode::KeepOrUmask)).unwrap();
        assert_eq!(mode_of(&path), expected);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn always_private_makes_a_new_file_private() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("task.toml");
        write_atomic_with_options(&path, b"new", options(FileMode::AlwaysPrivate)).unwrap();
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    fn always_private_resets_the_mode_of_an_existing_file() {
        let directory = TempDir::new().unwrap();
        let path = existing(directory.path(), 0o644);
        write_atomic_with_options(&path, b"new", options(FileMode::AlwaysPrivate)).unwrap();
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn the_checked_form_applies_the_mode_too() {
        let directory = TempDir::new().unwrap();
        let path = existing(directory.path(), 0o644);
        write_atomic_checked_with_options(&path, b"new", options(FileMode::AlwaysPrivate), || {
            Ok(())
        })
        .unwrap();
        assert_eq!(mode_of(&path), 0o600);
        let expected = umask_mode(directory.path());
        let fresh = directory.path().join("fresh.toml");
        write_atomic_checked_with_options(
            &fresh,
            b"new",
            options(FileMode::KeepOrUmask),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(mode_of(&fresh), expected);
    }

    #[test]
    fn a_failure_with_any_mode_leaves_the_target_and_its_mode() {
        let directory = TempDir::new().unwrap();
        for mode in [
            FileMode::KeepOrPrivate,
            FileMode::KeepOrUmask,
            FileMode::AlwaysPrivate,
        ] {
            let path = existing(directory.path(), 0o644);
            write_atomic_checked_with_options(&path, b"new", options(mode), || {
                Err(io::Error::other("changed"))
            })
            .unwrap_err();
            assert_eq!(fs::read(&path).unwrap(), b"old", "{mode:?}");
            assert_eq!(mode_of(&path), 0o644, "{mode:?}");
            assert_eq!(names_in(directory.path()), ["task.toml"], "{mode:?}");
        }
    }
}

#[test]
fn write_if_absent_creates_directories_and_never_overwrites() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("nested").join("settings.json");
    assert!(write_if_absent(&path, "first").unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "first");
    assert!(!write_if_absent(&path, "second").unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "first");
}

#[test]
fn create_atomic_creates_once_and_leaves_the_content_and_no_temp_files() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("marker");
    assert!(create_atomic(&path, b"first").unwrap());
    assert!(!create_atomic(&path, b"second").unwrap());
    assert_eq!(fs::read(&path).unwrap(), b"first");
    assert_eq!(names_in(directory.path()), ["marker"]);
}

#[test]
fn create_atomic_does_not_create_the_parent_directory() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("missing").join("marker");
    create_atomic(&path, b"x").unwrap_err();
    assert!(!directory.path().join("missing").exists());
}

#[cfg(unix)]
#[test]
fn create_atomic_does_not_replace_a_symlink() {
    let directory = TempDir::new().unwrap();
    let target = directory.path().join("target");
    let path = directory.path().join("marker");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(!create_atomic(&path, b"x").unwrap());
    assert!(!target.exists());
}

#[test]
fn create_atomic_concurrent_callers_yield_exactly_one_creator() {
    const THREADS: usize = 8;
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("marker");
    let barrier = Barrier::new(THREADS);
    let created: Vec<(usize, bool)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|index| {
                let (path, barrier) = (&path, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let content = format!("owner {index}");
                    (index, create_atomic(path, content.as_bytes()).unwrap())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    let winners: Vec<usize> = created
        .iter()
        .filter(|(_, c)| *c)
        .map(|(i, _)| *i)
        .collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("owner {}", winners[0])
    );
    assert_eq!(names_in(directory.path()), ["marker"]);
}
