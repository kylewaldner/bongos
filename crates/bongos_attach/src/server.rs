//! The attach server: a private Unix socket through which one agent drives this app.
//!
//! [`AttachServer`] (a global entity) binds `<dir>/attach-<pid>.sock` in the MCP socket directory,
//! mints a fresh token at every start and writes it to `<dir>/attach-<pid>.token` (mode 0600,
//! created exclusively, then synced) for the bridge to read. The token is the only identity in the
//! server's own [`SessionRegistry`], so the MCP server's tokens are unknown here and this one is
//! unknown there. The MCP server's listener does the peer uid check, the accept loop and the hello
//! line; each accepted line goes through the dispatcher over [`ATTACH_CATALOG`].
//!
//! Tool calls are served by one foreground task reading a channel the connection tasks feed: one
//! request at a time, in arrival order. Each tool name has a handler slot; a tool without a handler
//! answers that it is not available yet. Every call and every refused connection is recorded,
//! redacted, in a memory-only [`McpLog`].
//!
//! Detaching (and quitting) stops the listener, closes every connection, drops the registration
//! and unlinks the socket and the token. A crash leaves both files; the next start sweeps the files
//! of dead processes. When the socket or the token cannot be written, nothing is left behind and the
//! app runs without attach.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_attach_model::{ATTACH_CATALOG, ATTACH_TOOLS, attach_token_name, redact_for_log};
use bongos_mcp::listener::{BoxFuture, ServerConfig, current_uid};
use bongos_mcp::tools::log_session;
use bongos_mcp::{
    ConnectionContext, ConnectionEvent, ConnectionId, LineHandler, McpLog, McpLogEvent, McpServer,
    PeerCheck, Registration, SessionRegistry, SessionToken, Spawner, SystemPeerCheck,
    refused_entry,
};
use bongos_mcp_model::{
    Clock, Dispatch, DispatchFlags, LogEntry, LogFlags, SessionIdentity, SessionKind,
    SocketDirInputs, SocketKind, SystemClock, ToolSpec, bind_socket_as, dispatch_in, pid_alive,
    tool_content_reply, tool_error_reply,
};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Subscription, Task,
};
use parking_lot::Mutex;
use serde_json::Value;
use smol::channel::{Receiver, Sender};

/// The label of the one attach identity, in the log.
pub const ATTACH_LABEL: &str = "attach agent";

/// The answer to a call cut off by a detach.
pub const DETACHED: &str = "the app detached its agents";

/// What a tool handler answers: MCP content items, or the text of a tool error.
pub type ToolOutcome = Result<Vec<Value>, String>;

/// Answers one tool's calls on the foreground, given the call's validated arguments.
pub type ToolHandler = Rc<dyn Fn(Value, &mut App) -> Task<ToolOutcome>>;

/// The answer of a tool that has no handler yet.
pub fn not_available(tool: &str) -> String {
    format!("{tool} is not available yet")
}

/// Everything the server is built from.
pub struct AttachOptions {
    /// Where the socket and the token go, and the pid they are named after.
    pub socket: SocketDirInputs,
    pub peer_check: Arc<dyn PeerCheck>,
    pub server: ServerConfig,
    pub clock: Arc<dyn Clock + Send + Sync>,
}

impl AttachOptions {
    /// The options of this process: its data directory, environment, uid and pid.
    pub fn from_env() -> Self {
        Self {
            socket: SocketDirInputs::from_env(
                paths::data_dir().clone(),
                paths::has_custom_data_dir(),
            ),
            peer_check: Arc::new(SystemPeerCheck),
            server: ServerConfig::new(current_uid()),
            clock: Arc::new(SystemClock),
        }
    }
}

/// Where the server stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachState {
    /// Not started yet.
    Idle,
    /// Listening on this socket.
    Listening { socket: PathBuf },
    /// The socket or the token could not be written; nothing listens.
    Failed { reason: String },
    /// Detached: nothing listens until the app is started again.
    Detached,
}

/// Sent when the state or the number of connections changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEvent {
    State(AttachState),
    Connections(usize),
}

