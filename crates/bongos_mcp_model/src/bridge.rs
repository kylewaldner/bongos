//! The MCP bridge (`bongos --mcp-bridge`): a stdio-to-socket relay that lets an agent which only
//! speaks MCP over stdio reach the IDE's MCP server on its Unix socket.
//!
//! The bridge finds the socket and token (from `BONGOS_MCP_SOCKET` and `BONGOS_MCP_TOKEN`, or, for
//! a manual setup, the single live socket in the socket directory and `<data dir>/mcp/manual-token`),
//! sends the handshake line, then relays newline-delimited JSON-RPC both ways. When the server goes
//! away while stdin is still open it answers every in-flight request with an error and reconnects
//! with `resume: true`, up to [`MAX_RECONNECTS`] times. Stdout carries only protocol lines;
//! diagnostics go to stderr.

use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::socket::prefixed_pid;
use crate::{Hello, HelloReply, SocketDirInputs, pid_alive};

/// The environment variable naming the server socket.
pub const SOCKET_ENV: &str = "BONGOS_MCP_SOCKET";
/// The environment variable holding the session token.
pub const TOKEN_ENV: &str = "BONGOS_MCP_TOKEN";
/// How many times the bridge reconnects after the server went away before it gives up.
pub const MAX_RECONNECTS: u32 = 5;
/// The JSON-RPC error code of the answer to an in-flight request lost to a restart.
pub const RESTART_ERROR_CODE: i64 = -32000;
/// The message of that answer.
pub const RESTART_ERROR_MESSAGE: &str = "bongos MCP server restarted; retry";

/// The file under `<data dir>/mcp/` holding the token of a manual setup.
const MANUAL_TOKEN_PATH: &str = "mcp/manual-token";

/// Sleeps between reconnect tries; tests inject one that only records.
pub trait Sleeper {
    fn sleep(&self, duration: Duration);
}

/// Sleeps the thread.
pub struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

/// The wait before reconnect try `attempt` (1-based): 100 ms doubling each time.
fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(100u64 << (attempt.saturating_sub(1)).min(10))
}

/// Where a bridge finds its token when no override names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenSource {
    /// A file at this path under the data directory, the same for every instance (the token of a
    /// manual setup).
    DataDirFile(&'static str),
    /// A file beside the socket, named as the socket with this extension in place of `sock`.
    BesideSocket(&'static str),
}

/// How a bridge finds the server it relays to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Discovery {
    /// The socket file name prefix before the pid: the bridge takes the single live
    /// `<prefix><pid>.sock` in the socket directory.
    pub socket_prefix: &'static str,
    /// Where the token is read.
    pub token_source: TokenSource,
    /// Whether [`SOCKET_ENV`] and [`TOKEN_ENV`] name the socket and token instead, when set.
    pub env_overrides: bool,
}

/// The IDE MCP server's rule: the environment, or the single live `mcp-<pid>.sock` and
/// `<data dir>/mcp/manual-token`.
pub const MCP_DISCOVERY: Discovery = Discovery {
    socket_prefix: "mcp-",
    token_source: TokenSource::DataDirFile(MANUAL_TOKEN_PATH),
    env_overrides: true,
};

impl Discovery {
    /// Finds the socket and token to use. `socket_env` and `token_env` are the values of
    /// [`SOCKET_ENV`] and [`TOKEN_ENV`], used only when [`Self::env_overrides`] is set; an absent
    /// (or empty or ignored) one is looked up: the socket as the only live `<prefix><pid>.sock`
    /// in the socket directory, the token from [`Self::token_source`].
    pub fn discover(
        &self,
        socket_env: Option<OsString>,
        token_env: Option<String>,
        inputs: &SocketDirInputs,
        alive: &dyn Fn(i32) -> bool,
    ) -> Result<(PathBuf, String), String> {
        let (socket_env, token_env) = if self.env_overrides {
            (socket_env, token_env)
        } else {
            (None, None)
        };
        let socket = match socket_env.filter(|value| !value.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => self.single_live_socket(inputs, alive)?,
        };
        let token = match token_env.filter(|value| !value.is_empty()) {
            Some(token) => token,
            None => {
                let path = match self.token_source {
                    TokenSource::DataDirFile(relative) => inputs.data_dir.join(relative),
                    TokenSource::BesideSocket(extension) => socket.with_extension(extension),
                };
                let token = std::fs::read_to_string(&path)
                    .map_err(|error| {
                        if self.env_overrides {
                            format!("no {TOKEN_ENV} and cannot read {}: {error}", path.display())
                        } else {
                            format!("cannot read {}: {error}", path.display())
                        }
                    })?
                    .trim()
                    .to_string();
                if token.is_empty() {
                    return Err(format!("{} is empty", path.display()));
                }
                token
            }
        };
        Ok((socket, token))
    }

