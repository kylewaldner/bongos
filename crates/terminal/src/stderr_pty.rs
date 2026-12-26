//! A second pseudo-terminal that carries a command's standard error apart from its standard output.
//!
//! The shell runs on the main PTY as usual. Bongos passes this PTY's slave path to the shell in
//! `BONGOS_TERM_ERR_TTY`, and around each command the shell saves fd 2 in a descriptor it picks
//! (`exec {fd}>&2`, bash 4.1+ and zsh), points fd 2 at the slave (`exec 2>"$path"`), runs the
//! command, and restores fd 2 afterwards (`exec 2>&$fd {fd}>&-`). Because both fds are terminals,
//! programs keep their terminal behavior (`isatty(2)`, colors, `stty size <&2`) while the two
//! streams reach bongos on different masters.
//!
//! Line discipline: the main PTY's cooked output turns `\n` into `\r\n` (`OPOST | ONLCR`), so this
//! PTY keeps output processing on and `ONLCR` set, and the error stream renders the same way as the
//! main one. Echo is turned off: nothing is ever written to this master, and input echo would only
//! add bytes that the command did not write. The tests check that a write of `a\nb` through the
//! slave drains as `a\r\nb`.
//!
//! This PTY holds one slave descriptor for its whole life. Without it, the master reads `EIO` each
//! time the last command closes its fd 2, between commands.
//!
//! Buffer: the kernel holds only a bounded amount of output that no one reads, after which the
//! command's next write to fd 2 blocks. Measured on Linux 7.0 with non-blocking writes to an
//! unread slave: 12 KiB for writes of 4 KiB or more, 17 KiB for 1 KiB writes, 19 KiB for single
//! bytes. A command writing 16 KiB through `tr` hangs. Draining after the command exits is
//! therefore only safe for small output; a real reader has to read the master while the command
//! runs (see `try_clone_reader`).

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use alacritty_terminal::event::WindowSize;
use bongos_terminal_capture::{StderrPiece, StderrScanner};

/// The second PTY pair for a terminal's standard error stream. Unix only.
pub struct StderrPty {
    master: OwnedFd,
    /// Kept open so the master never reads `EIO` while no command has the slave open.
    _slave: OwnedFd,
    slave_path: PathBuf,
}

impl StderrPty {
    /// Opens a PTY pair of the given size, with echo off and `ONLCR` on.
    pub fn open(size: WindowSize) -> io::Result<Self> {
        let (master, slave) = open_pty_pair(size)?;

        // SAFETY: termios is plain data, and tcgetattr fills it before it is read.
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        check(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut termios) })?;
        termios.c_lflag &= !(libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ECHONL);
        termios.c_oflag |= libc::OPOST | libc::ONLCR;
        check(unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios) })?;

        let slave_path = tty_name(slave.as_fd())?;
        Ok(Self {
            master,
            _slave: slave,
            slave_path,
        })
    }

    /// The slave's device path, which the shell opens as the command's fd 2.
    pub fn slave_path(&self) -> &Path {
        &self.slave_path
    }

    /// The master descriptor, which reads what commands write to the slave.
    pub fn master_fd(&self) -> BorrowedFd<'_> {
        self.master.as_fd()
    }

    /// A new handle on the master for a reader that blocks (on a thread of its own). It shares the
    /// file status flags with this PTY's master, and `drain_nonblocking` sets and restores
    /// `O_NONBLOCK` on them, so do not drain while such a reader is blocked in a read.
    pub fn try_clone_reader(&self) -> io::Result<File> {
        self.master.try_clone().map(File::from)
    }

    /// Sets the window size on the master (`TIOCSWINSZ`), with the same conversion the main PTY
    /// uses. No process has this PTY as its controlling terminal, so no `SIGWINCH` is sent.
    pub fn resize(&self, size: WindowSize) -> io::Result<()> {
        let winsize = to_winsize(size);
        check(unsafe {
            libc::ioctl(
                self.master.as_raw_fd(),
                libc::TIOCSWINSZ as _,
                &winsize as *const libc::winsize,
            )
        })
    }

    /// Reads the window size back from the master (`TIOCGWINSZ`).
    pub fn window_size(&self) -> io::Result<WindowSize> {
        // SAFETY: winsize is plain data, and the ioctl fills it before it is read.
        let mut winsize: libc::winsize = unsafe { std::mem::zeroed() };
        check(unsafe {
            libc::ioctl(
                self.master.as_raw_fd(),
                libc::TIOCGWINSZ as _,
                &mut winsize as *mut libc::winsize,
            )
        })?;
        Ok(from_winsize(winsize))
    }

    /// Reads everything the master holds now without blocking: sets `O_NONBLOCK` on the master,
    /// reads until `EAGAIN` (or end of file), and restores the earlier flags.
    pub fn drain_nonblocking(&self) -> io::Result<Vec<u8>> {
        let fd = self.master.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        check(flags)?;
        let was_blocking = flags & libc::O_NONBLOCK == 0;
        if was_blocking {
            check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
        }
        let result = read_until_would_block(fd);
        if was_blocking {
            check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) })?;
        }
        result
    }
}

