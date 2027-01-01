use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use tempfile::TempDir;

use super::*;

fn lock_path(dir: &TempDir) -> PathBuf {
    dir.path().join("test.lock")
}

fn open_new(path: &Path) -> LockFile {
    LockFile::open(path, LockOptions::default())
        .expect("open")
        .expect("created")
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn first_open_creates_a_private_file() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    assert!(!path.exists());
    let lock = open_new(&path);
    assert_eq!(lock.path(), path);
    assert_eq!(fs::read(&path).unwrap(), b"");
    assert_eq!(mode_of(&path), 0o600);
}

#[cfg(unix)]
#[test]
fn created_file_gets_no_bits_beyond_the_asked_mode() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    LockFile::open(&path, LockOptions::default().mode(0o640))
        .unwrap()
        .unwrap();
    // The umask may clear group bits, so only the upper bound and the owner bits are certain.
    let mode = mode_of(&path);
    assert_eq!(mode & !0o640, 0, "{mode:o}");
    assert_eq!(mode & 0o600, 0o600, "{mode:o}");
}

#[cfg(unix)]
#[test]
fn existing_file_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    fs::write(&path, "").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    open_new(&path);
    assert_eq!(mode_of(&path), 0o644);
}

#[cfg(unix)]
#[test]
fn open_refuses_a_symbolic_link() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("target");
    fs::write(&target, "").unwrap();
    let path = lock_path(&dir);
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(LockFile::open(&path, LockOptions::default()).is_err());
    assert!(LockFile::open(&path, LockOptions::default().existing_only(true)).is_err());
}

#[test]
fn existing_only_on_a_missing_file_is_none_and_creates_nothing() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let options = LockOptions::default().existing_only(true);
    assert!(LockFile::open(&path, options).unwrap().is_none());
    assert!(!path.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn existing_only_opens_an_existing_file() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    open_new(&path);
    let options = LockOptions::default().existing_only(true);
    let lock = LockFile::open(&path, options).unwrap().expect("exists");
    assert!(lock.try_lock().unwrap().is_some());
}

#[cfg(unix)]
#[test]
fn read_only_locks_a_file_that_is_not_writable() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    fs::write(&path, "").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let options = LockOptions::default().read_only(true);
    let lock = LockFile::open(&path, options).unwrap().expect("exists");
    let first = lock.try_lock().unwrap().expect("first lock");
    assert!(lock.try_lock().unwrap().is_none());
    drop(first);
    assert!(lock.try_lock().unwrap().is_some());
}

#[test]
fn read_only_does_not_create_a_missing_file() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let options = LockOptions::default().read_only(true);
    assert_eq!(
        LockFile::open(&path, options).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(!path.exists());
}

#[test]
fn open_does_not_create_the_parent_directory() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("missing").join("test.lock");
    let error = LockFile::open(&path, LockOptions::default()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!dir.path().join("missing").exists());
    // `existing_only` answers `None` for a missing parent too: the file is missing.
    let options = LockOptions::default().existing_only(true);
    assert!(LockFile::open(&path, options).unwrap().is_none());
}

#[test]
fn open_does_not_truncate() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    fs::write(&path, "42\n").unwrap();
    open_new(&path);
    assert_eq!(fs::read(&path).unwrap(), b"42\n");
}

#[test]
fn second_try_lock_is_none_until_the_first_guard_drops() {
    let dir = TempDir::new().unwrap();
    let lock = open_new(&lock_path(&dir));
    let first = lock.try_lock().unwrap().expect("first lock");
    assert!(lock.try_lock().unwrap().is_none());
    drop(first);
    let second = lock.try_lock().unwrap().expect("lock after release");
    assert!(lock.try_lock().unwrap().is_none());
    drop(second);
    assert!(lock.try_lock().unwrap().is_some());
}

#[test]
fn another_lock_file_for_the_same_path_finds_the_lock_held() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let one = open_new(&path);
    let other = open_new(&path);
    let guard = one.try_lock().unwrap().expect("lock");
    assert!(other.try_lock().unwrap().is_none());
    drop(guard);
    assert!(other.try_lock().unwrap().is_some());
}

#[test]
fn guard_outlives_its_lock_file() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let guard = open_new(&path).try_lock().unwrap().expect("lock");
    // The `LockFile` is gone; the lock is still held.
    assert!(open_new(&path).try_lock().unwrap().is_none());
    drop(guard);
    assert!(open_new(&path).try_lock().unwrap().is_some());
}

