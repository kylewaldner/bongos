//! Accepts connections on the MCP socket, checks each one's handshake and hands the accepted
//! ones' lines to a [`LineHandler`].
//!
//! A client first sends one hello line, `{"bongos_mcp":1,"token":"<hex>","resume":false}`. The
//! server answers `{"ok":true}`, or `{"ok":false,"error":"<reason>"}` and closes. After that every
//! line is a JSON-RPC message handed to the handler with the connection's identity; its reply lines
//! are written back in order. Connections run concurrently.
//!
//! Before reading the hello, the peer's uid must be this process's uid. Every outcome is sent as a
//! [`ConnectionEvent`]; no event, reply or `Debug` output holds a token. The event channel is
//! bounded: when its receiver falls [`EVENT_CAPACITY`] events behind, later events are dropped.

use std::fmt;
use std::future::Future;
use std::io;
use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use bongos_mcp_model::{HelloReply, PROTOCOL_VERSION, SessionIdentity};
use serde_json::Value;
use smol::channel::{Receiver, Sender};
use smol::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use smol::net::unix::{UnixListener, UnixStream};

use crate::sessions::SessionRegistry;

/// The longest hello line accepted, in bytes.
pub const MAX_HELLO_BYTES: usize = 4 * 1024;

/// The longest message line accepted after the handshake, in bytes; a longer one closes the
/// connection.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// The reason given to a client that closes its end before finishing the hello line.
pub const DISCONNECTED_DURING_HANDSHAKE: &str = "disconnected during handshake";

/// The reason given to a client that sends no complete hello line within the handshake timeout.
pub const HANDSHAKE_TIMED_OUT: &str = "handshake timed out";

/// How long a client has to send its hello line by default. Only a guard against hung clients.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many events the event channel holds before later ones are dropped.
pub const EVENT_CAPACITY: usize = 1024;

/// How long the accept loop waits after running out of descriptors, buffers or memory.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);

/// The server's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerConfig {
    /// A peer passes the credential check when its uid is this one.
    pub own_uid: u32,
    /// How long a client has to send its hello line before it is refused.
    pub handshake_timeout: Duration,
}

impl ServerConfig {
    /// The default settings for a server run by `own_uid`.
    pub fn new(own_uid: u32) -> Self {
        Self {
            own_uid,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
        }
    }
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Runs futures and timers in the background: gpui's background executor in the app, anything in
/// tests.
pub trait Spawner: Send + Sync + 'static {
    fn spawn_detached(&self, future: BoxFuture<()>);

    /// A future that finishes after `duration`.
    fn timer(&self, duration: Duration) -> BoxFuture<()>;
}

impl Spawner for gpui::BackgroundExecutor {
    fn spawn_detached(&self, future: BoxFuture<()>) {
        self.spawn(future).detach();
    }

    fn timer(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(gpui::BackgroundExecutor::timer(self, duration))
    }
}

/// Finds the uid of the process on the other end of a connected socket.
pub trait PeerCheck: Send + Sync + 'static {
    fn peer_uid(&self, socket: BorrowedFd<'_>) -> io::Result<u32>;
}

/// The kernel's answer: `SO_PEERCRED` on Linux, `getpeereid` elsewhere.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPeerCheck;

impl PeerCheck for SystemPeerCheck {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn peer_uid(&self, socket: BorrowedFd<'_>) -> io::Result<u32> {
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the descriptor is borrowed for the call, and `credentials` and `length` are valid
        // for writes of the sizes given.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut credentials).cast(),
                &raw mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(credentials.uid)
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn peer_uid(&self, socket: BorrowedFd<'_>) -> io::Result<u32> {
        let mut uid = 0;
        let mut gid = 0;
        // SAFETY: the descriptor is borrowed for the call, and `uid` and `gid` are valid for
        // writes.
        let result = unsafe { libc::getpeereid(socket.as_raw_fd(), &raw mut uid, &raw mut gid) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

/// The effective uid of this process.
pub fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Numbers the accepted connections of one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u64);

/// Who is on an accepted connection.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionContext {
    pub connection: ConnectionId,
    pub identity: SessionIdentity,
    /// Whether the client announced it resumes an earlier connection.
    pub resume: bool,
}

/// Answers the message lines of accepted connections. Lines of one connection are handed over one
/// at a time, in order; the reply lines (without newlines) are written back before the next.
pub trait LineHandler: Send + Sync + 'static {
    fn handle_line(&self, context: &ConnectionContext, line: String) -> BoxFuture<Vec<String>>;
}

/// What is known of a refused peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub uid: Option<u32>,
}