/// What a [`StderrStream`] does with each chunk it reads, split at the shell's markers: hands it
/// to the terminal's capture.
pub(crate) type StderrSink = Box<dyn FnMut(&[StderrPiece]) + Send>;

/// The standard error side of a capturing shell terminal, shared by the terminal's two readers.
///
/// The shell bounds each command's standard error with a start and an end marker on this stream
/// (see [`bongos_terminal_capture::StderrScanner`]), and the capture store gives the bytes between
/// them to that command's record, so it does not matter how far the main PTY's reader has got
/// when they are read. The markers never reach the display.
///
/// Every read of the master happens in [`StderrStream::pump`], under one lock that also covers
/// splitting the bytes and handing them to the sink, so they reach the capture store in the order
/// the master gave them, whichever reader took them. The [`StderrReader`] thread pumps whenever
/// the master is readable, so a command that writes more than the kernel buffers never blocks,
/// and it alone shows the bytes. The main PTY's reader pumps only in [`StderrStream::pump_until`],
/// when a command's end mark came before the end marker of its standard error.
///
/// The master is non-blocking for its whole life, so a pump never waits.
pub(crate) struct StderrStream {
    pty: StderrPty,
    state: parking_lot::Mutex<StreamState>,
    /// Wakes the reader thread: to show bytes the main reader pumped, or to stop.
    wake: WakePipe,
    /// Wakes a [`StderrStream::pump_until`] when the reader thread pumped.
    pumped: WakePipe,
    /// True while a [`StderrStream::pump_until`] waits.
    waiting: std::sync::atomic::AtomicBool,
    shutdown: std::sync::atomic::AtomicBool,
}

struct StreamState {
    sink: StderrSink,
    marks: StderrScanner,
    /// Pumped output the reader thread has not shown yet, oldest first.
    unshown: Vec<u8>,
}

