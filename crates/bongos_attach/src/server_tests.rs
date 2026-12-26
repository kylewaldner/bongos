//! The attach server against real sockets in short temporary directories. Clients are blocking
//! sockets on their own threads (each read has a generous hang guard); the tests wait on server
//! events and channel messages, never on a timer.

use std::fs::{self, DirBuilder};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_attach_model::{ATTACH_DISCOVERY, attach_socket_name, attach_token_name};
use bongos_mcp::listener::{ServerConfig, current_uid};
use bongos_mcp::{ConnectionContext, LineHandler, McpServer, SessionRegistry, SystemPeerCheck};
use bongos_mcp_model::{
    Clock, SessionIdentity, SessionKind, SocketDirInputs, bind_socket, text_content,
};
use gpui::{AppContext as _, Entity, Subscription, TestAppContext};
use parking_lot::Mutex;
use serde_json::{Value, json};
use smol::channel::Receiver;
use tempfile::TempDir;

use super::*;

/// How long a client waits for a line before the test fails instead of hanging.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The pid the server under test names its files after.
pub(crate) const OWN: u32 = 4101;
/// A pid no process has (above every system's pid limit).
const DEAD: u32 = 999_999_999;

struct FixedClock;

impl Clock for FixedClock {
    fn now_millis(&self) -> i64 {
        1_796_033_600_000
    }
}

/// A short temporary directory (socket paths stay under 100 bytes).
pub(crate) fn short_temp() -> (TempDir, PathBuf) {
    let system = std::env::temp_dir();
    let root = if system.as_os_str().len() <= 32 {
        system
    } else {
        PathBuf::from("/tmp")
    };
    let temp = tempfile::Builder::new()
        .prefix("bat")
        .tempdir_in(root)
        .unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    assert!(
        base.as_os_str().len() <= 40,
        "temporary directory {} is too long for a socket path",
        base.display()
    );
    (temp, base)
}

fn inputs(base: &Path, pid: u32) -> SocketDirInputs {
    SocketDirInputs {
        xdg_runtime_dir: None,
        data_dir: base.join("data"),
        custom_data_dir: true,
        uid: current_uid(),
        pid,
        host: false,
    }
}

/// The options of a server whose files go under `<base>/data/run/`, named after `pid`.
pub(crate) fn test_options(base: &Path, pid: u32) -> AttachOptions {
    AttachOptions {
        socket: inputs(base, pid),
        peer_check: Arc::new(SystemPeerCheck),
        server: ServerConfig::new(current_uid()),
        clock: Arc::new(FixedClock),
    }
}

