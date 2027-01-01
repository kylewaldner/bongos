//! The identity of a process: its id, start time and whether it is alive.
//!
//! A pid alone does not name a process for long, because the system reuses pids. A pid together
//! with the start time of the process ([`start_time`]) does, so [`ProcessIdentity`] keeps both.
//! The start time is in the unit the platform gives and means nothing across platforms: clock
//! ticks since boot on Linux, seconds since the epoch on macOS. Elsewhere it is unknown.

use std::fmt;
use std::str::FromStr;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod fallback;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use fallback as platform;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(test)]
mod tests;

/// A process named by its pid and the time it started, so a reused pid is told apart.
///
/// `start` is `None` where the platform gives no start time, or for an identity parsed from a
/// string that carries none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start: Option<u64>,
}

impl ProcessIdentity {
    /// The identity of the current process.
    pub fn this() -> Self {
        Self::of(std::process::id())
    }

    /// The identity of process `pid` as it is now. `start` is `None` when the process does not
    /// exist or the platform cannot tell its start time.
    pub fn of(pid: u32) -> Self {
        Self {
            pid,
            start: start_time(pid),
        }
    }

    /// Whether the process this identity names is running now: [`process_is`] with its pid and
    /// start.
    pub fn is_running(&self) -> bool {
        process_is(self.pid, self.start)
    }
}

/// Writes `<pid>-<start>`, or `<pid>` when the start is unknown.
impl fmt::Display for ProcessIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.start {
            Some(start) => write!(formatter, "{}-{start}", self.pid),
            None => write!(formatter, "{}", self.pid),
        }
    }
}

/// Why a string is not a [`ProcessIdentity`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIdentityError {
    text: String,
}

impl fmt::Display for ParseIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "`{}` is not a process identity (`<pid>` or `<pid>-<start>`)",
            self.text
        )
    }
}

impl std::error::Error for ParseIdentityError {}

/// Reads `<pid>` or `<pid>-<start>`, what [`Display`](fmt::Display) writes. Both parts are
/// plain decimal numbers (no sign, no spaces); an empty string, an empty part or more than one
/// dash is an error.
impl FromStr for ProcessIdentity {
    type Err = ParseIdentityError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || ParseIdentityError {
            text: text.to_string(),
        };
        let (pid, start) = match text.split_once('-') {
            Some((pid, start)) => (pid, Some(start)),
            None => (text, None),
        };
        Ok(Self {
            pid: parse_digits(pid).ok_or_else(error)?,
            start: match start {
                Some(start) => Some(parse_digits(start).ok_or_else(error)?),
                None => None,
            },
        })
    }
}

/// `text` as a number when it is only ASCII digits (`str::parse` also takes a leading `+`).
fn parse_digits<T: FromStr>(text: &str) -> Option<T> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The start time of process `pid`, or `None` when it does not exist or the platform cannot tell.
///
/// On Linux this is field 22 of `/proc/<pid>/stat`, in clock ticks since boot (a zombie still
/// has one). On macOS it is `pbi_start_tvsec` of the process, in seconds since the epoch.
/// On any other target it is always `None`.
pub fn start_time(pid: u32) -> Option<u64> {
    platform::start_time(pid)
}

/// Whether process `pid` is running now and was started at `recorded`.
///
/// - Pid 0 is never running.
/// - Where the platform gives a start time for `pid`, the process is the one recorded only when
///   `recorded` is that start time; a reused pid has another one.
/// - Where the platform gives none: on Linux the process does not exist (`/proc` has an entry
///   for every pid), so it is not running. Elsewhere a process with no start recorded counts
///   when [`pid_exists`] says it exists, because nothing better can be told.
pub fn process_is(pid: u32, recorded: Option<u64>) -> bool {
    if pid == 0 {
        return false;
    }
    match start_time(pid) {
        Some(now) => recorded == Some(now),
        None if cfg!(target_os = "linux") => false,
        None => recorded.is_none() && pid_exists(pid),
    }
}

/// Whether a process with this pid exists and this process may signal it: `kill(pid, 0)`
/// succeeds. A pid that does not fit `pid_t` does not exist. A process of another user answers
/// `EPERM` and counts as not existing here, which makes this the strict rule; [`pid_alive`] is
/// the lenient one. Always `false` where there is no `kill`.
pub fn pid_exists(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Whether process `pid` may still be alive: `kill(pid, 0)` does not answer `ESRCH`. Any other
/// error, notably `EPERM` for a process of another user, counts as alive, so this errs towards
/// alive and is a hint for sweeping stale files, not proof.
///
/// A pid of 0 or below is never a process: `kill` would signal a whole process group instead, so
/// it counts as dead without calling `kill`. (The copy in the MCP socket sweep passes such a pid
/// to `kill`, which answers alive for 0 and for the caller's own group.) Where there is no
/// `kill`, every positive pid counts as alive, since nothing can then be told.
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        true
    }
}