impl StderrStream {
    /// Opens the PTY pair (see [`StderrPty::open`]) and the wake pipes. `nonce` is the terminal's
    /// shell integration nonce, which the markers carry.
    pub(crate) fn open(
        size: WindowSize,
        nonce: &str,
        sink: StderrSink,
    ) -> io::Result<std::sync::Arc<Self>> {
        let pty = StderrPty::open(size)?;
        set_nonblocking(pty.master.as_raw_fd())?;
        Ok(std::sync::Arc::new(Self {
            pty,
            state: parking_lot::Mutex::new(StreamState {
                sink,
                marks: StderrScanner::new(nonce),
                unshown: Vec::new(),
            }),
            wake: WakePipe::open()?,
            pumped: WakePipe::open()?,
            waiting: std::sync::atomic::AtomicBool::new(false),
            shutdown: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    pub(crate) fn pty(&self) -> &StderrPty {
        &self.pty
    }

    /// Reads everything the master holds now and hands it to the sink, keeping its output for
    /// the display too. True when there were bytes.
    pub(crate) fn pump(&self) -> io::Result<bool> {
        use std::sync::atomic::Ordering;
        let mut state = self.state.lock();
        let bytes = self.pty.drain_nonblocking()?;
        if bytes.is_empty() {
            return Ok(false);
        }
        let pieces = state.marks.split(&bytes);
        if !pieces.is_empty() {
            (state.sink)(&pieces);
        }
        for piece in &pieces {
            if let StderrPiece::Output(output) = piece {
                state.unshown.extend_from_slice(output);
            }
        }
        drop(state);
        if self.waiting.load(Ordering::SeqCst) {
            self.pumped.wake();
        }
        Ok(true)
    }

    /// For the main PTY's reader: pumps until `done` holds, waiting for the master to turn
    /// readable or for the reader thread to pump, until `deadline`. True when `done` held. The
    /// deadline only guards against an end marker that never comes; nothing waits a fixed time.
    pub(crate) fn pump_until(
        &self,
        deadline: std::time::Instant,
        mut done: impl FnMut() -> bool,
    ) -> bool {
        use std::sync::atomic::Ordering;
        self.waiting.store(true, Ordering::SeqCst);
        let finished = loop {
            self.pumped.clear();
            match self.pump() {
                Ok(true) => self.wake.wake(),
                Ok(false) => {}
                Err(error) => log::debug!("failed to read the standard error pty: {error}"),
            }
            // A pump by the reader thread after this check wakes the poll below.
            if done() {
                break true;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break false;
            }
            let mut fds = [
                libc::pollfd {
                    fd: self.pty.master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.pumped.read.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let timeout = remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) };
            if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
                && fds[0].revents & libc::POLLIN == 0
            {
                // The stream is gone; no marker can come.
                break done();
            }
        };
        self.waiting.store(false, Ordering::SeqCst);
        finished
    }

    fn take_unshown(&self) -> Vec<u8> {
        std::mem::take(&mut self.state.lock().unshown)
    }
}

/// A pipe with both ends non-blocking and close-on-exec, written to wake a poll.
struct WakePipe {
    read: OwnedFd,
    write: OwnedFd,
}

impl WakePipe {
    fn open() -> io::Result<Self> {
        let mut fds = [-1 as libc::c_int; 2];
        // Atomic where the platform has pipe2, so no spawn between the calls inherits the pipe.
        #[cfg(not(target_vendor = "apple"))]
        check(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) })?;
        #[cfg(target_vendor = "apple")]
        check(unsafe { libc::pipe(fds.as_mut_ptr()) })?;
        // SAFETY: the pipe was made, so both descriptors are open and owned by nobody else.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        #[cfg(target_vendor = "apple")]
        for fd in [&read, &write] {
            check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
            set_nonblocking(fd.as_raw_fd())?;
        }
        Ok(Self { read, write })
    }

    fn wake(&self) {
        let byte = 1u8;
        // A full pipe already wakes the poll, so a failed write loses nothing.
        unsafe { libc::write(self.write.as_raw_fd(), (&raw const byte).cast(), 1) };
    }

    fn clear(&self) {
        let mut buf = [0u8; 64];
        while unsafe { libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {
        }
    }
}

/// The thread that reads a terminal's [`StderrStream`] for the terminal's whole life and shows
/// what it reads. Dropping this ends the thread: it sets the stop flag and wakes the thread
/// through the wake pipe, so stopping does not depend on the shell or on any output.
pub(crate) struct StderrReader {
    stream: std::sync::Arc<StderrStream>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// What the thread shows on. This holds it strongly; the thread has a weak handle, which it
    /// upgrades only while `show` runs. Dropping the terminal therefore drops the display on the
    /// terminal's thread, unless a `show` is running then, in which case the reader thread drops
    /// it when that `show` returns.
    _display: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

impl StderrReader {
    /// Starts the reader thread. `show` gets `display` and every byte of the stream once, in
    /// order; it is called without the stream's lock held (it may take the display's lock).
    pub(crate) fn spawn<D: Send + Sync + 'static>(
        stream: std::sync::Arc<StderrStream>,
        display: std::sync::Arc<D>,
        mut show: impl FnMut(&D, &[u8]) + Send + 'static,
    ) -> io::Result<Self> {
        let weak_display = std::sync::Arc::downgrade(&display);
        let thread = std::thread::Builder::new()
            .name("terminal stderr reader".to_string())
            .spawn({
                let stream = stream.clone();
                move || {
                    read_loop(&stream, |bytes| {
                        if let Some(display) = weak_display.upgrade() {
                            show(&display, bytes);
                        }
                    })
                }
            })?;
        Ok(Self {
            stream,
            thread: Some(thread),
            _display: display,
        })
    }

    pub(crate) fn stream(&self) -> &std::sync::Arc<StderrStream> {
        &self.stream
    }

    /// Resizes the standard error PTY with the main one (no `SIGWINCH`: no process has it as its
    /// controlling terminal).
    pub(crate) fn resize(&self, size: WindowSize) {
        if let Err(error) = self.stream.pty.resize(size) {
            log::warn!("failed to resize the standard error pty: {error}");
        }
    }

    /// The reader thread, for a test that waits for it to end.
    #[cfg(test)]
    pub(crate) fn take_thread(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.thread.take()
    }
}

impl Drop for StderrReader {
    fn drop(&mut self) {
        self.stream
            .shutdown
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.stream.wake.wake();
        // Not joined: the thread may be waiting for the display's lock, and it ends by itself.
        drop(self.thread.take());
    }
}

fn read_loop(stream: &StderrStream, mut show: impl FnMut(&[u8])) {
    use std::sync::atomic::Ordering;
    loop {
        let mut fds = [
            libc::pollfd {
                fd: stream.pty.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stream.wake.read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            log::warn!("standard error reader stopped: {error}");
            return;
        }
        if fds[1].revents != 0 {
            stream.wake.clear();
        }
        if stream.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let master = fds[0].revents;
        if master & libc::POLLNVAL != 0 {
            return;
        }
        if master != 0 {
            match stream.pump() {
                // Readable with nothing to read and a hang-up or error: the stream is gone.
                Ok(false) if master & (libc::POLLHUP | libc::POLLERR) != 0 => return,
                Ok(_) => {}
                Err(error) => {
                    log::warn!("standard error reader stopped: {error}");
                    return;
                }
            }
        }
        let unshown = stream.take_unshown();
        if !unshown.is_empty() {
            show(&unshown);
        }
    }
}

fn set_nonblocking(fd: libc::c_int) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    check(flags)?;
    check(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })
}

fn read_until_would_block(fd: libc::c_int) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            out.extend_from_slice(&buf[..n as usize]);
            continue;
        }
        if n == 0 {
            return Ok(out);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            // EIO: every slave descriptor is closed, which is the end of the stream on Linux.
            Some(code)
                if code == libc::EAGAIN || code == libc::EWOULDBLOCK || code == libc::EIO =>
            {
                return Ok(out);
            }
            _ => return Err(error),
        }
    }
}