/// The one identity of the attach socket.
fn attach_identity() -> SessionIdentity {
    SessionIdentity {
        id: "attach".to_string(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: ATTACH_LABEL.to_string(),
    }
}

/// The pid in a token file name `attach-<pid>.token`, or `None` for any other name.
fn token_pid(name: &str) -> Option<i32> {
    let digits = name.strip_prefix("attach-")?.strip_suffix(".token")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i32>().ok().filter(|pid| *pid > 0)
}

/// Removes every `attach-<pid>.token` in `dir` whose process is gone, and the one named after
/// `own_pid` (left by a crash of an earlier process with this pid), the same rule the socket sweep
/// follows. Returns the removed paths.
pub fn sweep_stale_tokens(dir: &Path, own_pid: u32, alive: &dyn Fn(i32) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(token_pid) else {
            continue;
        };
        if u32::try_from(pid).is_ok_and(|pid| pid == own_pid) || !alive(pid) {
            let path = entry.path();
            if fs::remove_file(&path).is_ok() {
                removed.push(path);
            }
        }
    }
    removed
}

/// Writes the token to a new file at `path` (mode 0600, created exclusively), then syncs it. On a
/// failure no file is left.
fn write_token(path: &Path, secret: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let written = file
        .write_all(secret.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o600)))
        .and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        fs::remove_file(path).ok();
    }
    written
}

fn remove_quietly(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        log::warn!("attach: cannot remove {}: {error}", path.display());
    }
}

/// Unlinks the token, then the socket: a crash between the two leaves a socket no bridge can use,
/// never a token for a socket that is gone. A file that is already gone is not an error.
pub(crate) fn unlink_files(socket: &Path, token_file: &Path, remove: &mut dyn FnMut(&Path)) {
    remove(token_file);
    remove(socket);
}

/// Runs the listener's futures on the background executor until the server stops: dropping the
/// sender of `stopped` ends the accept loop (closing the listener) and every connection.
struct StoppableSpawner {
    executor: gpui::BackgroundExecutor,
    stopped: Receiver<()>,
}

impl Spawner for StoppableSpawner {
    fn spawn_detached(&self, future: BoxFuture<()>) {
        let stopped = self.stopped.clone();
        self.executor
            .spawn(async move {
                smol::future::or(future, async move {
                    stopped.recv().await.ok();
                })
                .await
            })
            .detach();
    }

    fn timer(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(self.executor.timer(duration))
    }
}

/// A tool call on its way to the foreground queue.
struct CallRequest {
    identity: SessionIdentity,
    id: Value,
    tool: &'static ToolSpec,
    input: Value,
    reply: Sender<String>,
}

/// Answers the lines of accepted connections: the dispatcher on the background, tool calls on
/// the foreground queue.
struct Lines {
    calls: Sender<CallRequest>,
    initialized: Mutex<HashSet<ConnectionId>>,
    /// Told of every call put on the queue, so a test knows a call is waiting.
    #[cfg(test)]
    queued: Option<Sender<()>>,
}

impl Lines {
    fn forget(&self, connection: ConnectionId) {
        self.initialized.lock().remove(&connection);
    }
}

impl LineHandler for Lines {
    fn handle_line(&self, context: &ConnectionContext, line: String) -> BoxFuture<Vec<String>> {
        let flags = DispatchFlags {
            initialized: context.resume || self.initialized.lock().contains(&context.connection),
            ..DispatchFlags::default()
        };
        let replies = match dispatch_in(&ATTACH_CATALOG, &line, &context.identity, &flags) {
            Dispatch::Reply(reply) => vec![reply],
            Dispatch::Initialized(reply) => {
                self.initialized.lock().insert(context.connection);
                vec![reply]
            }
            Dispatch::Ignore => Vec::new(),
            Dispatch::Call { id, tool, input } => {
                let (reply, answer) = smol::channel::bounded(1);
                let request = CallRequest {
                    identity: context.identity.clone(),
                    id: id.clone(),
                    tool,
                    input,
                    reply,
                };
                if self.calls.try_send(request).is_err() {
                    vec![tool_error_reply(&id, DETACHED)]
                } else {
                    #[cfg(test)]
                    if let Some(queued) = &self.queued {
                        queued.try_send(()).ok();
                    }
                    return Box::pin(async move {
                        match answer.recv().await {
                            Ok(line) => vec![line],
                            Err(_) => vec![tool_error_reply(&id, DETACHED)],
                        }
                    });
                }
            }
        };
        Box::pin(async move { replies })
    }
}

