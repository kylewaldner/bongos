//! The one running instance of a channel at an [`InstanceLocation`].
//!
//! The instance is the process holding an exclusive `flock` on the location's lock file. It keeps
//! the lock for its whole life (a crash releases it through the kernel), and only the lock holder
//! removes a socket file left behind and binds the location's datagram socket. A socket file on its
//! own never makes an instance: a lock holder only defers to a socket that answers, which covers a
//! lock file removed while its instance lives.
//!
//! A process that finds the lock held connects to the socket, retrying until [`CONNECT_DEADLINE`]
//! for the holder to bind it (the app and a command line launch can start at the same moment). No
//! socket by then is an error, never a second instance.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{DirBuilderExt as _, FileExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::location::InstanceLocation;

/// How long a process that finds the lock held waits for the holder's socket.
pub const CONNECT_DEADLINE: Duration = Duration::from_secs(2);

/// The pause between two attempts to connect to the holder's socket.
pub const CONNECT_RETRY: Duration = Duration::from_millis(10);

/// The time source of [`claim`]'s wait for the holder's socket, so tests drive the wait without
/// sleeping.
pub trait Clock {
    /// The time since a fixed point of this clock.
    fn now(&self) -> Duration;
    /// Waits about `step` before the next attempt.
    fn pause(&self, step: Duration);
}

/// The real clock: monotonic time and a sleeping pause.
pub struct RealClock {
    start: Instant,
}

impl RealClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn pause(&self, step: Duration) {
        std::thread::sleep(step);
    }
}

/// The running instance's hold on its location: the lock and the bound socket. Dropping it removes
/// the socket file and then frees the lock.
pub struct InstanceGuard {
    socket: UnixDatagram,
    socket_path: std::path::PathBuf,
    _lock: File,
}

impl InstanceGuard {
    /// The bound socket, on which other processes send requests.
    pub fn socket(&self) -> &UnixDatagram {
        &self.socket
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // Still under the lock, so no newer instance's socket can be removed here.
        fs::remove_file(&self.socket_path).ok();
    }
}

/// What [`claim`] found.
pub enum Claim {
    /// This process is the instance.
    Primary(InstanceGuard),
    /// Another process is the instance; the socket is connected to it.
    Secondary(UnixDatagram),
}

/// What [`probe`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Another process holds the lock.
    Running,
    /// Nobody holds the lock, whatever files are left in the directory.
    Absent,
}

/// Makes this process the instance at `location`, or connects to the one that is.
///
/// Creates the directory (`0700`) when missing. A lock taken on a file no longer at the lock path is
/// dropped and the file there now is locked instead. The lock holder connects to a socket that
/// answers (an instance whose lock file was removed), else removes a stale socket file and binds
/// the socket; a bind failure is returned and the lock is freed. Otherwise the socket is
/// connected, retrying until [`CONNECT_DEADLINE`] on `clock`; meanwhile a lock freed by an exiting
/// instance is taken.
pub fn claim(location: &InstanceLocation, clock: &dyn Clock) -> io::Result<Claim> {
    create_dir(&location.dir)?;
    let mut lock = open_lock(&location.lock)?;
    let deadline = clock.now() + CONNECT_DEADLINE;
    loop {
        if try_lock(&lock)? {
            // A lock on a file no longer at the path (removed or replaced after it was opened)
            // guards nothing: open whatever is there now and take that one's lock instead.
            if !is_at(&lock, &location.lock)? {
                lock = open_lock(&location.lock)?;
                continue;
            }
            // A lock file removed while its holder lives lets a newcomer lock a fresh file, so a
            // socket that answers is a live instance: hand off to it rather than replace it.
            let live = UnixDatagram::unbound()?;
            if live.connect(&location.socket).is_ok() {
                return Ok(Claim::Secondary(live));
            }
            // Before the bind, so any process that reaches the socket reads this holder's pid
            // and never a crashed holder's.
            write_pid(&lock)?;
            let socket = bind(&location.socket)?;
            return Ok(Claim::Primary(InstanceGuard {
                socket,
                socket_path: location.socket.clone(),
                _lock: lock,
            }));
        }
        let socket = UnixDatagram::unbound()?;
        match socket.connect(&location.socket) {
            Ok(()) => return Ok(Claim::Secondary(socket)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                if clock.now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "another bongos holds {} but {} did not answer within {} s: {error}",
                            location.lock.display(),
                            location.socket.display(),
                            CONNECT_DEADLINE.as_secs()
                        ),
                    ));
                }
                clock.pause(CONNECT_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether another process is the instance at `location`. A socket file left by a crash, with no
/// lock holder, is [`Presence::Absent`].
pub fn probe(location: &InstanceLocation) -> io::Result<Presence> {
    let lock = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&location.lock)
    {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Presence::Absent),
        Err(error) => return Err(error),
    };
    // Closing `lock` frees the lock taken here.
    Ok(if try_lock(&lock)? {
        Presence::Absent
    } else {
        Presence::Running
    })
}

