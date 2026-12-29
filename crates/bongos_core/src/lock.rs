//! Lock files held by a process.
//!
//! The lock is a kernel lock (`flock`) on a file that is only a name for it, so it is released
//! when the holder exits or crashes and a stale lock file never blocks anyone. The file is never
//! removed: removing it while another process waits on the old file would let a third process
//! create a new one and take a second lock of the same name.
//!
//! Whether a lock is held is answered only by [`LockFile::try_lock`]. The pid a holder writes
//! with [`LockGuard::write_pid`] is a hint for messages ("held by process 123") and is read back
//! with [`LockFile::holder_pid`]; a crash between taking the lock and writing it leaves the file
//! empty or stale.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{FileExt as _, OpenOptionsExt as _};

#[cfg(test)]
mod tests;

/// How [`LockFile::open`] opens the lock file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockOptions {
    /// Only open a lock file that exists: when it does not, [`LockFile::open`] answers `None`
    /// and creates nothing. When `false`, a missing file is created.
    pub existing_only: bool,
    /// The permission bits of a file that is created, before the umask clears some of them.
    /// An existing file keeps its mode. Ignored where there are no permission bits.
    pub mode: u32,
    /// Open the file read-only (a missing file is never created and [`LockFile::open`] fails
    /// with `NotFound`), so that a file the caller cannot write can still be locked: `flock` works on a read-only
    /// descriptor. A symbolic link at the path is followed, as a plain read-only open does;
    /// [`LockGuard::write_pid`] fails on such a lock. The default (`false`) opens read and write
    /// and refuses a symbolic link.
    pub read_only: bool,
}

impl Default for LockOptions {
    /// Creates a missing file, private to the owner (0600).
    fn default() -> Self {
        Self {
            existing_only: false,
            mode: 0o600,
            read_only: false,
        }
    }
}

impl LockOptions {
    /// Sets [`Self::existing_only`].
    pub fn existing_only(mut self, existing_only: bool) -> Self {
        self.existing_only = existing_only;
        self
    }

    /// Sets [`Self::mode`].
    pub fn mode(mut self, mode: u32) -> Self {
        self.mode = mode;
        self
    }

    /// Sets [`Self::read_only`].
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

/// A lock file that is open and can be locked, but is not locked yet.
///
/// A kernel lock belongs to an open file description, so each [`Self::try_lock`] and
/// [`Self::lock_blocking`] opens the file anew and the guard owns that description. That makes a
/// second attempt on the same `LockFile` (or on another one for the same path) find the lock
/// held, in this process as in any other, and lets the guard outlive the `LockFile`. The file is
/// never removed.
#[derive(Debug)]
pub struct LockFile {
    path: PathBuf,
    options: LockOptions,
    /// Kept to read the holder's pid through the file that was opened, not through the path.
    file: File,
}

impl LockFile {
    /// Opens (and, unless `options.existing_only`, creates) the lock file at `path`.
    ///
    /// The file is opened for reading and writing without truncating it, and a symbolic link at
    /// `path` is refused (unix). The parent directory is not created. Returns `Ok(None)` only
    /// when `options.existing_only` is set and the file does not exist.
    pub fn open(path: impl AsRef<Path>, options: LockOptions) -> io::Result<Option<Self>> {
        let path = path.as_ref();
        match open_file(path, options) {
            Ok(file) => Ok(Some(Self {
                path: path.to_path_buf(),
                options,
                file,
            })),
            Err(error) if options.existing_only && error.kind() == io::ErrorKind::NotFound => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The path the lock file was opened at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Takes the lock without waiting. `Ok(None)` when another open file description holds it:
    /// another process, or another guard in this process, taken from this `LockFile` or any
    /// other for the same path.
    pub fn try_lock(&self) -> io::Result<Option<LockGuard>> {
        let file = self.reopen()?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(LockGuard { file })),
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }

    /// Takes the lock, waiting in the kernel until its holder releases it or exits. A signal that
    /// interrupts the wait does not end it.
    pub fn lock_blocking(&self) -> io::Result<LockGuard> {
        let file = self.reopen()?;
        loop {
            match file.lock() {
                Ok(()) => return Ok(LockGuard { file }),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// The pid last written to the lock file by [`LockGuard::write_pid`], as it was written:
    /// the holder may be gone or the pid reused, and no start time is checked. `None` when the
    /// file is empty (the holder crashed between locking and writing), does not hold a positive
    /// pid, or cannot be read.
    ///
    /// It does not touch the lock. The read goes through the file opened by [`Self::open`] on
    /// unix, so it is the file that was opened even if the path was replaced since; elsewhere
    /// through the path. Whether the lock is held is answered by [`Self::try_lock`]; for a
    /// liveness hint on the pid use [`crate::process::pid_alive`].
    pub fn holder_pid(&self) -> Option<u32> {
        // A pid is at most ten digits; a file that fills the buffer holds something else.
        let mut buffer = [0u8; 32];
        #[cfg(unix)]
        let length = self.file.read_at(&mut buffer, 0).ok()?;
        #[cfg(not(unix))]
        let length = {
            use std::io::Read as _;
            open_file(&self.path, self.options)
                .ok()?
                .read(&mut buffer)
                .ok()?
        };
        if length == buffer.len() {
            return None;
        }
        std::str::from_utf8(&buffer[..length])
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 0)
    }

    /// A new open file description of the lock file, created again if it was removed from outside
    /// (unless `existing_only`, which then fails with `NotFound`).
    fn reopen(&self) -> io::Result<File> {
        open_file(&self.path, self.options)
    }
}

/// A held lock. The lock is released when the guard is dropped, and by the kernel when the
/// process exits; the file stays.
#[derive(Debug)]
#[must_use = "the lock is released when the guard is dropped"]
pub struct LockGuard {
    file: File,
}

impl LockGuard {
    /// Replaces the content of the lock file with this process's pid and a newline
    /// (`"<pid>\n"`), whatever was there before.
    pub fn write_pid(&self) -> io::Result<()> {
        self.file.set_len(0)?;
        let text = format!("{}\n", std::process::id());
        #[cfg(unix)]
        {
            self.file.write_all_at(text.as_bytes(), 0)
        }
        #[cfg(not(unix))]
        {
            use std::io::{Seek as _, SeekFrom, Write as _};
            let mut file = &self.file;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(text.as_bytes())
        }
    }
}

fn open_file(path: &Path, options: LockOptions) -> io::Result<File> {
    let mut open = OpenOptions::new();
    if options.read_only {
        return open.read(true).open(path);
    }
    open.read(true)
        .write(true)
        .create(!options.existing_only)
        .truncate(false);
    #[cfg(unix)]
    open.mode(options.mode).custom_flags(libc::O_NOFOLLOW);
    open.open(path)
}
