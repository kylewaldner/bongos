//! The attach bridge (`bongos --attach-bridge`): the MCP bridge's relay, pointed at the attach
//! socket. It finds the single live `attach-<pid>.sock` and the token beside it, never reads the
//! MCP environment variables, and says [`NOT_ATTACHABLE`] when no app is attachable. Stdout carries
//! only protocol lines; diagnostics go to stderr.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

use bongos_mcp_model::bridge::{Sleeper, ThreadSleeper, run};
use bongos_mcp_model::{SocketDirInputs, pid_alive};

use crate::{ATTACH_DISCOVERY, NOT_ATTACHABLE, live_attach_socket};

/// The prefix the shared relay puts on its diagnostics.
const MCP_PREFIX: &str = "bongos mcp bridge:";
/// The prefix this bridge's diagnostics carry.
const ATTACH_PREFIX: &str = "bongos attach bridge:";

/// Runs the attach bridge of this process and returns the exit code.
pub fn main(data_dir: PathBuf, custom_data_dir: bool) -> i32 {
    let inputs = SocketDirInputs::from_env(data_dir, custom_data_dir);
    run_attach(
        &inputs,
        &pid_alive,
        BufReader::new(io::stdin()),
        &mut io::stdout(),
        &mut io::stderr(),
        &ThreadSleeper,
    )
}

/// Runs the relay with an injected process check, stdio and sleeper. Discovery runs again on every
/// reconnect.
pub fn run_attach(
    inputs: &SocketDirInputs,
    alive: &dyn Fn(i32) -> bool,
    stdin: impl BufRead + Send + 'static,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    sleeper: &dyn Sleeper,
) -> i32 {
    let discover = || discover_attach(inputs, alive);
    let mut stderr = PrefixRewriter::new(stderr);
    run(&discover, stdin, stdout, &mut stderr, sleeper)
}

/// Finds the attach socket and its token. Only an attach socket something listens on counts (a
/// stale file whose pid was reused does not), and the MCP overrides are never consulted.
pub fn discover_attach(
    inputs: &SocketDirInputs,
    alive: &dyn Fn(i32) -> bool,
) -> Result<(PathBuf, String), String> {
    ATTACH_DISCOVERY
        .discover(None, None, inputs, &|pid| {
            alive(pid) && live_attach_socket(inputs, pid).is_some()
        })
        .map_err(|error| {
            if error.starts_with("no live ") || error.starts_with("cannot read ") {
                NOT_ATTACHABLE.to_string()
            } else {
                error
            }
        })
}

/// Passes lines to `inner`, swapping the MCP bridge's diagnostic prefix for this bridge's.
struct PrefixRewriter<W: Write> {
    inner: W,
    line: Vec<u8>,
}

impl<W: Write> PrefixRewriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            line: Vec::new(),
        }
    }

    fn emit_line(&mut self) -> io::Result<()> {
        let line = std::mem::take(&mut self.line);
        match line.strip_prefix(MCP_PREFIX.as_bytes()) {
            Some(rest) => {
                self.inner.write_all(ATTACH_PREFIX.as_bytes())?;
                self.inner.write_all(rest)
            }
            None => self.inner.write_all(&line),
        }
    }
}