/// What happened on the socket, for logging and counting.
#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionEvent {
    Accepted {
        connection: ConnectionId,
        identity: SessionIdentity,
        resume: bool,
    },
    Refused {
        reason: String,
        peer: PeerInfo,
    },
    Closed {
        connection: ConnectionId,
    },
}

struct Inner {
    registry: SessionRegistry,
    handler: Arc<dyn LineHandler>,
    spawner: Arc<dyn Spawner>,
    peer_check: Arc<dyn PeerCheck>,
    config: ServerConfig,
    events: Sender<ConnectionEvent>,
    active: AtomicUsize,
    next_connection: AtomicU64,
}

/// The MCP socket server. Clones share the same state.
#[derive(Clone)]
pub struct McpServer {
    inner: Arc<Inner>,
}

impl fmt::Debug for McpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServer")
            .field("registry", &self.inner.registry)
            .field("config", &self.inner.config)
            .field("connections", &self.connection_count())
            .finish()
    }
}

enum Line {
    Complete(Vec<u8>),
    Eof,
    TooLong,
}

/// Reads one line of at most `limit` bytes (without its newline). Bytes before an end of file with
/// no newline are dropped.
async fn read_line(reader: &mut (impl AsyncBufRead + Unpin), limit: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(Line::Eof);
        }
        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            if line.len() + newline > limit {
                return Ok(Line::TooLong);
            }
            line.extend_from_slice(&available[..newline]);
            reader.consume(newline + 1);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Line::Complete(line));
        }
        let length = available.len();
        if line.len() + length > limit {
            return Ok(Line::TooLong);
        }
        line.extend_from_slice(available);
        reader.consume(length);
    }
}

async fn write_line(writer: &mut UnixStream, line: &str) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

fn reply_line(reply: &HelloReply) -> String {
    serde_json::to_string(reply).unwrap_or_else(|_| r#"{"ok":false}"#.to_string())
}

/// Whether an accept error means the process ran out of something, rather than that the socket
/// is broken.
fn is_resource_exhaustion(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)
    )
}

/// One accepted connection in the count. Dropping it, however the connection ends (closed,
/// panicking handler, cancelled task), takes it out of the count and sends its `Closed` event.
struct OpenConnection<'a> {
    server: &'a McpServer,
    connection: ConnectionId,
}

impl Drop for OpenConnection<'_> {
    fn drop(&mut self) {
        self.server.inner.active.fetch_sub(1, Ordering::SeqCst);
        self.server.emit(ConnectionEvent::Closed {
            connection: self.connection,
        });
    }
}

impl McpServer {
    /// A server answering hellos from `registry` and handing lines to `handler`. Connections run
    /// on `spawner`; a peer passes when `peer_check` reports `config.own_uid`. Returns the event
    /// stream, which drops events while it holds [`EVENT_CAPACITY`] undelivered ones.
    pub fn new(
        registry: SessionRegistry,
        handler: Arc<dyn LineHandler>,
        spawner: Arc<dyn Spawner>,
        peer_check: Arc<dyn PeerCheck>,
        config: ServerConfig,
    ) -> (Self, Receiver<ConnectionEvent>) {
        let (events, receiver) = smol::channel::bounded(EVENT_CAPACITY);
        let server = Self {
            inner: Arc::new(Inner {
                registry,
                handler,
                spawner,
                peer_check,
                config,
                events,
                active: AtomicUsize::new(0),
                next_connection: AtomicU64::new(0),
            }),
        };
        (server, receiver)
    }

    /// The number of accepted connections that are still open. One token on two connections
    /// counts twice.
    pub fn connection_count(&self) -> usize {
        self.inner.active.load(Ordering::SeqCst)
    }