/// Opens a PTY pair with close-on-exec set on both ends, so neither leaks into spawned shells.
pub(crate) fn open_pty_pair(size: WindowSize) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let mut winsize = to_winsize(size);
    check(unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut winsize,
        )
    })?;
    // SAFETY: openpty succeeded, so both descriptors are open and owned by nobody else.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    Ok((master, slave))
}

fn tty_name(fd: BorrowedFd<'_>) -> io::Result<PathBuf> {
    let mut buf = [0u8; 256];
    let result = unsafe { libc::ttyname_r(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

fn to_winsize(size: WindowSize) -> libc::winsize {
    libc::winsize {
        ws_row: size.num_lines,
        ws_col: size.num_cols,
        ws_xpixel: size.num_cols.saturating_mul(size.cell_width),
        ws_ypixel: size.num_lines.saturating_mul(size.cell_height),
    }
}

fn from_winsize(winsize: libc::winsize) -> WindowSize {
    WindowSize {
        num_lines: winsize.ws_row,
        num_cols: winsize.ws_col,
        cell_width: winsize.ws_xpixel.checked_div(winsize.ws_col).unwrap_or(0),
        cell_height: winsize.ws_ypixel.checked_div(winsize.ws_row).unwrap_or(0),
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! These tests run real shells on a real main PTY, with fd 2 of each command redirected to a
    //! `StderrPty` the way bongos's shell integration will do it. A shell that is not installed is
    //! skipped with a visible line. Every wait is on an output marker, with a 60 second deadline
    //! that only fails (with the output so far).

    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const DEADLINE: Duration = Duration::from_secs(60);
    const DONE: &str = "__BONGOS_DONE__";
    const SAVED_FD: &str = "__BONGOS_SAVED_FD__";

    fn size(num_lines: u16, num_cols: u16) -> WindowSize {
        WindowSize {
            num_lines,
            num_cols,
            cell_width: 9,
            cell_height: 18,
        }
    }

    fn find_program(name: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    }

    struct Outcome {
        /// What reached the main PTY's master, lossily decoded.
        main: String,
        /// What reached the stderr PTY's master.
        err: Vec<u8>,
        /// The command's exit status, as the shell reported it.
        status: i32,
        /// The descriptor the shell chose for the saved fd 2.
        saved_fd: i32,
        stderr_pty: Arc<StderrPty>,
    }

    impl Outcome {
        fn err_text(&self) -> String {
            String::from_utf8_lossy(&self.err).into_owned()
        }
    }

    /// How the stderr PTY is read while the command runs.
    #[derive(Clone, Copy, PartialEq)]
    enum ErrReading {
        /// Not at all: everything is drained once the command has exited.
        DrainAfterExit,
        /// A thread waits for the master to be readable and drains it as output arrives.
        Concurrent,
    }

    /// Runs `command` in `shell` (on a main PTY of 24x80, as a session leader with that PTY as its
    /// controlling terminal), between a hand-written save and redirect of fd 2 to the stderr PTY's
    /// slave and the restore. `prepare` runs on the temp dir and the stderr PTY before the shell
    /// starts. Returns None after printing a skip line when the shell is not installed.
    #[allow(clippy::disallowed_methods)] // A blocking spawn is what a test of real shells needs.
    fn run_in_shell(
        shell: &str,
        command: &str,
        err_reading: ErrReading,
        prepare: impl FnOnce(&Path, &StderrPty),
    ) -> Option<Outcome> {
        let Some(shell_path) = find_program(shell) else {
            println!("skipped: {shell} not installed");
            return None;
        };
        let shell_args: &[&str] = match shell {
            "bash" => &["--norc", "--noprofile", "-c"],
            "zsh" => &["-f", "-c"],
            other => panic!("no arguments known for {other}"),
        };
        let temp = tempfile::tempdir().expect("temp dir");
        let stderr_pty = Arc::new(StderrPty::open(size(24, 80)).expect("open stderr pty"));
        prepare(temp.path(), &stderr_pty);

        let script = format!(
            "exec {{bongos_saved_err}}>&2\n\
             exec 2>\"$BONGOS_TERM_ERR_TTY\"\n\
             {command}\n\
             bongos_status=$?\n\
             exec 2>&$bongos_saved_err {{bongos_saved_err}}>&-\n\
             printf '\\n{SAVED_FD}%s\\n{DONE}%s\\n' \"$bongos_saved_err\" \"$bongos_status\"\n"
        );

        let (main_master, main_slave) = open_pty_pair(size(24, 80)).expect("open main pty");
        let stdio = || Stdio::from(File::from(main_slave.try_clone().expect("dup main slave")));
        let mut child_command = Command::new(&shell_path);
        child_command
            .args(shell_args)
            .arg(&script)
            .current_dir(temp.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", temp.path())
            .env("ZDOTDIR", temp.path())
            .env("TERM", "xterm-256color")
            .env("LC_ALL", "C")
            .env("BONGOS_TERM_ERR_TTY", stderr_pty.slave_path())
            .stdin(stdio())
            .stdout(stdio())
            .stderr(stdio());
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            child_command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = child_command.spawn().expect("spawn shell");
        drop(child_command);
        drop(main_slave);

        let (main_tx, main_rx) = mpsc::channel::<Vec<u8>>();
        let mut main_reader = File::from(main_master);
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // Ends with EIO once the shell and its children have closed the main slave.
            while let Ok(n @ 1..) = main_reader.read(&mut buf) {
                if main_tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });

        let stop = Arc::new(AtomicBool::new(false));
        let concurrent = (err_reading == ErrReading::Concurrent).then(|| {
            let stderr_pty = stderr_pty.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut collected = Vec::new();
                loop {
                    let stopping = stop.load(Ordering::SeqCst);
                    let mut poll_fd = libc::pollfd {
                        fd: stderr_pty.master_fd().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // Waits for output, waking now and then to see the stop flag.
                    unsafe { libc::poll(&mut poll_fd, 1, 50) };
                    collected.extend(stderr_pty.drain_nonblocking().expect("drain"));
                    if stopping {
                        return collected;
                    }
                }
            })
        });

        let start = Instant::now();
        let mut main = Vec::new();
        let done_line = loop {
            let text = String::from_utf8_lossy(&main).into_owned();
            if let Some(at) = text.find(DONE)
                && let Some(end) = text[at..].find('\n')
            {
                break text[at + DONE.len()..at + end].trim().to_string();
            }
            let remaining = DEADLINE.checked_sub(start.elapsed()).unwrap_or_default();
            match main_rx.recv_timeout(remaining) {
                Ok(chunk) => main.extend(chunk),
                Err(_) => {
                    let _ = child.kill();
                    let err = stderr_pty.drain_nonblocking().unwrap_or_default();
                    panic!(
                        "{shell}: no done marker within {DEADLINE:?}\nmain so far: {:?}\nerr so far: {:?}",
                        String::from_utf8_lossy(&main),
                        String::from_utf8_lossy(&err),
                    );
                }
            }
        };
        let exit = child.wait().expect("wait for shell");
        assert!(exit.success(), "{shell} exited with {exit:?}");
        while let Ok(chunk) = main_rx.try_recv() {
            main.extend(chunk);
        }

        let err = match concurrent {
            Some(thread) => {
                stop.store(true, Ordering::SeqCst);
                thread.join().expect("stderr reader thread")
            }
            None => stderr_pty.drain_nonblocking().expect("drain stderr pty"),
        };
        let main = String::from_utf8_lossy(&main).into_owned();
        let saved_fd = main
            .find(SAVED_FD)
            .and_then(|at| {
                main[at + SAVED_FD.len()..]
                    .lines()
                    .next()
                    .and_then(|line| line.trim().parse().ok())
            })
            .unwrap_or(-1);
        let status = done_line
            .parse()
            .unwrap_or_else(|_| panic!("{shell}: bad status {done_line:?} in {main:?}"));
        println!("{shell}: saved fd 2 in fd {saved_fd}");
        Some(Outcome {
            main,
            err,
            status,
            saved_fd,
            stderr_pty,
        })
    }

    macro_rules! per_shell {
        ($case:ident) => {
            mod $case {
                #[test]
                fn bash() {
                    super::$case("bash");
                }

                #[test]
                fn zsh() {
                    super::$case("zsh");
                }
            }
        };
    }

    fn both_fds_are_terminals(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "if test -t 1 && test -t 2; then echo TTY-BOTH; else echo TTY-MISSING; fi\ntty <&2",
            ErrReading::DrainAfterExit,
            |_, _| {},
        ) else {
            return;
        };
        assert!(outcome.main.contains("TTY-BOTH"), "{:?}", outcome.main);
        let slave_path = outcome.stderr_pty.slave_path().display().to_string();
        assert!(
            outcome.main.contains(&slave_path),
            "fd 2 is not {slave_path}: {:?}",
            outcome.main
        );
        assert!(outcome.saved_fd >= 10, "saved fd {}", outcome.saved_fd);
        assert_eq!(outcome.err, b"", "{:?}", outcome.err_text());
    }
    per_shell!(both_fds_are_terminals);

    fn streams_are_split(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "sh -c 'printf \"out-marker\\n\"; printf \"err-marker\\n\" >&2'",
            ErrReading::DrainAfterExit,
            |_, _| {},
        ) else {
            return;
        };
        assert_eq!(outcome.status, 0);
        assert!(
            outcome.main.contains("out-marker\r\n"),
            "{:?}",
            outcome.main
        );
        assert!(!outcome.main.contains("err-marker"), "{:?}", outcome.main);
        // ONLCR on the stderr PTY: the program wrote "\n", the stream carries "\r\n".
        assert_eq!(outcome.err_text(), "err-marker\r\n");
    }
    per_shell!(streams_are_split);

    fn ls_keeps_colors(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "ls --color=always -d colored_dir does-not-exist",
            ErrReading::DrainAfterExit,
            |dir, _| std::fs::create_dir(dir.join("colored_dir")).expect("mkdir"),
        ) else {
            return;
        };
        assert_ne!(outcome.status, 0, "ls should fail on the missing path");
        assert!(
            outcome.main.contains("\x1b["),
            "no color: {:?}",
            outcome.main
        );
        assert!(outcome.main.contains("colored_dir"), "{:?}", outcome.main);
        assert!(
            !outcome.main.contains("does-not-exist"),
            "{:?}",
            outcome.main
        );
        let err = outcome.err_text();
        assert!(err.contains("does-not-exist"), "{err:?}");
        assert!(!err.contains("colored_dir"), "{err:?}");
    }
    per_shell!(ls_keeps_colors);

    fn stty_sees_resized_stderr(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "printf 'size=%s\\n' \"$(stty size <&2)\"",
            ErrReading::DrainAfterExit,
            |_, stderr_pty| stderr_pty.resize(size(33, 101)).expect("resize"),
        ) else {
            return;
        };
        assert_eq!(outcome.status, 0, "{:?}", outcome.err_text());
        // The main PTY stays 24x80, so this can only come from fd 2.
        assert!(outcome.main.contains("size=33 101"), "{:?}", outcome.main);
    }
    per_shell!(stty_sees_resized_stderr);

    /// 8 KiB plus a marker stays under the 12 KiB the kernel holds unread even for large writes,
    /// so a command can write it with nobody reading and exit.
    fn drain_after_exit_gets_everything(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "head -c 8192 /dev/zero | tr '\\0' e >&2; printf tail-marker >&2",
            ErrReading::DrainAfterExit,
            |_, _| {},
        ) else {
            return;
        };
        assert_eq!(outcome.status, 0);
        let mut expected = vec![b'e'; 8192];
        expected.extend_from_slice(b"tail-marker");
        assert_eq!(outcome.err.len(), expected.len());
        assert!(outcome.err == expected, "stderr stream differs");
        assert!(!outcome.main.contains("eeee"), "{:?}", outcome.main);
    }
    per_shell!(drain_after_exit_gets_everything);

    /// 64 KiB is more than the kernel holds unread, so it only gets through with a reader.
    fn concurrent_reader_gets_large_burst(shell: &str) {
        let Some(outcome) = run_in_shell(
            shell,
            "head -c 65536 /dev/zero | tr '\\0' e >&2; printf tail-marker >&2",
            ErrReading::Concurrent,
            |_, _| {},
        ) else {
            return;
        };
        assert_eq!(outcome.status, 0);
        let mut expected = vec![b'e'; 65536];
        expected.extend_from_slice(b"tail-marker");
        assert_eq!(outcome.err.len(), expected.len());
        assert!(outcome.err == expected, "stderr stream differs");
    }
    per_shell!(concurrent_reader_gets_large_burst);

    #[test]
    fn stderr_pty_open_drain_and_resize() {
        let pty = StderrPty::open(size(24, 80)).expect("open");
        let path = pty.slave_path().to_path_buf();
        assert!(path.exists(), "{path:?}");
        assert!(path.starts_with("/dev"), "{path:?}");

        assert_eq!(pty.drain_nonblocking().expect("drain empty"), b"");

        let mut slave = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(&path)
            .expect("open slave by path");
        slave.write_all(b"a\nb").expect("write");
        drop(slave);
        // The held slave keeps the master readable after the writer closed: no EIO, and the
        // newline went through ONLCR.
        assert_eq!(pty.drain_nonblocking().expect("drain"), b"a\r\nb");
        assert_eq!(pty.drain_nonblocking().expect("drain again"), b"");

        let initial = pty.window_size().expect("size");
        assert_eq!((initial.num_lines, initial.num_cols), (24, 80));
        pty.resize(size(33, 101)).expect("resize");
        let resized = pty.window_size().expect("size");
        assert_eq!(
            (
                resized.num_lines,
                resized.num_cols,
                resized.cell_width,
                resized.cell_height
            ),
            (33, 101, 9, 18)
        );

        // The drain left the master blocking, as it found it.
        let flags = unsafe { libc::fcntl(pty.master_fd().as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_NONBLOCK, 0);
    }
}