/// Serves the queued calls one at a time, in arrival order: each is answered (and logged) before
/// the next is taken.
async fn serve_calls(
    server: gpui::WeakEntity<AttachServer>,
    log: McpLog,
    requests: Receiver<CallRequest>,
    cx: &mut AsyncApp,
) {
    while let Ok(request) = requests.recv().await {
        let CallRequest {
            identity,
            id,
            tool,
            input,
            reply,
        } = request;
        let started = log.now_millis();
        let Ok(handler) = server.read_with(cx, |server, _| server.handlers.get(tool.name).cloned())
        else {
            break;
        };
        let outcome = match handler {
            Some(handler) => {
                let arguments = input.clone();
                cx.update(|cx| handler(arguments, cx)).await
            }
            None => Err(not_available(tool.name)),
        };
        let (line, result, error) = match outcome {
            Ok(content) => {
                let logged = redact_for_log(tool.name, &Value::Array(content.clone()));
                (tool_content_reply(&id, content), Some(logged), None)
            }
            Err(message) => (tool_error_reply(&id, &message), None, Some(message)),
        };
        log.record(LogEntry {
            seq: 0,
            at: 0,
            session: log_session(&identity),
            tool: Some(tool.name.to_string()),
            arguments: redact_for_log(tool.name, &input),
            result,
            error,
            duration_ms: log.millis_since(started),
            flags: LogFlags::default(),
        });
        reply.try_send(line).ok();
    }
}

/// A listening server; dropping it stops the listener and every connection.
struct Running {
    socket: PathBuf,
    token_file: PathBuf,
    server: McpServer,
    _registration: Registration,
    /// Dropped to stop every future of the listener (see [`StoppableSpawner`]).
    _stop: Sender<()>,
    _events: Task<()>,
    _calls: Task<()>,
}

/// The attach server: a global entity, present only in an app started with attach.
pub struct AttachServer {
    options: AttachOptions,
    registry: SessionRegistry,
    handlers: HashMap<&'static str, ToolHandler>,
    log: McpLog,
    log_events: Receiver<McpLogEvent>,
    state: AttachState,
    running: Option<Running>,
    #[cfg(test)]
    queued: Option<Sender<()>>,
    _quit: Subscription,
}

impl EventEmitter<AttachEvent> for AttachServer {}

struct GlobalAttachServer(Entity<AttachServer>);

impl Global for GlobalAttachServer {}

impl AttachServer {
    /// Builds the server, starts it and makes it the app's global.
    pub fn install(options: AttachOptions, cx: &mut App) -> Entity<Self> {
        let server = Self::create(options, cx);
        cx.set_global(GlobalAttachServer(server.clone()));
        server
    }

    /// Builds the server and starts it.
    pub fn create(options: AttachOptions, cx: &mut App) -> Entity<Self> {
        let server = cx.new(|cx| Self::new(options, cx));
        server.update(cx, |server, cx| server.start(cx));
        server
    }

    fn new(options: AttachOptions, cx: &mut Context<Self>) -> Self {
        let (log, log_events) = McpLog::memory_only(options.clock.clone());
        Self {
            options,
            registry: SessionRegistry::new(),
            handlers: HashMap::new(),
            log,
            log_events,
            state: AttachState::Idle,
            running: None,
            #[cfg(test)]
            queued: None,
            _quit: cx.on_app_quit(|server, cx| {
                server.detach(cx);
                async {}
            }),
        }
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalAttachServer>()
            .map(|global| global.0.clone())
    }

    pub fn state(&self) -> &AttachState {
        &self.state
    }

    /// The socket while the server listens.
    pub fn socket_path(&self) -> Option<&Path> {
        self.running
            .as_ref()
            .map(|running| running.socket.as_path())
    }

    /// The token file while the server listens.
    pub fn token_path(&self) -> Option<&Path> {
        self.running
            .as_ref()
            .map(|running| running.token_file.as_path())
    }