pub(crate) fn run_dir(base: &Path) -> PathBuf {
    base.join("data").join("run")
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// The names in `dir`, sorted.
pub(crate) fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A started server and its events.
pub(crate) struct Env {
    pub(crate) server: Entity<AttachServer>,
    events: Receiver<AttachEvent>,
    _subscription: Subscription,
}

impl Env {
    pub(crate) fn start(cx: &mut TestAppContext, options: AttachOptions) -> Self {
        Self::start_with(cx, options, None)
    }

    /// Starts a server whose queue reports each queued call on `queued`.
    pub(crate) fn start_with(
        cx: &mut TestAppContext,
        options: AttachOptions,
        queued: Option<Sender<()>>,
    ) -> Self {
        cx.executor().allow_parking();
        let server = cx.new(|cx| {
            let mut server = AttachServer::new(options, cx);
            server.queued = queued;
            server
        });
        let (sender, events) = smol::channel::unbounded();
        let subscription = cx.update(|cx| {
            cx.subscribe(&server, move |_, event: &AttachEvent, _| {
                sender.try_send(event.clone()).ok();
            })
        });
        server.update(cx, |server, cx| server.start(cx));
        Self {
            server,
            events,
            _subscription: subscription,
        }
    }

    pub(crate) fn state(&self, cx: &mut TestAppContext) -> AttachState {
        self.server
            .read_with(cx, |server, _| server.state().clone())
    }

    pub(crate) fn socket(&self, cx: &mut TestAppContext) -> PathBuf {
        self.server
            .read_with(cx, |server, _| server.socket_path().map(Path::to_path_buf))
            .expect("the server listens")
    }

    pub(crate) fn token_file(&self, cx: &mut TestAppContext) -> PathBuf {
        self.server
            .read_with(cx, |server, _| server.token_path().map(Path::to_path_buf))
            .expect("the server listens")
    }

    pub(crate) fn token(&self, cx: &mut TestAppContext) -> String {
        fs::read_to_string(self.token_file(cx))
            .unwrap()
            .trim()
            .to_string()
    }

    pub(crate) fn connections(&self, cx: &mut TestAppContext) -> usize {
        self.server
            .read_with(cx, |server, _| server.connection_count())
    }

    /// Waits for the number of open connections to become `wanted`.
    pub(crate) async fn connections_become(&self, cx: &mut TestAppContext, wanted: usize) {
        let executor = cx.executor();
        while self.connections(cx) != wanted {
            let event = smol::future::or(async { Some(self.events.recv().await) }, async {
                executor.timer(HANG_GUARD).await;
                None
            })
            .await;
            assert!(
                event.is_some(),
                "hang guard: the connection count never became {wanted}"
            );
            event.unwrap().unwrap();
        }
    }

    pub(crate) fn log_entries(&self, cx: &mut TestAppContext) -> Vec<LogEntry> {
        self.server
            .read_with(cx, |server, _| server.log().entries())
    }
}

/// Runs `work` on its own thread and resolves with its answer.
pub(crate) async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        sender.send_blocking(work()).ok();
    });
    receiver.recv().await.expect("the client thread panicked")
}

/// A blocking client of the socket, as the bridge is.
pub(crate) struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Client {
    /// Connects and sends `hello`; the refusal reason on a refusal.
    pub(crate) fn hello(path: &Path, hello: &Value) -> Result<Client, String> {
        let stream = UnixStream::connect(path).map_err(|error| error.to_string())?;
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let writer = stream.try_clone().unwrap();
        let mut client = Client {
            reader: BufReader::new(stream),
            writer,
        };
        client.send(hello);
        let reply = client.receive().ok_or("closed during the handshake")?;
        if reply["ok"] == true {
            Ok(client)
        } else {
            Err(reply["error"].as_str().unwrap_or_default().to_string())
        }
    }

    pub(crate) fn connect(path: &Path, token: &str) -> Result<Client, String> {
        Self::hello(
            path,
            &json!({ "bongos_mcp": 1, "token": token, "resume": false }),
        )
    }

    /// Sends one line. A write to a connection the server already closed is not an error here:
    /// the next [`Self::receive`] reports the close.
    fn send(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).ok();
    }

    /// The next line, or `None` at the end of the stream (or a reset connection).
    pub(crate) fn receive(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(serde_json::from_str(line.trim()).unwrap()),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => None,
            Err(error) => panic!("no answer within the hang guard: {error}"),
        }
    }

    pub(crate) fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let reply = self.receive().expect("the server closed");
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    pub(crate) fn initialize(&mut self) {
        let reply = self.request(0, "initialize", json!({ "protocolVersion": "2025-06-18" }));
        assert_eq!(
            reply["result"]["serverInfo"]["name"], "bongos-app",
            "{reply}"
        );
    }

    /// Sends a `tools/call` without waiting for its answer.
    pub(crate) fn send_call(&mut self, id: u64, tool: &str, arguments: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        }));
    }

    /// The result of a tool call.
    pub(crate) fn call(&mut self, id: u64, tool: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )["result"]
            .clone()
    }
}

/// `token` with its first digit changed.
fn wrong(token: &str) -> String {
    let mut bytes = token.as_bytes().to_vec();
    bytes[0] = if bytes[0] == b'0' { b'1' } else { b'0' };
    String::from_utf8(bytes).unwrap()
}