    /// Starts accepting on `listener` (from `bongos_mcp_model::bind_socket`) in the background.
    pub fn start(&self, listener: std::os::unix::net::UnixListener) -> io::Result<()> {
        listener.set_nonblocking(true)?;
        let listener = UnixListener::try_from(listener)?;
        let server = self.clone();
        self.inner.spawner.spawn_detached(Box::pin(async move {
            if let Err(error) = server.accept_loop(listener).await {
                log::error!("MCP server stopped accepting connections: {error}");
            }
        }));
        Ok(())
    }

    async fn accept_loop(&self, listener: UnixListener) -> io::Result<()> {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let server = self.clone();
                    self.inner.spawner.spawn_detached(Box::pin(async move {
                        server.serve_connection(stream).await
                    }));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) if is_resource_exhaustion(&error) => {
                    // Out of descriptors, buffers or memory: the socket still works, so wait for
                    // open connections to close and try again.
                    log::warn!("MCP server could not accept a connection: {error}");
                    self.inner.spawner.timer(ACCEPT_BACKOFF).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Sends `event` unless the channel is full, in which case it is dropped.
    fn emit(&self, event: ConnectionEvent) {
        self.inner.events.try_send(event).ok();
    }

    fn refuse(&self, reason: &str, peer: PeerInfo) {
        self.emit(ConnectionEvent::Refused {
            reason: reason.to_string(),
            peer,
        });
    }

    /// Checks a hello line. Every reason is a fixed string, never derived from the input.
    fn check_hello(&self, line: &[u8]) -> Result<(SessionIdentity, bool, String), &'static str> {
        let Ok(Value::Object(hello)) = serde_json::from_slice::<Value>(line) else {
            return Err("malformed hello");
        };
        if hello.get("bongos_mcp").and_then(Value::as_u64) != Some(u64::from(PROTOCOL_VERSION)) {
            return Err("unsupported protocol version");
        }
        let token = match hello.get("token") {
            Some(Value::String(token)) if !token.is_empty() => token,
            _ => return Err("missing token"),
        };
        let resume = match hello.get("resume") {
            None => false,
            Some(Value::Bool(resume)) => *resume,
            Some(_) => return Err("malformed hello"),
        };
        let identity = self.inner.registry.lookup(token).ok_or("unknown token")?;
        Ok((identity, resume, token.clone()))
    }

    /// Runs one connection: the peer check and handshake, then its message lines until either end
    /// closes.
    pub async fn serve_connection(&self, stream: UnixStream) {
        let peer_uid = self.inner.peer_check.peer_uid(stream.as_fd());
        let peer = PeerInfo {
            uid: peer_uid.as_ref().ok().copied(),
        };
        let mut writer = stream.clone();
        let mut reader = BufReader::new(stream);
        let outcome = match peer_uid {
            Err(_) => Err("peer credentials unavailable"),
            Ok(uid) if uid != self.inner.config.own_uid => Err("peer uid mismatch"),
            Ok(_) => {
                let timer = self
                    .inner
                    .spawner
                    .timer(self.inner.config.handshake_timeout);
                let hello = smol::future::or(
                    async { Some(read_line(&mut reader, MAX_HELLO_BYTES).await) },
                    async {
                        timer.await;
                        None
                    },
                )
                .await;
                match hello {
                    None => Err(HANDSHAKE_TIMED_OUT),
                    Some(Ok(Line::Complete(line))) => self.check_hello(&line),
                    Some(Ok(Line::TooLong)) => Err("hello too long"),
                    Some(Ok(Line::Eof) | Err(_)) => {
                        self.refuse(DISCONNECTED_DURING_HANDSHAKE, peer);
                        return;
                    }
                }
            }
        };
        let (identity, resume, token) = match outcome {
            Ok(accepted) => accepted,
            Err(reason) => {
                write_line(&mut writer, &reply_line(&HelloReply::refused(reason)))
                    .await
                    .ok();
                self.refuse(reason, peer);
                return;
            }
        };
        // The connection is numbered, counted and announced before the client hears it was
        // accepted, so a client that has read `{"ok":true}` sees all three.
        let connection = ConnectionId(self.inner.next_connection.fetch_add(1, Ordering::SeqCst));
        self.inner.active.fetch_add(1, Ordering::SeqCst);
        self.emit(ConnectionEvent::Accepted {
            connection,
            identity: identity.clone(),
            resume,
        });
        let _open = OpenConnection {
            server: self,
            connection,
        };
        if write_line(&mut writer, &reply_line(&HelloReply::accepted()))
            .await
            .is_err()
        {
            return;
        }
        let context = ConnectionContext {
            connection,
            identity,
            resume,
        };
        self.serve_lines(&context, &token, &mut reader, &mut writer)
            .await;
    }