    fn single_live_socket(
        &self,
        inputs: &SocketDirInputs,
        alive: &dyn Fn(i32) -> bool,
    ) -> Result<PathBuf, String> {
        let prefix = self.socket_prefix;
        let mut live = Vec::new();
        for dir in inputs.candidates().into_iter().flatten() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(pid) = name.to_str().and_then(|name| prefixed_pid(name, prefix)) else {
                    continue;
                };
                if alive(pid) {
                    live.push(dir.join(format!("{prefix}{pid}.sock")));
                }
            }
        }
        live.sort();
        match live.len() {
            0 if self.env_overrides => Err(format!(
                "no running bongos MCP server found and {SOCKET_ENV} is not set"
            )),
            0 => Err(format!("no live {prefix}<pid>.sock found")),
            1 => Ok(live.remove(0)),
            count if self.env_overrides => Err(format!(
                "{count} bongos instances are running; set {SOCKET_ENV} (and {TOKEN_ENV}) to pick one"
            )),
            count => Err(format!(
                "{count} bongos instances are running ({}); pass --user-data-dir to pick one",
                live.iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

/// Finds the socket and token to use by the IDE MCP server's rule ([`MCP_DISCOVERY`]).
/// `socket_env` and `token_env` are the values of [`SOCKET_ENV`] and [`TOKEN_ENV`]; an absent
/// (or empty) one is looked up: the socket as the only live `mcp-<pid>.sock` in the socket
/// directory, the token in `<data dir>/mcp/manual-token`.
pub fn discover(
    socket_env: Option<OsString>,
    token_env: Option<String>,
    inputs: &SocketDirInputs,
    alive: &dyn Fn(i32) -> bool,
) -> Result<(PathBuf, String), String> {
    MCP_DISCOVERY.discover(socket_env, token_env, inputs, alive)
}

/// Runs the bridge of this process: reads the environment, discovers the socket and token (again
/// on every reconnect, so a manual setup follows a restarted IDE), relays stdin and stdout. Returns
/// the exit code.
pub fn main(data_dir: PathBuf, custom_data_dir: bool) -> i32 {
    main_with(data_dir, custom_data_dir, &MCP_DISCOVERY)
}

/// Runs a bridge that finds its server by `discovery` (again on every reconnect), relaying stdin
/// and stdout. The environment overrides are read only when `discovery` honors them. Returns the
/// exit code.
pub fn main_with(data_dir: PathBuf, custom_data_dir: bool, discovery: &Discovery) -> i32 {
    let inputs = SocketDirInputs::from_env(data_dir, custom_data_dir);
    let discover_now = || {
        let (socket_env, token_env) = if discovery.env_overrides {
            (std::env::var_os(SOCKET_ENV), std::env::var(TOKEN_ENV).ok())
        } else {
            (None, None)
        };
        discovery.discover(socket_env, token_env, &inputs, &pid_alive)
    };
    let stdin = BufReader::new(io::stdin());
    run(
        &discover_now,
        stdin,
        &mut io::stdout(),
        &mut io::stderr(),
        &ThreadSleeper,
    )
}

enum Event {
    Stdin(String),
    StdinEof,
    Server(u64, String),
    ServerEof(u64),
}

struct Connection {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

enum Failure {
    /// The server answered the hello with a refusal; trying again would not help.
    Refused(String),
    Io(String),
}

fn establish(
    discover: &dyn Fn() -> Result<(PathBuf, String), String>,
    resume: bool,
) -> Result<Connection, Failure> {
    let (path, token) = discover().map_err(Failure::Io)?;
    let stream = UnixStream::connect(&path)
        .map_err(|error| Failure::Io(format!("cannot connect to {}: {error}", path.display())))?;
    let mut writer = stream
        .try_clone()
        .map_err(|error| Failure::Io(error.to_string()))?;
    let mut hello = serde_json::to_string(&Hello::new(token, resume))
        .map_err(|error| Failure::Io(error.to_string()))?;
    hello.push('\n');
    writer
        .write_all(hello.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|error| Failure::Io(format!("cannot send the handshake: {error}")))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return Err(Failure::Io("the server closed during the handshake".into())),
        Ok(_) => {}
        Err(error) => return Err(Failure::Io(format!("handshake read failed: {error}"))),
    }
    let reply: HelloReply = serde_json::from_str(line.trim())
        .map_err(|error| Failure::Io(format!("bad handshake reply: {error}")))?;
    if reply.ok {
        Ok(Connection { writer, reader })
    } else {
        Err(Failure::Refused(
            reply.error.unwrap_or_else(|| "refused".to_string()),
        ))
    }
}

/// Whether a JSON-RPC message is a request: it has a method and an id.
fn request_id(message: &Value) -> Option<Value> {
    message.get("method")?;
    message.get("id").filter(|id| !id.is_null()).cloned()
}

/// The id of a JSON-RPC response (an id and no method).
fn response_id(message: &Value) -> Option<Value> {
    if message.get("method").is_some() {
        return None;
    }
    message.get("id").cloned()
}

fn write_line(out: &mut impl Write, line: &str) -> io::Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()
}

/// Relays between `stdin` and `stdout` and the server found by `discover`. Returns the exit code:
/// 0 when stdin ends, 1 when the server refuses, cannot be reached or cannot be reconnected to.
pub fn run(
    discover: &dyn Fn() -> Result<(PathBuf, String), String>,
    stdin: impl BufRead + Send + 'static,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    sleeper: &dyn Sleeper,
) -> i32 {
    let (events, inbox) = mpsc::channel::<Event>();
    spawn_stdin_reader(stdin, events.clone());

    let mut connection = match establish(discover, false) {
        Ok(connection) => connection,
        Err(Failure::Refused(reason)) => {
            writeln!(stderr, "bongos mcp bridge: the server refused: {reason}").ok();
            return 1;
        }
        Err(Failure::Io(reason)) => {
            writeln!(stderr, "bongos mcp bridge: {reason}").ok();
            return 1;
        }
    };
    let mut generation = 0u64;
    loop {
        generation += 1;
        let Connection { mut writer, reader } = connection;
        spawn_server_reader(reader, events.clone(), generation);
        // Requests sent to this connection and not yet answered.
        let mut pending: Vec<Value> = Vec::new();
        loop {
            match inbox.recv() {
                Ok(Event::Stdin(line)) => {
                    if let Some(id) = serde_json::from_str::<Value>(&line)
                        .ok()
                        .as_ref()
                        .and_then(request_id)
                    {
                        pending.push(id);
                    }
                    if write_line(&mut writer, &line).is_err() {
                        break;
                    }
                }
                Ok(Event::StdinEof) | Err(_) => {
                    writer.shutdown(Shutdown::Both).ok();
                    return 0;
                }
                Ok(Event::Server(from, line)) if from == generation => {
                    if let Some(id) = serde_json::from_str::<Value>(&line)
                        .ok()
                        .as_ref()
                        .and_then(response_id)
                    {
                        pending.retain(|known| *known != id);
                    }
                    if write_line(stdout, &line).is_err() {
                        writer.shutdown(Shutdown::Both).ok();
                        return 0;
                    }
                }
                Ok(Event::ServerEof(from)) if from == generation => break,
                Ok(Event::Server(..) | Event::ServerEof(_)) => {}
            }
        }
        writer.shutdown(Shutdown::Both).ok();

        for id in pending {
            let answer = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": RESTART_ERROR_CODE, "message": RESTART_ERROR_MESSAGE},
            });
            if write_line(stdout, &answer.to_string()).is_err() {
                return 0;
            }
        }
        writeln!(
            stderr,
            "bongos mcp bridge: the server went away; reconnecting"
        )
        .ok();

        let mut reconnected = None;
        let mut last_reason = String::new();
        for attempt in 1..=MAX_RECONNECTS {
            sleeper.sleep(backoff(attempt));
            match establish(discover, true) {
                Ok(next) => {
                    reconnected = Some(next);
                    break;
                }
                Err(Failure::Refused(reason)) => {
                    writeln!(stderr, "bongos mcp bridge: the server refused: {reason}").ok();
                    return 1;
                }
                Err(Failure::Io(reason)) => last_reason = reason,
            }
        }
        match reconnected {
            Some(next) => connection = next,
            None => {
                writeln!(
                    stderr,
                    "bongos mcp bridge: giving up after {MAX_RECONNECTS} reconnect tries: {last_reason}"
                )
                .ok();
                return 1;
            }
        }
    }
}