/// The pid the instance at `location` wrote into its lock file. `None` when the file is missing,
/// empty or holds no positive pid. A pid is only meaningful while [`probe`] says
/// [`Presence::Running`]: a crashed holder's pid stays in the file until the next instance
/// overwrites it.
pub fn holder_pid(location: &InstanceLocation) -> Option<i32> {
    let mut text = String::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&location.lock)
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse::<i32>().ok().filter(|pid| *pid > 0)
}

/// Replaces the content of the held lock file with this process's pid.
fn write_pid(lock: &File) -> io::Result<()> {
    lock.set_len(0)?;
    lock.write_all_at(format!("{}\n", std::process::id()).as_bytes(), 0)
}

fn create_dir(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Whether `file` is still the file at `path` (same device and inode). `false` when `path` is gone.
fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    let open = file.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(current) => Ok(open.dev() == current.dev() && open.ino() == current.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes whatever is at `path` (only the lock holder calls this) and binds the socket there.
fn bind(path: &Path) -> io::Result<UnixDatagram> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    UnixDatagram::bind(path)
}

/// Takes the exclusive lock without blocking. `false` when another open file holds it.
fn try_lock(file: &File) -> io::Result<bool> {
    let locked = retry_on_eintr(|| {
        // SAFETY: the descriptor belongs to `file`, which outlives the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    });
    match locked {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

fn retry_on_eintr<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::LocationInputs;
    use std::cell::Cell;
    use std::os::unix::fs::FileTypeExt as _;
    use std::sync::{Arc, Barrier, Condvar, Mutex};

    fn location(root: &Path) -> InstanceLocation {
        let dir = root.join("run");
        InstanceLocation {
            socket: dir.join("bongos-test.sock"),
            lock: dir.join("bongos-test.lock"),
            dir,
            data_dir: None,
        }
    }

    /// A clock whose pause moves it forward by the step at once.
    #[derive(Default)]
    struct StepClock {
        now: Cell<Duration>,
        pauses: Cell<u32>,
    }

    impl Clock for StepClock {
        fn now(&self) -> Duration {
            self.now.get()
        }

        fn pause(&self, step: Duration) {
            self.pauses.set(self.pauses.get() + 1);
            self.now.set(self.now.get() + step);
        }
    }

    /// A clock whose pause waits for the primary's bind event, then moves forward by the step.
    struct BindEventClock {
        now: Cell<Duration>,
        bound: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Clock for BindEventClock {
        fn now(&self) -> Duration {
            self.now.get()
        }

        fn pause(&self, step: Duration) {
            let (bound, changed) = &*self.bound;
            // The timeout is only a hang guard: the primary's bind event normally comes at once.
            let (bound, timeout) = changed
                .wait_timeout_while(bound.lock().unwrap(), Duration::from_secs(30), |bound| {
                    !*bound
                })
                .unwrap();
            assert!(
                !timeout.timed_out() || *bound,
                "no primary bound its socket within 30 s"
            );
            self.now.set(self.now.get() + step);
        }
    }

    fn primary(claim: io::Result<Claim>) -> InstanceGuard {
        match claim.unwrap() {
            Claim::Primary(guard) => guard,
            Claim::Secondary(_) => panic!("expected the primary"),
        }
    }

    fn secondary(claim: io::Result<Claim>) -> UnixDatagram {
        match claim.unwrap() {
            Claim::Primary(_) => panic!("expected a secondary"),
            Claim::Secondary(socket) => socket,
        }
    }

    /// Holds the lock from an open file of its own, as another process would, without binding.
    fn hold_lock(path: &Path) -> File {
        let file = OpenOptions::new().read(true).open(path).unwrap();
        assert!(try_lock(&file).unwrap());
        file
    }

    fn assert_answers(guard: &InstanceGuard, client: &UnixDatagram) {
        client.send(b"ping").unwrap();
        let mut buf = [0u8; 8];
        let len = guard.socket().recv(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"ping");
    }

    #[test]
    fn first_claim_creates_private_dir_and_binds_as_primary() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        assert!(!location.dir.exists());
        let guard = primary(claim(&location, &StepClock::default()));
        assert_eq!(fs::metadata(&location.dir).unwrap().mode() & 0o777, 0o700);
        assert!(
            fs::metadata(&location.socket)
                .unwrap()
                .file_type()
                .is_socket()
        );
        let client = UnixDatagram::unbound().unwrap();
        client.connect(&location.socket).unwrap();
        assert_answers(&guard, &client);

        // An interrupted flock is retried rather than reported.
        let calls = Cell::new(0);
        let result = retry_on_eintr(|| {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(io::Error::from(io::ErrorKind::Interrupted))
            } else {
                Ok(7)
            }
        });
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn second_claim_is_secondary_while_guard_lives() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let guard = primary(claim(&location, &StepClock::default()));
        let clock = StepClock::default();
        let client = secondary(claim(&location, &clock));
        assert_eq!(clock.pauses.get(), 0);
        assert_answers(&guard, &client);
    }

    #[test]
    fn stale_socket_is_removed_by_the_next_primary_only() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        fs::create_dir_all(&location.dir).unwrap();
        drop(UnixDatagram::bind(&location.socket).unwrap());
        File::create(&location.lock).unwrap();

        // A lock holder that never binds: the waiter gives up loudly at the deadline and leaves
        // the stale socket file alone.
        let holder = hold_lock(&location.lock);
        let clock = StepClock::default();
        let error = match claim(&location, &clock) {
            Err(error) => error,
            Ok(_) => panic!("expected the wait to fail"),
        };
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(clock.now() >= CONNECT_DEADLINE);
        assert_eq!(
            u128::from(clock.pauses.get()),
            CONNECT_DEADLINE.as_millis() / CONNECT_RETRY.as_millis()
        );
        let stale = UnixDatagram::unbound().unwrap();
        assert_eq!(
            stale.connect(&location.socket).unwrap_err().kind(),
            io::ErrorKind::ConnectionRefused
        );

        drop(holder);
        let guard = primary(claim(&location, &StepClock::default()));
        let client = UnixDatagram::unbound().unwrap();
        client.connect(&location.socket).unwrap();
        assert_answers(&guard, &client);
    }

    #[test]
    fn dropping_the_guard_or_failing_to_bind_frees_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let guard = primary(claim(&location, &StepClock::default()));
        assert_eq!(probe(&location).unwrap(), Presence::Running);
        drop(guard);
        assert_eq!(probe(&location).unwrap(), Presence::Absent);
        assert!(!location.socket.exists());
        drop(primary(claim(&location, &StepClock::default())));

        let mut unbindable = location.clone();
        unbindable.socket = location.dir.join("missing").join("bongos-test.sock");
        let error = match claim(&unbindable, &StepClock::default()) {
            Err(error) => error,
            Ok(_) => panic!("expected the bind to fail"),
        };
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(probe(&unbindable).unwrap(), Presence::Absent);
    }

    #[test]
    fn racing_claims_yield_exactly_one_primary() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let start = Arc::new(Barrier::new(2));
        let bound = Arc::new((Mutex::new(false), Condvar::new()));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let location = location.clone();
                let start = start.clone();
                let bound = bound.clone();
                std::thread::spawn(move || {
                    let clock = BindEventClock {
                        now: Cell::new(Duration::ZERO),
                        bound: bound.clone(),
                    };
                    start.wait();
                    let claim = claim(&location, &clock).unwrap();
                    if let Claim::Primary(_) = claim {
                        *bound.0.lock().unwrap() = true;
                        bound.1.notify_all();
                    }
                    (claim, clock.now.get())
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let mut guards = Vec::new();
        let mut clients = Vec::new();
        for (claim, waited) in results {
            assert!(waited < CONNECT_DEADLINE);
            match claim {
                Claim::Primary(guard) => guards.push(guard),
                Claim::Secondary(client) => clients.push(client),
            }
        }
        assert_eq!(guards.len(), 1);
        assert_eq!(clients.len(), 1);
        assert_answers(&guards[0], &clients[0]);
    }

    #[test]
    fn removed_lock_file_never_yields_a_second_primary() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        let guard = primary(claim(&location, &StepClock::default()));
        fs::remove_file(&location.lock).unwrap();
        let client = secondary(claim(&location, &StepClock::default()));
        assert_answers(&guard, &client);

        // A lock on a file that was removed, or replaced by another, guards nothing.
        let open = File::open(&location.lock).unwrap();
        assert!(is_at(&open, &location.lock).unwrap());
        fs::remove_file(&location.lock).unwrap();
        assert!(!is_at(&open, &location.lock).unwrap());
        File::create(&location.lock).unwrap();
        assert!(!is_at(&open, &location.lock).unwrap());
    }

    #[test]
    fn probe_is_absent_with_a_leftover_socket() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        assert_eq!(probe(&location).unwrap(), Presence::Absent);
        fs::create_dir_all(&location.dir).unwrap();
        drop(UnixDatagram::bind(&location.socket).unwrap());
        File::create(&location.lock).unwrap();
        assert_eq!(probe(&location).unwrap(), Presence::Absent);
        let holder = hold_lock(&location.lock);
        assert_eq!(probe(&location).unwrap(), Presence::Running);
        drop(holder);
        assert_eq!(probe(&location).unwrap(), Presence::Absent);
    }

    /// A clock that never reaches the deadline; its pause only yields to the other threads.
    struct YieldClock;

    impl Clock for YieldClock {
        fn now(&self) -> Duration {
            Duration::ZERO
        }

        fn pause(&self, _step: Duration) {
            std::thread::yield_now();
        }
    }

    fn own_pid() -> i32 {
        i32::try_from(std::process::id()).unwrap()
    }

    #[test]
    fn first_primary_writes_its_pid_into_the_lock_file() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        assert_eq!(holder_pid(&location), None);
        let guard = primary(claim(&location, &StepClock::default()));
        assert_eq!(holder_pid(&location), Some(own_pid()));
        assert_eq!(
            fs::read_to_string(&location.lock).unwrap(),
            format!("{}\n", own_pid())
        );
        // A secondary leaves the holder's pid alone.
        let _client = secondary(claim(&location, &StepClock::default()));
        assert_eq!(holder_pid(&location), Some(own_pid()));
        drop(guard);
    }

    #[test]
    fn holder_pid_is_none_without_a_positive_pid() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        fs::create_dir_all(&location.dir).unwrap();
        for content in ["", "\n", "pid", "12x", "0", "-7", "99999999999"] {
            fs::write(&location.lock, content).unwrap();
            assert_eq!(holder_pid(&location), None, "{content:?}");
        }
        fs::write(&location.lock, " 42\n").unwrap();
        assert_eq!(holder_pid(&location), Some(42));
    }

    #[test]
    fn crashed_holders_pid_is_overwritten_by_the_next_primary() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        fs::create_dir_all(&location.dir).unwrap();
        // A longer pid than this process's, so a write without truncation would leave digits.
        fs::write(&location.lock, "2147483647\nleft over\n").unwrap();
        drop(UnixDatagram::bind(&location.socket).unwrap());
        let _guard = primary(claim(&location, &StepClock::default()));
        assert_eq!(holder_pid(&location), Some(own_pid()));
        assert_eq!(
            fs::read_to_string(&location.lock).unwrap(),
            format!("{}\n", own_pid())
        );
    }

    #[test]
    fn racing_secondary_reads_the_winners_pid_as_soon_as_it_connects() {
        let root = tempfile::tempdir().unwrap();
        let location = location(root.path());
        fs::create_dir_all(&location.dir).unwrap();
        // An old holder's pid that is not this process's: a secondary that connected before the
        // winner wrote its pid would read it.
        fs::write(&location.lock, "1\n").unwrap();
        let start = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let location = location.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    start.wait();
                    let claim = claim(&location, &YieldClock).unwrap();
                    (claim, holder_pid(&location))
                })
            })
            .collect();
        let mut guards = Vec::new();
        let mut clients = Vec::new();
        for thread in threads {
            let (claim, pid) = thread.join().unwrap();
            assert_eq!(pid, Some(own_pid()));
            match claim {
                Claim::Primary(guard) => guards.push(guard),
                Claim::Secondary(client) => clients.push(client),
            }
        }
        assert_eq!(guards.len(), 1);
        assert_eq!(clients.len(), 1);
        assert_answers(&guards[0], &clients[0]);
    }

    #[test]
    fn override_and_default_locations_never_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let flag = tempfile::tempdir().unwrap();
        let env = tempfile::tempdir().unwrap();
        let default_inputs = LocationInputs {
            xdg_runtime_dir: None,
            tmp_dir: tmp.path().to_path_buf(),
            uid: nix::unistd::geteuid().as_raw(),
            channel: "stable".to_string(),
            user_data_dir_flag: None,
            env_data_dir: None,
        };
        let env_inputs = LocationInputs {
            env_data_dir: Some(env.path().to_path_buf()),
            ..default_inputs.clone()
        };
        let flag_inputs = LocationInputs {
            user_data_dir_flag: Some(flag.path().to_path_buf()),
            ..env_inputs.clone()
        };
        let locations: Vec<_> = [default_inputs, env_inputs, flag_inputs]
            .iter()
            .map(|inputs| InstanceLocation::resolve(inputs).unwrap())
            .collect();
        for (ix, a) in locations.iter().enumerate() {
            for b in &locations[ix + 1..] {
                assert_ne!(a.socket, b.socket);
                assert_ne!(a.lock, b.lock);
            }
        }
        let guards: Vec<_> = locations
            .iter()
            .map(|location| primary(claim(location, &StepClock::default())))
            .collect();
        assert_eq!(guards.len(), 3);
    }
}

#[cfg(test)]
mod perf_tests {
    use super::*;

    #[test]
    fn claim_answers_within_one_second_and_secondary_connects_within_two() {
        assert_eq!(CONNECT_DEADLINE, Duration::from_secs(2));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run");
        let location = InstanceLocation {
            socket: dir.join("bongos-perf.sock"),
            lock: dir.join("bongos-perf.lock"),
            dir,
            data_dir: None,
        };

        let start = Instant::now();
        let Claim::Primary(guard) = claim(&location, &RealClock::new()).unwrap() else {
            panic!("expected the primary");
        };
        let client = UnixDatagram::unbound().unwrap();
        client.connect(&location.socket).unwrap();
        client.send(b"ping").unwrap();
        let mut buf = [0u8; 8];
        guard.socket().recv(&mut buf).unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));

        let start = Instant::now();
        let Claim::Secondary(_) = claim(&location, &RealClock::new()).unwrap() else {
            panic!("expected a secondary");
        };
        assert!(start.elapsed() < CONNECT_DEADLINE);
    }
}