#[gpui::test]
async fn attach_first_start_creates_private_dir_socket_and_token(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    assert!(!base.join("data").exists());
    let env = Env::start(cx, test_options(&base, OWN));
    let socket = env.socket(cx);
    let run = run_dir(&base);
    assert_eq!(
        env.state(cx),
        AttachState::Listening {
            socket: socket.clone()
        }
    );
    assert_eq!(socket, run.join(attach_socket_name(OWN as i32)));
    assert_eq!(env.token_file(cx), run.join(attach_token_name(OWN as i32)));
    assert_eq!(mode(&run), 0o700);
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(&env.token_file(cx)), 0o600);
    let token = env.token(cx);
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));

    // The token works, and a tool without a handler says it is not available yet.
    let result = off_thread({
        let (socket, token) = (socket.clone(), token.clone());
        move || {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            let listed = client.request(1, "tools/list", json!({}));
            assert_eq!(
                listed["result"]["tools"].as_array().unwrap().len(),
                ATTACH_TOOLS.len()
            );
            client.call(2, "attach_windows", json!({}))
        }
    })
    .await;
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["content"][0]["text"],
        not_available("attach_windows")
    );
    let entries = env.log_entries(cx);
    let call = entries
        .iter()
        .find(|entry| entry.tool.as_deref() == Some("attach_windows"))
        .expect("the call is logged");
    assert_eq!(
        call.error.as_deref(),
        Some(not_available("attach_windows").as_str())
    );
    assert_eq!(call.session.label, ATTACH_LABEL);
    assert!(!format!("{entries:?}").contains(&token));
    assert!(
        env.server
            .read_with(cx, |server, _| server.log().is_memory_only())
    );
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn attach_refuses_wrong_missing_and_mcp_tokens(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    let socket = env.socket(cx);
    let token = env.token(cx);
    // A token of the MCP server's own registry.
    let mcp_registry = SessionRegistry::new();
    let mcp_session = mcp_registry.register(SessionIdentity {
        id: "manual".to_string(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: "manual".to_string(),
    });
    let mcp_token = mcp_session.token().expose_secret().to_string();

    let refusals = off_thread(move || {
        let mut refusals = Vec::new();
        for token in [wrong(&token), mcp_token] {
            refusals.push(Client::connect(&socket, &token).err());
        }
        for hello in [
            json!({ "bongos_mcp": 1 }),
            json!({ "bongos_mcp": 1, "token": "" }),
        ] {
            refusals.push(Client::hello(&socket, &hello).err());
        }
        refusals
    })
    .await;
    let unknown = Some("unknown token".to_string());
    let missing = Some("missing token".to_string());
    assert_eq!(
        refusals,
        vec![unknown.clone(), unknown, missing.clone(), missing]
    );
    assert_eq!(env.connections(cx), 0);
    env.server.update(cx, |server, cx| server.detach(cx));
}

/// Answers nothing; the MCP server under test only needs to refuse or accept hellos.
struct Silent;

impl LineHandler for Silent {
    fn handle_line(&self, _: &ConnectionContext, _: String) -> BoxFuture<Vec<String>> {
        Box::pin(async { Vec::new() })
    }
}

#[gpui::test]
async fn attach_token_is_refused_by_the_mcp_server(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    let attach_token = env.token(cx);

    // The MCP server of the same process, with its own registry, in the same directory.
    let registry = SessionRegistry::new();
    let mcp_session = registry.register(SessionIdentity {
        id: "manual".to_string(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: "manual".to_string(),
    });
    let mcp_token = mcp_session.token().expose_secret().to_string();
    let (mcp, _events) = McpServer::new(
        registry,
        Arc::new(Silent),
        Arc::new(cx.executor()),
        Arc::new(SystemPeerCheck),
        ServerConfig::new(current_uid()),
    );
    let (mcp_socket, listener) = bind_socket(&inputs(&base, OWN)).unwrap();
    assert_eq!(mcp_socket.parent(), env.socket(cx).parent());
    mcp.start(listener).unwrap();

    let (refused, accepted) = off_thread(move || {
        (
            Client::connect(&mcp_socket, &attach_token).err(),
            Client::connect(&mcp_socket, &mcp_token).is_ok(),
        )
    })
    .await;
    assert_eq!(refused.as_deref(), Some("unknown token"));
    assert!(accepted, "the MCP server's own token is accepted");
    // Binding the MCP socket did not sweep the live attach socket.
    assert!(env.socket(cx).exists());
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn attach_detach_fails_the_next_call_and_a_restart_mints_a_new_token(
    cx: &mut TestAppContext,
) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    let socket = env.socket(cx);
    let token_file = env.token_file(cx);
    let old_token = env.token(cx);
    let client = off_thread({
        let (socket, token) = (socket.clone(), old_token.clone());
        move || {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            client
        }
    })
    .await;
    env.connections_become(cx, 1).await;

    env.server.update(cx, |server, cx| server.detach(cx));
    assert_eq!(env.state(cx), AttachState::Detached);
    assert!(!socket.exists());
    assert!(!token_file.exists());
    assert_eq!(env.connections(cx), 0);
    // The next call on the open connection gets no answer: the connection is closed.
    let mut client = client;
    let answer = off_thread(move || {
        client.send_call(5, "attach_windows", json!({}));
        client.receive()
    })
    .await;
    assert!(answer.is_none(), "{answer:?}");
    // Detached stays detached.
    env.server.update(cx, |server, cx| server.start(cx));
    assert_eq!(env.state(cx), AttachState::Detached);
    assert!(!socket.exists());

    // The next start of the app mints a new token; the old one never works again.
    let restarted = Env::start(cx, test_options(&base, OWN));
    assert_eq!(restarted.socket(cx), socket);
    let new_token = restarted.token(cx);
    assert_ne!(new_token, old_token);
    let (old, new) = off_thread(move || {
        (
            Client::connect(&socket, &old_token).err(),
            Client::connect(&socket, &new_token).is_ok(),
        )
    })
    .await;
    assert_eq!(old.as_deref(), Some("unknown token"));
    assert!(new);
    restarted.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
fn attach_bind_failure_leaves_no_listener_and_no_files(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let run = run_dir(&base);
    DirBuilder::new().recursive(true).create(&run).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    let env = Env::start(cx, test_options(&base, OWN));
    let AttachState::Failed { reason } = env.state(cx) else {
        panic!("the server started: {:?}", env.state(cx));
    };
    assert!(reason.contains("open to other users"), "{reason}");
    env.server.read_with(cx, |server, _| {
        assert!(server.socket_path().is_none());
        assert!(server.token_path().is_none());
        assert_eq!(server.connection_count(), 0);
    });
    assert!(names(&run).is_empty(), "{:?}", names(&run));
    // The app runs on: detaching the failed server is harmless.
    env.server.update(cx, |server, cx| server.detach(cx));
    assert_eq!(env.state(cx), AttachState::Detached);
}

#[gpui::test]
fn attach_token_write_failure_unbinds_the_socket(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let run = run_dir(&base);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run)
        .unwrap();
    // A directory where the token file goes: the exclusive create fails.
    let token_file = run.join(attach_token_name(OWN as i32));
    fs::create_dir(&token_file).unwrap();
    let env = Env::start(cx, test_options(&base, OWN));
    let AttachState::Failed { reason } = env.state(cx) else {
        panic!("the server started: {:?}", env.state(cx));
    };
    assert!(reason.contains("cannot write"), "{reason}");
    assert!(
        env.server
            .read_with(cx, |server, _| server.socket_path().is_none())
    );
    // The socket bound before the token was unlinked; only the planted directory is left.
    assert_eq!(names(&run), vec![attach_token_name(OWN as i32)]);
    assert!(token_file.is_dir());
}

#[gpui::test]
fn attach_crash_between_writes_leaves_no_token_and_the_next_start_sweeps(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    // An earlier app bound its socket and died before writing the token.
    let (crashed, listener) = bind_socket_as(&inputs(&base, DEAD), SocketKind::Attach).unwrap();
    let found = ATTACH_DISCOVERY.discover(None, None, &inputs(&base, OWN), &|_| true);
    let refusal = found.expect_err("the bridge found a token");
    assert!(refusal.contains("cannot read"), "{refusal}");
    assert!(
        refusal.contains(&attach_token_name(DEAD as i32)),
        "{refusal}"
    );
    drop(listener);
    assert!(crashed.exists());

    let env = Env::start(cx, test_options(&base, OWN));
    assert!(!crashed.exists(), "the stale socket was not swept");
    assert_eq!(
        names(&run_dir(&base)),
        vec![
            attach_socket_name(OWN as i32),
            attach_token_name(OWN as i32)
        ]
    );
    env.server.update(cx, |server, cx| server.detach(cx));
    assert!(names(&run_dir(&base)).is_empty());
}

#[gpui::test]
fn attach_start_sweeps_dead_pids_files_and_keeps_the_rest(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let run = run_dir(&base);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run)
        .unwrap();
    let live = std::process::id() as i32;
    let dead = DEAD as i32;
    let kept = [
        attach_socket_name(live),
        attach_token_name(live),
        format!("mcp-{dead}.sock"),
        format!("mcp-host-{dead}.sock"),
        "attach-notes.token".to_string(),
    ];
    let swept = [attach_socket_name(dead), attach_token_name(dead)];
    for name in kept.iter().chain(&swept) {
        fs::write(run.join(name), "x").unwrap();
    }
    let env = Env::start(cx, test_options(&base, OWN));
    assert!(matches!(env.state(cx), AttachState::Listening { .. }));
    let mut expected: Vec<String> = kept.to_vec();
    expected.push(attach_socket_name(OWN as i32));
    expected.push(attach_token_name(OWN as i32));
    expected.sort();
    assert_eq!(names(&run), expected);
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn attach_concurrent_callers_are_served_one_at_a_time_in_order(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let (queued, queue) = smol::channel::unbounded();
    let env = Env::start_with(cx, test_options(&base, OWN), Some(queued));
    let socket = env.socket(cx);
    let token = env.token(cx);

    // `attach_type_text` records when each call starts and ends; the call typing "a" waits for
    // the test to open the gate.
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let (started, starts) = smol::channel::unbounded::<String>();
    let (open, gate) = smol::channel::bounded::<()>(1);
    env.server.update(cx, |server, _| {
        let trace = trace.clone();
        server.register_handler("attach_type_text", move |input, cx| {
            let text = input["text"].as_str().unwrap_or_default().to_string();
            trace.lock().push(format!("start {text}"));
            started.try_send(text.clone()).ok();
            let (trace, gate) = (trace.clone(), gate.clone());
            cx.background_spawn(async move {
                if text == "a" {
                    gate.recv().await.ok();
                }
                trace.lock().push(format!("end {text}"));
                Ok(vec![text_content(&text)])
            })
        });
    });

    let first = off_thread({
        let (socket, token) = (socket.clone(), token.clone());
        move || {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            client.send_call(1, "attach_type_text", json!({ "text": "a" }));
            client
        }
    })
    .await;
    assert_eq!(starts.recv().await.unwrap(), "a");
    queue.recv().await.unwrap();

    // The second agent's call arrives while the first one's is still running.
    let second = off_thread(move || {
        let mut client = Client::connect(&socket, &token).unwrap();
        client.initialize();
        client.send_call(2, "attach_type_text", json!({ "text": "b" }));
        client
    })
    .await;
    queue.recv().await.unwrap();
    assert_eq!(*trace.lock(), vec!["start a".to_string()]);

    open.send(()).await.unwrap();
    let answers = off_thread(move || {
        let (mut first, mut second) = (first, second);
        (first.receive().unwrap(), second.receive().unwrap())
    })
    .await;
    assert_eq!(
        answers.0["result"]["content"][0]["text"], "a",
        "{answers:?}"
    );
    assert_eq!(
        answers.1["result"]["content"][0]["text"], "b",
        "{answers:?}"
    );
    assert_eq!(*trace.lock(), vec!["start a", "end a", "start b", "end b"]);
    let logged: Vec<Value> = env
        .log_entries(cx)
        .into_iter()
        .filter(|entry| entry.tool.as_deref() == Some("attach_type_text"))
        .map(|entry| entry.arguments)
        .collect();
    assert_eq!(logged, vec![json!({ "text": "a" }), json!({ "text": "b" })]);
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn attach_input_calls_type_into_the_window_and_the_log_holds_the_text(
    cx: &mut TestAppContext,
) {
    let (_temp, base) = short_temp();
    let (queued, queue) = smol::channel::unbounded();
    let env = Env::start_with(cx, test_options(&base, OWN), Some(queued));
    env.server
        .update(cx, |server, _| crate::input::register(server));
    let (window, seen) = crate::input::tests::open_probe(cx);
    let window_id = window.window_id().as_u64();
    let socket = env.socket(cx);
    let token = env.token(cx);

    // Two agents each send a call at once; every call's keys arrive together, never mixed with
    // the other's.
    let clients = off_thread(move || {
        let mut clients = Vec::new();
        for (id, text) in [(1, "aaaa"), (2, "bbbb")] {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            client.send_call(
                id,
                "attach_type_text",
                json!({ "text": text, "window": window_id }),
            );
            clients.push(client);
        }
        clients
    })
    .await;
    queue.recv().await.unwrap();
    queue.recv().await.unwrap();
    let answers = off_thread(move || {
        clients
            .into_iter()
            .map(|mut client| client.receive().unwrap())
            .collect::<Vec<_>>()
    })
    .await;
    for answer in &answers {
        assert_eq!(
            answer["result"]["content"][0]["text"], "typed 4 characters",
            "{answer}"
        );
    }
    cx.run_until_parked();
    let typed: String = seen.borrow().keys.concat();
    assert!(typed == "aaaabbbb" || typed == "bbbbaaaa", "{typed}");

    let logged: Vec<Value> = env
        .log_entries(cx)
        .into_iter()
        .filter(|entry| entry.tool.as_deref() == Some("attach_type_text"))
        .map(|entry| entry.arguments["text"].clone())
        .collect();
    assert_eq!(logged.len(), 2);
    assert!(logged.contains(&json!("aaaa")), "{logged:?}");
    assert!(logged.contains(&json!("bbbb")), "{logged:?}");
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn attach_two_agents_clicks_on_one_window_are_served_whole_one_after_the_other(
    cx: &mut TestAppContext,
) {
    let (_temp, base) = short_temp();
    let (queued, queue) = smol::channel::unbounded();
    let env = Env::start_with(cx, test_options(&base, OWN), Some(queued));
    env.server
        .update(cx, |server, _| crate::input::register(server));
    let (window, seen) = crate::input::tests::open_probe(cx);
    let window_id = window.window_id().as_u64();
    let socket = env.socket(cx);
    let token = env.token(cx);

    // Two agents each double-click a different pane at once; every call's presses and releases
    // arrive together, never mixed with the other's.
    let points = [crate::input::tests::cell(0), crate::input::tests::cell(1)];
    let clients = off_thread(move || {
        let mut clients = Vec::new();
        for (id, (x, y)) in [1, 2].into_iter().zip(points) {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            client.send_call(
                id,
                "attach_click",
                json!({ "x": x, "y": y, "count": 2, "window": window_id }),
            );
            clients.push(client);
        }
        clients
    })
    .await;
    queue.recv().await.unwrap();
    queue.recv().await.unwrap();
    let answers = off_thread(move || {
        clients
            .into_iter()
            .map(|mut client| client.receive().unwrap())
            .collect::<Vec<_>>()
    })
    .await;
    assert_eq!(
        answers[0]["result"]["content"][0]["text"], "clicked at (50, 50)",
        "{answers:?}"
    );
    assert_eq!(
        answers[1]["result"]["content"][0]["text"], "clicked at (150, 50)",
        "{answers:?}"
    );
    cx.run_until_parked();
    let double_click = |x: u32| {
        vec![
            format!("down {x} 1"),
            format!("up {x} 1"),
            format!("down {x} 2"),
            format!("up {x} 2"),
        ]
    };
    let seen = seen.borrow().mouse.clone();
    let first_then_second = [double_click(50), double_click(150)].concat();
    let second_then_first = [double_click(150), double_click(50)].concat();
    assert!(
        seen == first_then_second || seen == second_then_first,
        "{seen:?}"
    );
    env.server.update(cx, |server, cx| server.detach(cx));
}