#[test]
fn file_stays_after_the_guard_and_the_lock_file_drop() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let lock = open_new(&path);
    let guard = lock.try_lock().unwrap().unwrap();
    guard.write_pid().unwrap();
    drop(guard);
    assert!(path.exists());
    drop(lock);
    assert!(path.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn lock_blocking_takes_a_free_lock() {
    let dir = TempDir::new().unwrap();
    let lock = open_new(&lock_path(&dir));
    let guard = lock.lock_blocking().unwrap();
    assert!(lock.try_lock().unwrap().is_none());
    drop(guard);
    assert!(lock.try_lock().unwrap().is_some());
}

#[test]
fn lock_blocking_waits_for_the_holder_to_release() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let holder = open_new(&path).try_lock().unwrap().expect("lock");
    let released = Arc::new(AtomicBool::new(false));
    let (started_sender, started) = mpsc::channel();
    let waiter = {
        let released = released.clone();
        thread::spawn(move || {
            let lock = open_new(&path);
            started_sender.send(()).unwrap();
            let guard = lock.lock_blocking().unwrap();
            // The lock can only come after the holder set the flag and dropped its guard.
            let was_released = released.load(Ordering::SeqCst);
            drop(guard);
            was_released
        })
    };
    started.recv().unwrap();
    released.store(true, Ordering::SeqCst);
    drop(holder);
    assert!(
        waiter.join().unwrap(),
        "lock_blocking returned while the lock was held"
    );
}

#[test]
fn lock_blocking_of_two_threads_hands_the_lock_over_in_turn() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let holder = open_new(&path).lock_blocking().unwrap();
    let (held_sender, held) = mpsc::channel();
    let (release_sender, release) = mpsc::channel::<()>();
    let other = {
        let path = path.clone();
        thread::spawn(move || {
            let lock = open_new(&path);
            let guard = lock.lock_blocking().unwrap();
            held_sender.send(()).unwrap();
            release.recv().unwrap();
            drop(guard);
        })
    };
    // The other thread holds the lock only after this one lets go.
    drop(holder);
    held.recv().unwrap();
    assert!(open_new(&path).try_lock().unwrap().is_none());
    release_sender.send(()).unwrap();
    other.join().unwrap();
    assert!(open_new(&path).try_lock().unwrap().is_some());
}

#[test]
fn write_pid_writes_the_pid_and_a_newline() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let lock = open_new(&path);
    let guard = lock.try_lock().unwrap().unwrap();
    guard.write_pid().unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        format!("{}\n", std::process::id()).into_bytes()
    );
    // Writing again leaves one pid, not two.
    guard.write_pid().unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        format!("{}\n", std::process::id()).into_bytes()
    );
}

#[test]
fn write_pid_leaves_no_stale_tail() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    fs::write(&path, "99999999999999999999 stale content\nmore\n").unwrap();
    let lock = open_new(&path);
    let guard = lock.try_lock().unwrap().unwrap();
    guard.write_pid().unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        format!("{}\n", std::process::id()).into_bytes()
    );
    assert_eq!(lock.holder_pid(), Some(std::process::id()));
}

#[test]
fn holder_pid_reads_the_raw_pid_whether_alive_or_not() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let lock = open_new(&path);
    assert_eq!(lock.holder_pid(), None);
    for (content, pid) in [
        ("42\n", Some(42)),
        ("42", Some(42)),
        ("  7 \n", Some(7)),
        ("4294967295\n", Some(u32::MAX)),
        ("", None),
        ("\n", None),
        ("0\n", None),
        ("-5\n", None),
        ("+5x\n", None),
        ("garbage\n", None),
        ("42 43\n", None),
        ("4294967296\n", None),
        ("\u{ff}\u{fe}", None),
    ] {
        fs::write(&path, content).unwrap();
        assert_eq!(lock.holder_pid(), pid, "{content:?}");
    }
    // A file that fills the read buffer is not a pid, even when its start looks like one.
    fs::write(&path, format!("42{}\n", " ".repeat(64))).unwrap();
    assert_eq!(lock.holder_pid(), None);
}

#[test]
fn holder_pid_does_not_touch_the_lock() {
    let dir = TempDir::new().unwrap();
    let path = lock_path(&dir);
    let lock = open_new(&path);
    let guard = lock.try_lock().unwrap().unwrap();
    guard.write_pid().unwrap();
    let reader = open_new(&path);
    assert_eq!(reader.holder_pid(), Some(std::process::id()));
    assert_eq!(lock.holder_pid(), Some(std::process::id()));
    // Still held by `guard`, and free again once it drops.
    assert!(reader.try_lock().unwrap().is_none());
    drop(guard);
    assert!(reader.try_lock().unwrap().is_some());
    // The pid stays after the release.
    assert_eq!(reader.holder_pid(), Some(std::process::id()));
}

#[test]
fn default_options_create_with_a_private_mode() {
    let options = LockOptions::default();
    assert!(!options.existing_only);
    assert_eq!(options.mode, 0o600);
}