impl<W: Write> Write for PrefixRewriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for &byte in bytes {
            self.line.push(byte);
            if byte == b'\n' {
                self.emit_line()?;
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::thread;
    use std::time::Duration;

    use bongos_mcp_model::{Hello, HelloReply};
    use serde_json::{Value, json};

    use crate::{SETUP_LINE, attach_socket_name, attach_token_name};

    /// Generous hang guard; nothing waits this long when it works.
    const GUARD: Duration = Duration::from_secs(30);

    struct NoSleep;

    impl Sleeper for NoSleep {
        fn sleep(&self, _: Duration) {}
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
        inputs: SocketDirInputs,
        run: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::Builder::new().prefix("bab").tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let run = base.join("run");
        std::fs::create_dir_all(&run).unwrap();
        assert!(run.as_os_str().len() <= 80, "{run:?} is too long");
        let inputs = SocketDirInputs {
            xdg_runtime_dir: None,
            data_dir: base.clone(),
            custom_data_dir: true,
            uid: 0,
            pid: 1,
            host: false,
        };
        Fixture {
            _dir: dir,
            base,
            inputs,
            run,
        }
    }

    fn write_token(fixture: &Fixture, pid: i32, token: &str) {
        std::fs::write(fixture.run.join(attach_token_name(pid)), token).unwrap();
    }

    #[test]
    fn setup_text_has_the_setup_line() {
        let text = crate::setup_text();
        assert!(text.contains(SETUP_LINE), "{text}");
        assert!(text.contains("bongos --agent-attach"), "{text}");
        assert!(text.contains("including secrets"), "{text}");
        assert!(text.contains("without asking for approval"), "{text}");
    }

    #[test]
    fn bridge_without_an_attachable_app_says_so_and_exits_1() {
        let fixture = fixture();
        let cause = discover_attach(&fixture.inputs, &|_| true).unwrap_err();
        assert_eq!(cause, NOT_ATTACHABLE);

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_attach(
            &fixture.inputs,
            &|_| true,
            io::Cursor::new(Vec::new()),
            &mut stdout,
            &mut stderr,
            &NoSleep,
        );
        assert_eq!(code, 1);
        assert!(stdout.is_empty());
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(stderr.starts_with(ATTACH_PREFIX), "{stderr}");
        assert!(!stderr.contains("mcp bridge"), "{stderr}");
        assert!(stderr.contains(NOT_ATTACHABLE), "{stderr}");
    }

    #[test]
    fn several_live_attach_sockets_name_user_data_dir() {
        let fixture = fixture();
        let _first = UnixListener::bind(fixture.run.join(attach_socket_name(4001))).unwrap();
        let _second = UnixListener::bind(fixture.run.join(attach_socket_name(4002))).unwrap();
        write_token(&fixture, 4001, "a");
        write_token(&fixture, 4002, "b");
        let cause = discover_attach(&fixture.inputs, &|_| true).unwrap_err();
        assert!(cause.contains("2 bongos instances"), "{cause}");
        assert!(cause.contains("--user-data-dir"), "{cause}");
        assert!(cause.contains("attach-4001.sock"), "{cause}");
    }

    #[test]
    fn mcp_overrides_are_ignored_and_no_attach_socket_is_not_attachable() {
        let fixture = fixture();
        let mcp = fixture.run.join("mcp-100.sock");
        let _mcp_listener = UnixListener::bind(&mcp).unwrap();
        std::fs::create_dir_all(fixture.base.join("mcp")).unwrap();
        std::fs::write(fixture.base.join("mcp/manual-token"), "manual").unwrap();
        // The underlying discovery ignores a socket and token in its environment arguments.
        let cause = ATTACH_DISCOVERY
            .discover(
                Some(mcp.clone().into_os_string()),
                Some("chat-token".into()),
                &fixture.inputs,
                &|_| true,
            )
            .unwrap_err();
        assert!(cause.starts_with("no live "), "{cause}");
        // An MCP socket alone is never attachable.
        assert_eq!(
            discover_attach(&fixture.inputs, &|_| true).unwrap_err(),
            NOT_ATTACHABLE
        );
        // With an attach socket, it and the token file beside it are picked.
        let socket = fixture.run.join(attach_socket_name(4003));
        let _listener = UnixListener::bind(&socket).unwrap();
        write_token(&fixture, 4003, "attach-secret\n");
        let found = discover_attach(&fixture.inputs, &|_| true).unwrap();
        assert_eq!(found, (socket.clone(), "attach-secret".to_string()));
        let found = ATTACH_DISCOVERY
            .discover(
                Some(mcp.into_os_string()),
                Some("chat-token".into()),
                &fixture.inputs,
                &|_| true,
            )
            .unwrap();
        assert_eq!(found, (socket, "attach-secret".to_string()));
        // A missing token file reads as not attachable too.
        std::fs::remove_file(fixture.run.join(attach_token_name(4003))).unwrap();
        assert_eq!(
            discover_attach(&fixture.inputs, &|_| true).unwrap_err(),
            NOT_ATTACHABLE
        );
    }

    #[test]
    fn stale_socket_with_a_reused_pid_is_not_attachable() {
        let fixture = fixture();
        let socket = fixture.run.join(attach_socket_name(4004));
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());
        write_token(&fixture, 4004, "old");
        assert_eq!(
            discover_attach(&fixture.inputs, &|_| true).unwrap_err(),
            NOT_ATTACHABLE
        );
    }

