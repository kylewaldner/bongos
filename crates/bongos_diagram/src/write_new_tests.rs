//! `write_new` against real files in a temporary directory, with the link step injected for the
//! filesystems that cannot hard link and for other failures.

use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Barrier;

use tempfile::TempDir;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::{ENOTSUP, EPERM, EXDEV};
use super::{create_new_with, write_new, write_new_with};

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn target(dir: &TempDir) -> PathBuf {
    dir.path().join("canvas.canvas")
}

/// Asserts the directory holds only `canvas.canvas`: no temporary file was left.
fn assert_only_target(dir: &TempDir) {
    assert_eq!(names(dir.path()), vec!["canvas.canvas".to_string()]);
}

#[test]
fn writes_a_new_file_and_leaves_no_temporary_file() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    write_new(&path, b"first").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"first");
    assert_only_target(&dir);
}

#[test]
fn an_existing_file_is_not_replaced() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    std::fs::write(&path, b"original").unwrap();
    let error = write_new(&path, b"other").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_only_target(&dir);
}

#[test]
fn two_racing_writers_have_exactly_one_winner() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    let barrier = Barrier::new(2);
    let results: Vec<io::Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = [&b"from thread zero"[..], &b"from thread one"[..]]
            .into_iter()
            .map(|bytes| {
                let (path, barrier) = (&path, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    write_new(path, bytes)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    let winners: Vec<usize> = (0..2).filter(|&index| results[index].is_ok()).collect();
    assert_eq!(winners.len(), 1, "results: {results:?}");
    let loser = &results[1 - winners[0]];
    assert_eq!(
        loser.as_ref().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let expected: &[u8] = [&b"from thread zero"[..], &b"from thread one"[..]][winners[0]];
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_only_target(&dir);
}

#[test]
fn an_unsupported_link_falls_back_to_create_new() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    write_new_with(&path, b"fallback", |_, _| {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    })
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"fallback");
    assert_only_target(&dir);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn eperm_enotsup_and_exdev_link_errors_fall_back_to_create_new() {
    for code in [EPERM, ENOTSUP, EXDEV] {
        let dir = TempDir::new().unwrap();
        let path = target(&dir);
        write_new_with(&path, b"fallback", |_, _| {
            Err(io::Error::from_raw_os_error(code))
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"fallback", "code {code}");
        assert_only_target(&dir);
    }
}

#[test]
fn an_already_exists_link_error_is_returned_without_fallback() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    let error = write_new_with(&path, b"never", |_, _| {
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert!(!path.exists(), "the fallback must not create the target");
    assert!(names(dir.path()).is_empty());
}

#[test]
fn other_link_errors_are_returned_without_fallback() {
    let errors: [fn() -> io::Error; 2] = [
        || io::Error::from(io::ErrorKind::PermissionDenied),
        || io::Error::from_raw_os_error(5),
    ];
    for make in errors {
        let dir = TempDir::new().unwrap();
        let path = target(&dir);
        let expected = make();
        let error = write_new_with(&path, b"never", |_, _| Err(make())).unwrap_err();
        assert_eq!(error.kind(), expected.kind());
        assert_eq!(error.raw_os_error(), expected.raw_os_error());
        assert!(!path.exists(), "the fallback must not create the target");
        assert!(names(dir.path()).is_empty());
    }
}

#[test]
fn the_fallback_onto_an_existing_file_fails_and_leaves_it() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    std::fs::write(&path, b"original").unwrap();
    let error = write_new_with(&path, b"other", |_, _| {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_only_target(&dir);
}

#[test]
fn the_link_sees_the_synced_temporary_file_and_the_target() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    let seen = Cell::new(false);
    write_new_with(&path, b"bytes", |temp, link_target| {
        seen.set(true);
        assert_eq!(std::fs::read(temp).unwrap(), b"bytes");
        assert_eq!(link_target, path);
        assert_eq!(temp.parent(), path.parent());
        std::fs::hard_link(temp, link_target)
    })
    .unwrap();
    assert!(seen.get());
    assert_only_target(&dir);
}

#[test]
fn a_failed_cleanup_after_the_link_still_succeeds() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    // The link step also removes the temporary file, so the cleanup after it fails (not found).
    write_new_with(&path, b"linked", |temp, link_target| {
        std::fs::hard_link(temp, link_target)?;
        std::fs::remove_file(temp)
    })
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"linked");
    assert_only_target(&dir);
}

#[test]
fn a_failed_in_place_write_removes_the_file_it_created() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    let error = create_new_with(&path, |_| Err(io::Error::from_raw_os_error(5))).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(5));
    assert!(names(dir.path()).is_empty(), "the short file was left");
}

#[test]
fn a_failed_in_place_write_never_removes_a_file_it_did_not_create() {
    let dir = TempDir::new().unwrap();
    let path = target(&dir);
    std::fs::write(&path, b"original").unwrap();
    let error = create_new_with(&path, |_| Ok(())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
}