fn spawn_stdin_reader(mut stdin: impl BufRead + Send + 'static, events: Sender<Event>) {
    thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    events.send(Event::StdinEof).ok();
                    return;
                }
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']);
                    if !text.trim().is_empty()
                        && events.send(Event::Stdin(text.to_string())).is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
}

fn spawn_server_reader(mut reader: BufReader<UnixStream>, events: Sender<Event>, generation: u64) {
    thread::spawn(move || {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    events.send(Event::ServerEof(generation)).ok();
                    return;
                }
                Ok(_) => {
                    let text = line.trim_end_matches(['\r', '\n']);
                    if !text.is_empty()
                        && events
                            .send(Event::Server(generation, text.to_string()))
                            .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::sync::{Arc, mpsc::channel};
    use tempfile::TempDir;

    /// Generous hang guard; nothing waits this long when it works.
    const GUARD: Duration = Duration::from_secs(30);

    #[derive(Default)]
    struct RecordingSleeper(Mutex<Vec<Duration>>);

    impl Sleeper for RecordingSleeper {
        fn sleep(&self, duration: Duration) {
            self.0.lock().unwrap().push(duration);
        }
    }

    /// A stdin whose end the test controls: it reads what is sent and ends when the sender drops.
    struct PipeReader {
        chunks: Receiver<Vec<u8>>,
        buffer: Vec<u8>,
    }

    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buffer.is_empty() {
                match self.chunks.recv() {
                    Ok(chunk) => self.buffer = chunk,
                    Err(_) => return Ok(0),
                }
            }
            let count = out.len().min(self.buffer.len());
            out[..count].copy_from_slice(&self.buffer[..count]);
            self.buffer.drain(..count);
            Ok(count)
        }
    }

    /// A stdout that sends each flushed batch of bytes to the test.
    struct ChannelWriter {
        sender: Sender<String>,
        pending: Vec<u8>,
    }

    impl Write for ChannelWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.pending.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            let text = String::from_utf8(std::mem::take(&mut self.pending)).unwrap();
            self.sender.send(text).ok();
            Ok(())
        }
    }

    struct Running {
        stdin: Option<Sender<Vec<u8>>>,
        stdout: Receiver<String>,
        done: thread::JoinHandle<(i32, String)>,
        sleeper: Arc<RecordingSleeper>,
    }

    impl Running {
        fn send(&self, line: &str) {
            self.stdin
                .as_ref()
                .unwrap()
                .send(format!("{line}\n").into_bytes())
                .unwrap();
        }

        fn line(&self) -> String {
            match self.stdout.recv_timeout(GUARD) {
                Ok(text) => text.trim_end().to_string(),
                Err(RecvTimeoutError::Timeout) => panic!("no stdout line"),
                Err(RecvTimeoutError::Disconnected) => panic!("bridge ended without a line"),
            }
        }

        fn close_stdin(&mut self) {
            self.stdin = None;
        }

        fn finish(self) -> (i32, String, Vec<Duration>) {
            let (code, stderr) = self.done.join().unwrap();
            let delays = self.sleeper.0.lock().unwrap().clone();
            (code, stderr, delays)
        }
    }

    fn start(socket: PathBuf) -> Running {
        let (stdin, chunks) = channel();
        let (out, stdout) = channel();
        let sleeper = Arc::new(RecordingSleeper::default());
        let for_thread = sleeper.clone();
        let done = thread::spawn(move || {
            let discover = move || Ok((socket.clone(), "tok".to_string()));
            let mut stdout = ChannelWriter {
                sender: out,
                pending: Vec::new(),
            };
            let mut stderr = Vec::new();
            let stdin = BufReader::new(PipeReader {
                chunks,
                buffer: Vec::new(),
            });
            let code = run(&discover, stdin, &mut stdout, &mut stderr, &*for_thread);
            (code, String::from_utf8(stderr).unwrap())
        });
        Running {
            stdin: Some(stdin),
            stdout,
            done,
            sleeper,
        }
    }

    fn temp() -> (TempDir, PathBuf) {
        let system = std::env::temp_dir();
        let root = if system.as_os_str().len() <= 32 {
            system
        } else {
            PathBuf::from("/tmp")
        };
        let temp = tempfile::Builder::new()
            .prefix("bmb")
            .tempdir_in(root)
            .unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        assert!(base.as_os_str().len() <= 60, "{base:?} is too long");
        (temp, base)
    }

    /// Accepts one connection, checks the hello and answers it.
    fn accept(listener: &UnixListener, resume: bool, reply: &HelloReply) -> BufReader<UnixStream> {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let hello: Hello = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(hello, Hello::new("tok", resume));
        let mut line = serde_json::to_string(reply).unwrap();
        line.push('\n');
        reader.get_mut().write_all(line.as_bytes()).unwrap();
        reader
    }

    fn read_line(reader: &mut BufReader<UnixStream>) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.trim_end().to_string()
    }

    #[test]
    fn bridge_relays_client_lines_to_the_server() {
        let (_temp, base) = temp();
        let path = base.join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut running = start(path);
        let mut server = accept(&listener, false, &HelloReply::accepted());
        let request = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        running.send(request);
        running.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert_eq!(read_line(&mut server), request);
        assert_eq!(
            read_line(&mut server),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        );
        running.close_stdin();
        let (code, stderr, delays) = running.finish();
        assert_eq!((code, stderr.as_str()), (0, ""));
        assert!(delays.is_empty());
    }

    #[test]
    fn bridge_relays_server_lines_to_the_client() {
        let (_temp, base) = temp();
        let path = base.join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut running = start(path);
        let mut server = accept(&listener, false, &HelloReply::accepted());
        let reply = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let notice = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
        server
            .get_mut()
            .write_all(format!("{reply}\n{notice}\n").as_bytes())
            .unwrap();
        assert_eq!(running.line(), reply);
        assert_eq!(running.line(), notice);
        running.close_stdin();
        let (code, stderr, _) = running.finish();
        assert_eq!((code, stderr.as_str()), (0, ""));
    }

    #[test]
    fn bridge_prints_a_refusal_on_stderr_and_exits_1() {
        let (_temp, base) = temp();
        let path = base.join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let running = start(path);
        accept(&listener, false, &HelloReply::refused("bad token"));
        let (code, stderr, delays) = running.finish();
        assert_eq!(code, 1);
        assert!(stderr.contains("bad token"), "{stderr}");
        assert!(delays.is_empty(), "a refusal is not retried");
    }

    fn manual_inputs(base: &Path) -> SocketDirInputs {
        SocketDirInputs {
            xdg_runtime_dir: None,
            data_dir: base.join("data"),
            custom_data_dir: false,
            uid: 0,
            pid: 1,
            host: false,
        }
    }

    #[test]
    fn discovery_takes_the_single_live_socket_and_refuses_several() {
        let (_temp, base) = temp();
        let inputs = manual_inputs(&base);
        let run = base.join("data/run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(base.join("data/mcp")).unwrap();
        std::fs::write(base.join("data/mcp/manual-token"), " secret\n").unwrap();
        for name in ["mcp-4001.sock", "mcp-4003.sock", "notes.txt"] {
            std::fs::write(run.join(name), "").unwrap();
        }
        // 4003 is dead.
        let alive = |pid: i32| pid != 4003;
        let (socket, token) = discover(None, None, &inputs, &alive).unwrap();
        assert_eq!(
            (socket, token),
            (run.join("mcp-4001.sock"), "secret".into())
        );
        // The environment wins over discovery.
        let (socket, token) =
            discover(Some("/x/s.sock".into()), Some("t".into()), &inputs, &alive).unwrap();
        assert_eq!((socket, token), (PathBuf::from("/x/s.sock"), "t".into()));
        // A second live instance is ambiguous.
        std::fs::write(run.join("mcp-4002.sock"), "").unwrap();
        let cause = discover(None, None, &inputs, &alive).unwrap_err();
        assert!(cause.contains("2 bongos instances"), "{cause}");
        // An engine host's socket is not an instance to pick.
        std::fs::remove_file(run.join("mcp-4002.sock")).unwrap();
        std::fs::write(run.join("mcp-host-4005.sock"), "").unwrap();
        let (socket, _) = discover(None, None, &inputs, &alive).unwrap();
        assert_eq!(socket, run.join("mcp-4001.sock"));
    }

    #[test]
    fn discovery_refuses_no_sockets_and_a_missing_token() {
        let (_temp, base) = temp();
        let inputs = manual_inputs(&base);
        let run = base.join("data/run");
        std::fs::create_dir_all(&run).unwrap();
        let cause = discover(None, Some("t".into()), &inputs, &|_| true).unwrap_err();
        assert!(cause.contains("no running bongos MCP server"), "{cause}");
        std::fs::write(run.join("mcp-4001.sock"), "").unwrap();
        let cause = discover(None, None, &inputs, &|_| true).unwrap_err();
        assert!(cause.contains("manual-token"), "{cause}");
        std::fs::create_dir_all(base.join("data/mcp")).unwrap();
        std::fs::write(base.join("data/mcp/manual-token"), "  \n").unwrap();
        let cause = discover(None, None, &inputs, &|_| true).unwrap_err();
        assert!(cause.contains("empty"), "{cause}");
    }

    #[test]
    fn bridge_reconnects_with_resume_and_answers_in_flight_requests() {
        let (_temp, base) = temp();
        let path = base.join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut running = start(path);
        let mut first = accept(&listener, false, &HelloReply::accepted());
        running.send(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#);
        running.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        running.send(r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#);
        read_line(&mut first);
        read_line(&mut first);
        read_line(&mut first);
        // The server answers "a", then goes away with 7 still in flight.
        first
            .get_mut()
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"result\":{}}\n")
            .unwrap();
        assert_eq!(running.line(), r#"{"jsonrpc":"2.0","id":"a","result":{}}"#);
        drop(first);
        let answer: Value = serde_json::from_str(&running.line()).unwrap();
        assert_eq!(
            answer,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "error": {"code": -32000, "message": "bongos MCP server restarted; retry"},
            })
        );
        let mut second = accept(&listener, true, &HelloReply::accepted());
        running.send(r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#);
        assert_eq!(
            read_line(&mut second),
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#
        );
        running.close_stdin();
        let (code, _, delays) = running.finish();
        assert_eq!(code, 0);
        assert_eq!(delays, vec![Duration::from_millis(100)]);
    }

    #[test]
    fn bridge_gives_up_after_five_reconnect_tries() {
        let (_temp, base) = temp();
        let path = base.join("s.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let running = start(path);
        let server = accept(&listener, false, &HelloReply::accepted());
        // The server leaves for good: nothing listens any more.
        drop(server);
        drop(listener);
        let (code, stderr, delays) = running.finish_keeping_stdin();
        assert_eq!(code, 1);
        assert!(stderr.contains("giving up after 5"), "{stderr}");
        let expected: Vec<Duration> = [100, 200, 400, 800, 1600]
            .into_iter()
            .map(Duration::from_millis)
            .collect();
        assert_eq!(delays, expected);
    }

    impl Running {
        /// Waits for the bridge to end on its own while stdin is still open.
        fn finish_keeping_stdin(self) -> (i32, String, Vec<Duration>) {
            let Running {
                stdin,
                done,
                sleeper,
                ..
            } = self;
            let (code, stderr) = done.join().unwrap();
            drop(stdin);
            let delays = sleeper.0.lock().unwrap().clone();
            (code, stderr, delays)
        }
    }

    /// A rule like the attach bridge's: its own prefix, a token beside the socket, no overrides.
    const BESIDE: Discovery = Discovery {
        socket_prefix: "attach-",
        token_source: TokenSource::BesideSocket("token"),
        env_overrides: false,
    };

    #[test]
    fn mcp_discovery_honors_the_environment_overrides() {
        let (_temp, base) = temp();
        let inputs = manual_inputs(&base);
        assert!(MCP_DISCOVERY.env_overrides);
        let run = base.join("data/run");
        std::fs::create_dir_all(&run).unwrap();
        // An attach socket with its token is never the MCP server's instance.
        std::fs::write(run.join("attach-4001.sock"), "").unwrap();
        std::fs::write(run.join("attach-4001.token"), "attach-secret").unwrap();
        let cause = MCP_DISCOVERY
            .discover(None, Some("t".into()), &inputs, &|_| true)
            .unwrap_err();
        assert!(cause.contains("no running bongos MCP server"), "{cause}");
        let found = MCP_DISCOVERY
            .discover(Some("/x/s.sock".into()), Some("t".into()), &inputs, &|_| {
                true
            })
            .unwrap();
        assert_eq!(found, (PathBuf::from("/x/s.sock"), "t".into()));
    }

    #[test]
    fn discovery_without_env_overrides_ignores_them() {
        let (_temp, base) = temp();
        let inputs = manual_inputs(&base);
        let run = base.join("data/run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(base.join("data/mcp")).unwrap();
        std::fs::write(base.join("data/mcp/manual-token"), "manual").unwrap();
        std::fs::write(run.join("mcp-4001.sock"), "").unwrap();
        let socket_env = || Some(OsString::from(run.join("mcp-4001.sock")));
        let token_env = || Some("chat-token".to_string());
        // With no attach socket the overrides are not a fallback.
        let cause = BESIDE
            .discover(socket_env(), token_env(), &inputs, &|_| true)
            .unwrap_err();
        assert!(cause.contains("no live attach-<pid>.sock"), "{cause}");
        // The attach socket and the token beside it win over both overrides.
        std::fs::write(run.join("attach-4002.sock"), "").unwrap();
        std::fs::write(run.join("attach-4002.token"), "attach-secret\n").unwrap();
        let found = BESIDE
            .discover(socket_env(), token_env(), &inputs, &|_| true)
            .unwrap();
        assert_eq!(
            found,
            (run.join("attach-4002.sock"), "attach-secret".to_string())
        );
        // A socket whose token file is missing is refused, naming the file.
        std::fs::remove_file(run.join("attach-4002.token")).unwrap();
        let cause = BESIDE
            .discover(socket_env(), token_env(), &inputs, &|_| true)
            .unwrap_err();
        assert!(cause.contains("attach-4002.token"), "{cause}");
        // Two live attach sockets are ambiguous and named.
        std::fs::write(run.join("attach-4003.sock"), "").unwrap();
        let cause = BESIDE
            .discover(socket_env(), token_env(), &inputs, &|_| true)
            .unwrap_err();
        assert!(cause.contains("2 bongos instances"), "{cause}");
        assert!(cause.contains("--user-data-dir"), "{cause}");
        assert!(cause.contains("attach-4003.sock"), "{cause}");
    }
}