    /// The number of open agent connections (0 when not listening).
    pub fn connection_count(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |running| running.server.connection_count())
    }

    /// The attach log, kept in memory only.
    pub fn log(&self) -> &McpLog {
        &self.log
    }

    /// The attach log's events.
    pub fn log_events(&self) -> Receiver<McpLogEvent> {
        self.log_events.clone()
    }

    /// Makes `handler` answer the calls of `tool`, one of the attach tools, replacing any earlier
    /// handler. Calls already queued use whichever handler is registered when they are taken.
    /// The task of every tool but `attach_wait_settled` counts as running attach work (see
    /// [`crate::settle::track`]) until it ends.
    pub fn register_handler(
        &mut self,
        tool: &'static str,
        handler: impl Fn(Value, &mut App) -> Task<ToolOutcome> + 'static,
    ) {
        debug_assert!(ATTACH_TOOLS.contains(&tool), "{tool} is not an attach tool");
        let handler: ToolHandler = if tool == "attach_wait_settled" {
            Rc::new(handler)
        } else {
            Rc::new(move |input, cx| {
                let task = handler(input, cx);
                crate::settle::track(task, cx)
            })
        };
        self.handlers.insert(tool, handler);
    }

    /// Starts listening, unless already listening or detached. A failure leaves the state
    /// `Failed { reason }`, logs the reason and leaves no file behind.
    fn start(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() || self.state == AttachState::Detached {
            return;
        }
        match self.bind(cx) {
            Ok(running) => {
                let socket = running.socket.clone();
                self.running = Some(running);
                self.set_state(AttachState::Listening { socket }, cx);
            }
            Err(reason) => {
                log::error!("attach: the attach server did not start: {reason}");
                self.set_state(AttachState::Failed { reason }, cx);
            }
        }
    }

    /// Stops listening for good: closes every connection, drops the registration and unlinks the
    /// socket and the token. The app stays unattachable until it is started again.
    pub fn detach(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = self.running.take() {
            let (socket, token_file) = (running.socket.clone(), running.token_file.clone());
            drop(running);
            unlink_files(&socket, &token_file, &mut |path| remove_quietly(path));
        }
        self.set_state(AttachState::Detached, cx);
        self.connections_changed(cx);
    }

    fn set_state(&mut self, state: AttachState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state.clone();
            cx.emit(AttachEvent::State(state));
            cx.notify();
        }
    }

    fn connections_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(AttachEvent::Connections(self.connection_count()));
        cx.notify();
    }

    fn bind(&mut self, cx: &mut Context<Self>) -> Result<Running, String> {
        let pid = self.options.socket.pid;
        let (socket, listener) = bind_socket_as(&self.options.socket, SocketKind::Attach)?;
        let dir = socket.parent().map(Path::to_path_buf).unwrap_or_default();
        sweep_stale_tokens(&dir, pid, &pid_alive);
        let token = SessionToken::generate();
        let token_file = dir.join(attach_token_name(pid as i32));
        if let Err(error) = write_token(&token_file, token.expose_secret()) {
            drop(listener);
            remove_quietly(&socket);
            return Err(format!("cannot write {}: {error}", token_file.display()));
        }
        let registration = self.registry.register_with_token(token, attach_identity());

        let (stop, stopped) = smol::channel::bounded::<()>(1);
        let (calls, requests) = smol::channel::unbounded();
        let lines = Arc::new(Lines {
            calls,
            initialized: Mutex::new(HashSet::new()),
            #[cfg(test)]
            queued: self.queued.clone(),
        });
        let spawner = Arc::new(StoppableSpawner {
            executor: cx.background_executor().clone(),
            stopped,
        });
        let (server, events) = McpServer::new(
            self.registry.clone(),
            lines.clone(),
            spawner,
            self.options.peer_check.clone(),
            self.options.server,
        );
        if let Err(error) = server.start(listener) {
            remove_quietly(&socket);
            remove_quietly(&token_file);
            return Err(format!("cannot listen on {}: {error}", socket.display()));
        }
        let log = self.log.clone();
        let calls_task = cx.spawn(async move |server, cx| {
            serve_calls(server, log, requests, cx).await;
        });
        let log = self.log.clone();
        let events_task = cx.spawn(async move |server, cx| {
            while let Ok(event) = events.recv().await {
                match event {
                    ConnectionEvent::Refused { reason, peer } => {
                        log.record(refused_entry(&reason, &peer));
                    }
                    ConnectionEvent::Closed { connection } => lines.forget(connection),
                    ConnectionEvent::Accepted { .. } => {}
                }
                if server
                    .update(cx, |server, cx| server.connections_changed(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Running {
            socket,
            token_file,
            server,
            _registration: registration,
            _stop: stop,
            _events: events_task,
            _calls: calls_task,
        })
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
pub(crate) mod tests;