    /// Whether `token` still names the session the connection was accepted for. A session that
    /// ended (its registration dropped) takes its connections' rights with it.
    fn still_registered(&self, context: &ConnectionContext, token: &str) -> bool {
        self.inner.registry.lookup(token).as_ref() == Some(&context.identity)
    }

    async fn serve_lines(
        &self,
        context: &ConnectionContext,
        token: &str,
        reader: &mut BufReader<UnixStream>,
        writer: &mut UnixStream,
    ) {
        while let Ok(Line::Complete(line)) = read_line(reader, MAX_MESSAGE_BYTES).await {
            let line = String::from_utf8_lossy(&line).into_owned();
            if line.trim().is_empty() {
                continue;
            }
            // The token is checked again on every message, not only at the handshake, so a
            // client that outlives its session cannot keep calling tools.
            if !self.still_registered(context, token) {
                return;
            }
            for reply in self.inner.handler.handle_line(context, line).await {
                if write_line(writer, &reply).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{Registration, SessionToken};
    use bongos_mcp_model::SessionKind;
    use smol::io::AsyncReadExt as _;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct SmolSpawner;

    impl Spawner for SmolSpawner {
        fn spawn_detached(&self, future: BoxFuture<()>) {
            smol::spawn(future).detach();
        }

        // Only the handshake timeout test lets a timer fire; it waits on nothing else.
        #[allow(clippy::disallowed_methods)]
        fn timer(&self, duration: Duration) -> BoxFuture<()> {
            Box::pin(async move {
                smol::Timer::after(duration).await;
            })
        }
    }

    struct FixedPeer(u32);

    impl PeerCheck for FixedPeer {
        fn peer_uid(&self, _socket: BorrowedFd<'_>) -> io::Result<u32> {
            Ok(self.0)
        }
    }

    /// Answers `<session id> <connection> <line>` and records each line with its context.
    /// A line `wait` is answered only after a line `release` arrives on any connection.
    struct Recorder {
        seen: Mutex<Vec<(ConnectionContext, String)>>,
        gate: (Sender<()>, Receiver<()>),
    }

    impl Recorder {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                gate: smol::channel::unbounded(),
            })
        }

        fn seen(&self) -> Vec<(ConnectionContext, String)> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl LineHandler for Recorder {
        fn handle_line(&self, context: &ConnectionContext, line: String) -> BoxFuture<Vec<String>> {
            self.seen
                .lock()
                .unwrap()
                .push((context.clone(), line.clone()));
            let reply = format!("{} {} {line}", context.identity.id, context.connection.0);
            let (release, wait) = self.gate.clone();
            Box::pin(async move {
                match line.as_str() {
                    "wait" => {
                        wait.recv().await.ok();
                    }
                    "release" => {
                        release.send(()).await.ok();
                    }
                    "panic" => panic!("handler panicked on purpose"),
                    _ => {}
                }
                vec![reply]
            })
        }
    }

    struct Harness {
        server: McpServer,
        events: Receiver<ConnectionEvent>,
        registry: SessionRegistry,
        handler: Arc<Recorder>,
    }

    fn harness_with_peer(peer: Arc<dyn PeerCheck>) -> Harness {
        harness_with(peer, ServerConfig::new(current_uid()))
    }

    fn harness_with(peer: Arc<dyn PeerCheck>, config: ServerConfig) -> Harness {
        let registry = SessionRegistry::new();
        let handler = Recorder::new();
        let (server, events) = McpServer::new(
            registry.clone(),
            handler.clone(),
            Arc::new(SmolSpawner),
            peer,
            config,
        );
        Harness {
            server,
            events,
            registry,
            handler,
        }
    }

    fn harness() -> Harness {
        harness_with_peer(Arc::new(FixedPeer(current_uid())))
    }

    fn identity(id: &str) -> SessionIdentity {
        SessionIdentity {
            id: id.to_string(),
            kind: SessionKind::Chat {
                chat_id: format!("chat-{id}"),
            },
            project: None,
            task: None,
            label: format!("session {id}"),
        }
    }

    fn hello(token: &str, resume: bool) -> String {
        format!(r#"{{"bongos_mcp":1,"token":"{token}","resume":{resume}}}"#)
    }

    struct Client {
        reader: BufReader<UnixStream>,
        writer: UnixStream,
    }

    impl Client {
        fn new(stream: UnixStream) -> Self {
            Self {
                writer: stream.clone(),
                reader: BufReader::new(stream),
            }
        }

        async fn send(&mut self, line: &str) {
            write_line(&mut self.writer, line).await.unwrap();
        }

        /// The next line, or `None` at the end of the stream.
        async fn receive(&mut self) -> Option<String> {
            let mut line = String::new();
            let read = self.reader.read_line(&mut line).await.unwrap();
            (read > 0).then(|| line.trim_end_matches('\n').to_string())
        }

        async fn assert_closed(&mut self) {
            let mut rest = Vec::new();
            self.reader.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty(), "{:?}", String::from_utf8_lossy(&rest));
        }
    }

    /// Runs one connection over a socket pair with `client`, and returns every event it produced.
    fn over_pair<F: Future<Output = ()>>(
        harness: &Harness,
        client: impl FnOnce(Client) -> F,
    ) -> Vec<ConnectionEvent> {
        let (server_end, client_end) = UnixStream::pair().unwrap();
        smol::block_on(smol::future::zip(
            harness.server.serve_connection(server_end),
            client(Client::new(client_end)),
        ));
        let mut events = Vec::new();
        while let Ok(event) = harness.events.try_recv() {
            events.push(event);
        }
        events
    }

    fn refused(reason: &str) -> ConnectionEvent {
        ConnectionEvent::Refused {
            reason: reason.to_string(),
            peer: PeerInfo {
                uid: Some(current_uid()),
            },
        }
    }

    /// Sends `line` as the hello and expects a refusal for `reason` and a closed connection.
    fn assert_refused(harness: &Harness, line: &str, reason: &str) {
        let events = over_pair(harness, |mut client| async move {
            client.send(line).await;
            let reply = client.receive().await.unwrap();
            assert_eq!(reply, format!(r#"{{"ok":false,"error":"{reason}"}}"#));
            client.assert_closed().await;
        });
        assert_eq!(events, vec![refused(reason)], "{line}");
        assert_eq!(harness.server.connection_count(), 0);
        assert!(harness.handler.seen().is_empty());
    }

    fn register(harness: &Harness, id: &str) -> (Registration, String) {
        let registration = harness.registry.register(identity(id));
        let token = registration.token().expose_secret().to_string();
        (registration, token)
    }

    #[test]
    fn handshake_empty_registry_refuses_unknown_token() {
        let harness = harness();
        let token = SessionToken::generate().expose_secret().to_string();
        assert_refused(&harness, &hello(&token, false), "unknown token");
        assert_refused(&harness, &hello(&token, true), "unknown token");
    }

    #[test]
    fn handshake_missing_token_is_refused() {
        let harness = harness();
        let _registration = register(&harness, "a");
        for line in [
            r#"{"bongos_mcp":1}"#,
            r#"{"bongos_mcp":1,"token":""}"#,
            r#"{"bongos_mcp":1,"token":null,"resume":false}"#,
            r#"{"bongos_mcp":1,"token":7}"#,
        ] {
            assert_refused(&harness, line, "missing token");
        }
    }

    #[test]
    fn handshake_malformed_line_is_refused() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        for line in ["", "not json", "[1,2]", r#"{"bongos_mcp":1,"token":"#] {
            assert_refused(&harness, line, "malformed hello");
        }
        assert_refused(
            &harness,
            &format!(r#"{{"bongos_mcp":1,"token":"{token}","resume":"yes"}}"#),
            "malformed hello",
        );
        for line in [
            format!(r#"{{"token":"{token}"}}"#),
            format!(r#"{{"bongos_mcp":2,"token":"{token}"}}"#),
            format!(r#"{{"bongos_mcp":"1","token":"{token}"}}"#),
        ] {
            assert_refused(&harness, &line, "unsupported protocol version");
        }
        let long = format!(
            r#"{{"bongos_mcp":1,"token":"{}"}}"#,
            "a".repeat(MAX_HELLO_BYTES)
        );
        assert_refused(&harness, &long, "hello too long");
    }

    #[test]
    fn handshake_wrong_token_is_refused_and_events_never_hold_it() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        let mut wrong = token.clone().into_bytes();
        wrong[0] = if wrong[0] == b'0' { b'1' } else { b'0' };
        let wrong = String::from_utf8(wrong).unwrap();
        let events = over_pair(&harness, |mut client| {
            let wrong = wrong.clone();
            async move {
                client.send(&hello(&wrong, false)).await;
                let reply = client.receive().await.unwrap();
                assert!(!reply.contains(&wrong), "{reply}");
                assert_eq!(reply, r#"{"ok":false,"error":"unknown token"}"#);
                client.assert_closed().await;
            }
        });
        assert_eq!(events, vec![refused("unknown token")]);
        for event in &events {
            let debug = format!("{event:?}");
            assert!(
                !debug.contains(&wrong) && !debug.contains(&token),
                "{debug}"
            );
        }
        assert!(!format!("{:?}", harness.server).contains(&token));
        assert_eq!(harness.server.connection_count(), 0);
    }

    #[test]
    fn handshake_wrong_peer_uid_is_refused() {
        let other = current_uid().wrapping_add(1);
        let harness = harness_with_peer(Arc::new(FixedPeer(other)));
        let (_registration, token) = register(&harness, "a");
        let events = over_pair(&harness, |mut client| async move {
            // The hello is never read: the refusal comes first.
            let reply = client.receive().await.unwrap();
            assert_eq!(reply, r#"{"ok":false,"error":"peer uid mismatch"}"#);
            client.assert_closed().await;
        });
        assert!(harness.registry.lookup(&token).is_some());
        assert_eq!(
            events,
            vec![ConnectionEvent::Refused {
                reason: "peer uid mismatch".to_string(),
                peer: PeerInfo { uid: Some(other) },
            }]
        );
        assert_eq!(harness.server.connection_count(), 0);
        assert!(harness.handler.seen().is_empty());
    }

    #[test]
    fn handshake_disconnect_mid_handshake_leaves_no_entry_and_no_count() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        let partial = hello(&token, false)[..20].to_string();
        let events = over_pair(&harness, |client| async move {
            let Client { reader, mut writer } = client;
            writer.write_all(partial.as_bytes()).await.unwrap();
            writer.flush().await.unwrap();
            drop(reader);
            drop(writer);
        });
        assert_eq!(events, vec![refused(DISCONNECTED_DURING_HANDSHAKE)]);
        assert_eq!(harness.server.connection_count(), 0);
        assert_eq!(harness.registry.len(), 1);
        assert!(harness.handler.seen().is_empty());
        // Closing before sending anything is the same.
        let events = over_pair(&harness, |client| async move { drop(client) });
        assert_eq!(events, vec![refused(DISCONNECTED_DURING_HANDSHAKE)]);
        assert_eq!(harness.server.connection_count(), 0);
    }

    #[test]
    fn handshake_accepted_lines_reach_the_handler_in_order() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        let events = over_pair(&harness, |mut client| async move {
            client.send(&hello(&token, true)).await;
            assert_eq!(client.receive().await.unwrap(), r#"{"ok":true}"#);
            // Pipelined lines are answered in order; blank lines are skipped.
            let batch = "{\"id\":1}\n\n{\"id\":2}\r\n{\"id\":3}\n";
            client.writer.write_all(batch.as_bytes()).await.unwrap();
            for id in 1..=3 {
                let expected = format!("a 0 {{\"id\":{id}}}");
                assert_eq!(client.receive().await.unwrap(), expected);
            }
        });
        let context = ConnectionContext {
            connection: ConnectionId(0),
            identity: identity("a"),
            resume: true,
        };
        assert_eq!(
            events,
            vec![
                ConnectionEvent::Accepted {
                    connection: ConnectionId(0),
                    identity: identity("a"),
                    resume: true,
                },
                ConnectionEvent::Closed {
                    connection: ConnectionId(0)
                },
            ]
        );
        let lines: Vec<String> = (1..=3).map(|id| format!("{{\"id\":{id}}}")).collect();
        assert_eq!(
            harness.handler.seen(),
            lines
                .into_iter()
                .map(|line| (context.clone(), line))
                .collect::<Vec<_>>()
        );
        assert_eq!(harness.server.connection_count(), 0);
    }

    #[test]
    fn handshake_silent_client_is_refused_after_the_timeout() {
        let harness = harness_with(
            Arc::new(FixedPeer(current_uid())),
            ServerConfig {
                own_uid: current_uid(),
                handshake_timeout: Duration::from_millis(1),
            },
        );
        let _registration = register(&harness, "a");
        // The client sends nothing and waits for the refusal, so only the timer can end this.
        let events = over_pair(&harness, |mut client| async move {
            let reply = client.receive().await.unwrap();
            assert_eq!(
                reply,
                format!(r#"{{"ok":false,"error":"{HANDSHAKE_TIMED_OUT}"}}"#)
            );
            client.assert_closed().await;
        });
        assert_eq!(events, vec![refused(HANDSHAKE_TIMED_OUT)]);
        assert_eq!(harness.server.connection_count(), 0);
    }

    fn accepted_then_closed(id: &str) -> Vec<ConnectionEvent> {
        vec![
            ConnectionEvent::Accepted {
                connection: ConnectionId(0),
                identity: identity(id),
                resume: false,
            },
            ConnectionEvent::Closed {
                connection: ConnectionId(0),
            },
        ]
    }

    #[test]
    fn handler_panic_still_closes_the_connection() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        let (server_end, client_end) = UnixStream::pair().unwrap();
        let mut client = Client::new(client_end);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            smol::block_on(smol::future::zip(
                harness.server.serve_connection(server_end),
                async {
                    client.send(&hello(&token, false)).await;
                    assert_eq!(client.receive().await.unwrap(), r#"{"ok":true}"#);
                    assert_eq!(harness.server.connection_count(), 1);
                    client.send("panic").await;
                    // Never answered: the handler's panic ends both futures.
                    client.receive().await;
                },
            ))
        }));
        assert!(outcome.is_err());
        let mut events = Vec::new();
        while let Ok(event) = harness.events.try_recv() {
            events.push(event);
        }
        assert_eq!(events, accepted_then_closed("a"));
        assert_eq!(harness.server.connection_count(), 0);
    }

    #[test]
    fn cancelled_connection_is_closed() {
        let harness = harness();
        let (_registration, token) = register(&harness, "a");
        // `or` finishes with the client and drops the still-running connection future.
        let events = over_pair_until_client_done(&harness, |mut client| async move {
            client.send(&hello(&token, false)).await;
            assert_eq!(client.receive().await.unwrap(), r#"{"ok":true}"#);
            client
        });
        assert_eq!(events, accepted_then_closed("a"));
        assert_eq!(harness.server.connection_count(), 0);
    }

    /// Runs one connection over a socket pair until `client` finishes, then drops the connection
    /// future, and returns every event it produced.
    fn over_pair_until_client_done<F: Future<Output = Client>>(
        harness: &Harness,
        client: impl FnOnce(Client) -> F,
    ) -> Vec<ConnectionEvent> {
        let (server_end, client_end) = UnixStream::pair().unwrap();
        let client = client(Client::new(client_end));
        let _client = smol::block_on(smol::future::or(
            async {
                harness.server.serve_connection(server_end).await;
                panic!("the connection ended before the client");
            },
            client,
        ));
        assert_eq!(harness.server.connection_count(), 0);
        let mut events = Vec::new();
        while let Ok(event) = harness.events.try_recv() {
            events.push(event);
        }
        events
    }

    /// A short temporary directory (socket paths must stay under 100 bytes), removed when dropped.
    fn temp_dir() -> (tempfile::TempDir, PathBuf) {
        let system = std::env::temp_dir();
        let root = if system.as_os_str().len() <= 32 {
            system
        } else {
            PathBuf::from("/tmp")
        };
        let temp = tempfile::Builder::new()
            .prefix("bml")
            .tempdir_in(root)
            .unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        assert!(base.as_os_str().len() <= 40, "{base:?} is too long");
        (temp, base)
    }

    /// A server with the real peer check, listening on a fresh socket.
    fn listening() -> (Harness, tempfile::TempDir, PathBuf) {
        let harness = harness_with_peer(Arc::new(SystemPeerCheck));
        let (temp, base) = temp_dir();
        let inputs = bongos_mcp_model::SocketDirInputs {
            xdg_runtime_dir: None,
            data_dir: base.join("data"),
            custom_data_dir: true,
            uid: current_uid(),
            pid: std::process::id(),
            host: false,
        };
        let (path, listener) = bongos_mcp_model::bind_socket(&inputs).unwrap();
        harness.server.start(listener).unwrap();
        (harness, temp, path)
    }

    async fn connect(path: &PathBuf, token: &str) -> Client {
        let mut client = Client::new(UnixStream::connect(path).await.unwrap());
        client.send(&hello(token, false)).await;
        assert_eq!(client.receive().await.unwrap(), r#"{"ok":true}"#);
        client
    }

    async fn next_event(harness: &Harness) -> ConnectionEvent {
        harness.events.recv().await.unwrap()
    }

    #[test]
    fn listener_serves_two_tokens_concurrently() {
        let (harness, _temp, path) = listening();
        let (_a, token_a) = register(&harness, "a");
        let (_b, token_b) = register(&harness, "b");
        smol::block_on(async {
            let mut first = connect(&path, &token_a).await;
            let mut second = connect(&path, &token_b).await;
            // The first connection's request waits until the second one's request releases it,
            // so this only finishes when the two are served at the same time.
            first.send("wait").await;
            second.send("release").await;
            assert_eq!(second.receive().await.unwrap(), "b 1 release");
            assert_eq!(first.receive().await.unwrap(), "a 0 wait");
            let mut accepted = Vec::new();
            for _ in 0..2 {
                match next_event(&harness).await {
                    ConnectionEvent::Accepted { identity, .. } => accepted.push(identity.id),
                    event => panic!("unexpected {event:?}"),
                }
            }
            assert_eq!(accepted, vec!["a", "b"]);
            assert_eq!(harness.server.connection_count(), 2);
        });
    }

    #[test]
    fn listener_same_token_on_two_connections_counts_twice() {
        let (harness, _temp, path) = listening();
        let (_registration, token) = register(&harness, "a");
        smol::block_on(async {
            let mut first = connect(&path, &token).await;
            let mut second = connect(&path, &token).await;
            for connection in [ConnectionId(0), ConnectionId(1)] {
                assert_eq!(
                    next_event(&harness).await,
                    ConnectionEvent::Accepted {
                        connection,
                        identity: identity("a"),
                        resume: false,
                    }
                );
            }
            assert_eq!(harness.server.connection_count(), 2);
            first.send("ping").await;
            second.send("ping").await;
            assert_eq!(first.receive().await.unwrap(), "a 0 ping");
            assert_eq!(second.receive().await.unwrap(), "a 1 ping");
            drop(first);
            assert_eq!(
                next_event(&harness).await,
                ConnectionEvent::Closed {
                    connection: ConnectionId(0)
                }
            );
            assert_eq!(harness.server.connection_count(), 1);
            drop(second);
            assert_eq!(
                next_event(&harness).await,
                ConnectionEvent::Closed {
                    connection: ConnectionId(1)
                }
            );
            assert_eq!(harness.server.connection_count(), 0);
        });
    }
}
