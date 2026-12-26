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