    /// A stdin the test controls: it reads what is sent and ends when the sender drops.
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
            let text = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
            self.sender.send(text).ok();
            Ok(())
        }
    }

    fn read_line(reader: &mut BufReader<UnixStream>) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.trim_end().to_string()
    }

    /// Answers the hello, then each request line until the bridge closes.
    fn serve(listener: UnixListener, token: &'static str) {
        // Discovery probes the socket with a connection that sends nothing; skip it.
        let (mut reader, mut writer, hello_line) = loop {
            let (stream, _) = listener.accept().unwrap();
            let writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let line = read_line(&mut reader);
            if !line.is_empty() {
                break (reader, writer, line);
            }
        };
        let hello: Hello = serde_json::from_str(&hello_line).unwrap();
        assert_eq!(hello, Hello::new(token, false));
        let mut reply = serde_json::to_string(&HelloReply::accepted()).unwrap();
        reply.push('\n');
        writer.write_all(reply.as_bytes()).unwrap();
        loop {
            let line = read_line(&mut reader);
            if line.is_empty() {
                return;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str() {
                Some("initialize") => json!({"serverInfo": {"name": "bongos-app"}}),
                Some("tools/list") => json!({"tools": []}),
                other => panic!("unexpected method {other:?}"),
            };
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            writer.write_all(format!("{answer}\n").as_bytes()).unwrap();
        }
    }

    #[test]
    fn bridge_relays_to_the_attach_server() {
        let fixture = fixture();
        let pid = std::process::id() as i32;
        let listener = UnixListener::bind(fixture.run.join(attach_socket_name(pid))).unwrap();
        write_token(&fixture, pid, "attach-secret\n");
        let server = thread::spawn(move || serve(listener, "attach-secret"));

        let (stdin_tx, chunks) = channel();
        let (out, stdout_rx) = channel();
        let inputs = fixture.inputs;
        let bridge = thread::spawn(move || {
            let mut stdout = ChannelWriter {
                sender: out,
                pending: Vec::new(),
            };
            let mut stderr = Vec::new();
            let stdin = BufReader::new(PipeReader {
                chunks,
                buffer: Vec::new(),
            });
            let code = run_attach(
                &inputs,
                &pid_alive,
                stdin,
                &mut stdout,
                &mut stderr,
                &NoSleep,
            );
            (code, String::from_utf8(stderr).unwrap())
        });

        let exchange = |request: &str| -> Value {
            stdin_tx.send(format!("{request}\n").into_bytes()).unwrap();
            match stdout_rx.recv_timeout(GUARD) {
                Ok(text) => serde_json::from_str(text.trim()).unwrap(),
                Err(RecvTimeoutError::Timeout) => panic!("no stdout line"),
                Err(RecvTimeoutError::Disconnected) => panic!("bridge ended without a line"),
            }
        };
        let initialize = exchange(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#);
        assert_eq!(initialize["id"], 1);
        assert_eq!(initialize["result"]["serverInfo"]["name"], "bongos-app");
        let tools = exchange(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        assert_eq!(tools["id"], 2);
        assert_eq!(tools["result"], json!({"tools": []}));

        drop(stdin_tx);
        let (code, stderr) = bridge.join().unwrap();
        assert_eq!((code, stderr.as_str()), (0, ""));
        server.join().unwrap();
    }
}
