//! The IDE MCP server's lifecycle (design D16): the [`McpService`] global entity starts the
//! socket server when `mcp.enabled` turns true, stops it when it turns false and on quit, and
//! restarts it on the same socket path. It owns the session registry, the call log and the tool
//! host, and fills the two launch seams: a chat launch (`bongos_chat_engine`) and a workflow node try
//! (`bongos_workflow`) each register a session and get a client configuration naming the socket
//! and the session's token. While the server is down the seams answer why, so chats launch without
//! it and nodes that declare the outcome channel fail up front.
//!
//! Connections are served on the background executor; each accepted line goes through the
//! dispatcher, and a tool call is sent to the foreground, where [`ToolHost::call`] runs it. Every
//! call, every call the dispatcher refuses and every refused connection is recorded in the
//! [`McpLog`].
//!
//! Registrations live in their guards (the chat's process, the node's try), not in the server, so
//! a restart keeps them, and bridges reconnect with `resume` to the same path. The manual token
//! (D13) is minted once into `<data dir>/mcp/manual-token` (0600), reused after that, and kept
//! across restarts; it is dropped when the server is turned off.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bongos_chat_engine::{ChatLaunchExtras, ChatLaunchInfo, ChatSessions, LaunchExtras};
use bongos_mcp_model::{
    Clock, Dispatch, DispatchFlags, LogEntry, LogFlags, McpConfig, Scope, SessionIdentity,
    SessionKind, SocketDirInputs, SystemClock, ToolSpec, bind_socket, dispatch, tool_error_reply,
};
use bongos_work::WorkStore;
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::extensions::EngineWiring;
use bongos_workflow::launch_extras::{NodeLaunchExtras, NodeLaunchExtrasOutput, NodeLaunchInfo};
use bongos_workflow_model::McpScope;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Subscription};
use parking_lot::Mutex;
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use smol::channel::{Receiver, Sender};

use crate::McpSettings;
use crate::listener::{
    BoxFuture, ConnectionContext, ConnectionEvent, ConnectionId, LineHandler, McpServer, PeerCheck,
    ServerConfig, Spawner, SystemPeerCheck, current_uid,
};
use crate::log::{LOG_DIR, McpLog, McpLogEvent, refused_entry};
use crate::sessions::{Registration, SessionRegistry, SessionToken};
use crate::tools::{ChatLiveness, ToolHost, log_session};

/// The file in a chat's launch directory holding its MCP configuration.
pub const CHAT_CONFIG_FILE: &str = "bongos-mcp.json";
/// The flag that hands the Claude CLI its MCP configuration.
pub const MCP_CONFIG_FLAG: &str = "--mcp-config";
/// The file under `<data dir>/mcp/` holding the manual token.
pub const MANUAL_TOKEN_FILE: &str = "manual-token";
/// Why a session gets no server while `mcp.enabled` is false.
pub const SERVER_OFF: &str = "the bongos MCP server is off (mcp.enabled)";
/// The answer to a call cut off by a stop or restart.
pub const SERVER_STOPPED: &str = "the bongos MCP server stopped; retry";
const NO_WORK_STORE: &str = "the Work store is not running";

/// The server's state, as the status item shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    /// `mcp.enabled` is false.
    Off,
    /// Listening, with this many open connections.
    Up { clients: usize },
    /// It should be listening but could not start.
    Down { reason: String },
}

/// Sent on every status change, including each connect and disconnect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    Status(ServerStatus),
}

/// Where the process keeps its data.
#[derive(Clone, Debug)]
pub struct McpDirs {
    pub data_dir: PathBuf,
    /// The data directory was given with `--user-data-dir`.
    pub custom_data_dir: bool,
}

/// Where the call log lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogChoice {
    /// `<data dir>/mcp/log.jsonl`.
    File,
    /// Memory only (the engine host: its window keeps the file).
    Memory,
}

/// Installs or removes the node launch seam (`None`). The app's slot is the seam of the engine
/// wiring; tests pass their own.
pub type NodeSeamSlot = Arc<dyn Fn(Option<NodeSeam>) + Send + Sync>;

/// The node seam of the engine `wiring`.
pub fn wiring_node_seam_slot(wiring: Arc<EngineWiring>) -> NodeSeamSlot {
    Arc::new(move |seam| match seam {
        Some(seam) => wiring.set_node_launch_extras(seam),
        None => wiring.clear_node_launch_extras(),
    })
}

/// Everything the service is built from.
pub struct ServerOptions {
    /// Holds `mcp/manual-token` and `mcp/log.jsonl`.
    pub data_dir: PathBuf,
    pub socket: SocketDirInputs,
    /// The executable a client runs as the bridge.
    pub exe: PathBuf,
    pub clock: Arc<dyn Clock + Send + Sync>,
    pub peer_check: Arc<dyn PeerCheck>,
    pub server: ServerConfig,
    pub node_seam: NodeSeamSlot,
    /// Whether to fill the chat seam (the engine host runs no chats).
    pub chat_seam: bool,
    pub log: LogChoice,
}

impl ServerOptions {
    /// The options of this process: its environment, executable, uid and pid. `headless` is the
    /// engine host's: no chat seam and a memory-only log. The node seam is `wiring`'s.
    pub fn from_env(dirs: McpDirs, headless: bool, wiring: Arc<EngineWiring>) -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|error| {
            log::error!("mcp: cannot find the bongos executable: {error}");
            PathBuf::from("bongos")
        });
        Self {
            socket: SocketDirInputs {
                host: headless,
                ..SocketDirInputs::from_env(dirs.data_dir.clone(), dirs.custom_data_dir)
            },
            data_dir: dirs.data_dir,
            exe,
            clock: Arc::new(SystemClock),
            peer_check: Arc::new(SystemPeerCheck),
            server: ServerConfig::new(current_uid()),
            node_seam: wiring_node_seam_slot(wiring),
            chat_seam: !headless,
            log: if headless {
                LogChoice::Memory
            } else {
                LogChoice::File
            },
        }
    }
}

/// What the seams share with the service, across threads.
struct Shared {
    registry: SessionRegistry,
    exe: PathBuf,
    /// The socket while the server is up, else why sessions get no server.
    reach: Mutex<Result<PathBuf, String>>,
}

impl Shared {
    /// Registers `identity` and renders its client configuration, or says why the server is not
    /// available. The registration lives as long as the returned guard.
    fn register(&self, identity: SessionIdentity) -> Result<(String, Registration), String> {
        let socket = self.reach.lock().clone()?;
        let registration = self.registry.register(identity);
        let config = McpConfig {
            socket,
            token: registration.token().expose_secret().to_string(),
            exe: self.exe.clone(),
        }
        .render();
        Ok((config, registration))
    }
}

/// The last component of `dir`: a project directory's slug, which names the project to the tools.
fn dir_name(dir: &Path) -> Option<String> {
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// The session of one chat launch; `name` is the chat's name, which writes are attributed to.
pub fn chat_identity(chat: &ChatLaunchInfo, name: String) -> SessionIdentity {
    SessionIdentity {
        id: chat.chat_id.clone(),
        kind: SessionKind::Chat {
            chat_id: chat.chat_id.clone(),
        },
        project: chat.project_dir.as_deref().and_then(dir_name),
        task: chat.task_id.clone(),
        label: name,
    }
}

/// The session of one node try; its scope is the workflow's `mcp_scope`.
pub fn node_identity(node: &NodeLaunchInfo) -> SessionIdentity {
    let key = node.node.to_string();
    SessionIdentity {
        id: format!("{}/{key}", node.run),
        kind: SessionKind::Step {
            run: node.run.clone(),
            node: key.clone(),
            workflow: node.workflow.clone(),
            scope: match node.scope {
                McpScope::Task => Scope::Task,
                McpScope::Project => Scope::Project,
            },
            own_subtree_edits: node.own_subtree_edits,
        },
        project: node.project.as_deref().and_then(dir_name),
        task: Some(node.task.clone()),
        label: format!("{} {key}", node.workflow),
    }
}

fn manual_identity() -> SessionIdentity {
    SessionIdentity {
        id: "manual".to_string(),
        kind: SessionKind::Manual,
        project: None,
        task: None,
        label: "manual".to_string(),
    }
}

/// The name of chat `chat_id`, or the id when the chat store does not know it.
fn chat_name(chat_id: &str, cx: &App) -> String {
    bongos_chat_engine::ChatStore::global(cx)
        .and_then(|store| {
            store
                .read(cx)
                .find(chat_id)
                .and_then(|found| found.entry.record())
                .map(|record| record.name.clone())
        })
        .unwrap_or_else(|| chat_id.to_string())
}

/// The installed chat sessions and the ids of the chats running now; `None` when no chat runtime
/// is installed (a headless process), which the server treats as no chat open.
pub fn running_chats(cx: &App) -> Option<(Arc<dyn ChatSessions>, HashSet<String>)> {
    let sessions = bongos_chat_engine::sessions::global(cx)?;
    let live = sessions.running_ids(cx).into_iter().collect();
    Some((sessions, live))
}

/// The chat launch seam: `--mcp-config <launch dir>/bongos-mcp.json`, that file, and the
/// registration as the guard the chat's process keeps.
#[derive(Clone)]
pub struct ChatSeam {
    shared: Arc<Shared>,
}

impl ChatLaunchExtras for ChatSeam {
    fn prepare(&self, chat: &ChatLaunchInfo, cx: &mut App) -> Result<LaunchExtras, String> {
        let identity = chat_identity(chat, chat_name(&chat.chat_id, cx));
        let (config, registration) = self.shared.register(identity)?;
        let file = chat.launch_dir.join(CHAT_CONFIG_FILE);
        Ok(LaunchExtras {
            args: vec![
                MCP_CONFIG_FLAG.to_string(),
                file.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
            files: vec![(CHAT_CONFIG_FILE.to_string(), config)],
            guard: Some(Box::new(registration)),
        })
    }
}

/// The node launch seam: the configuration the runner writes into the try's record directory,
/// and the registration as the guard the try keeps.
#[derive(Clone)]
pub struct NodeSeam {
    shared: Arc<Shared>,
}

impl NodeLaunchExtras for NodeSeam {
    fn prepare(&self, node: &NodeLaunchInfo) -> Result<NodeLaunchExtrasOutput, String> {
        let (config, registration) = self.shared.register(node_identity(node))?;
        Ok(NodeLaunchExtrasOutput {
            config,
            args: Vec::new(),
            env: Vec::new(),
            guard: Some(Box::new(registration)),
        })
    }
}

/// Which chats have a live process, kept up to date from the chat runtime's events.
struct RuntimeLiveness(Arc<Mutex<HashSet<String>>>);

impl ChatLiveness for RuntimeLiveness {
    fn is_live(&self, chat_id: &str) -> bool {
        self.0.lock().contains(chat_id)
    }
}

/// Runs the server's futures on the background executor until the server stops: dropping the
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

/// A tool call on its way to the foreground.
struct CallRequest {
    identity: SessionIdentity,
    id: Value,
    tool: &'static ToolSpec,
    input: Value,
    reply: Sender<String>,
}

/// Answers the lines of accepted connections: the dispatcher on the background, tool calls on
/// the foreground.
struct Lines {
    calls: Sender<CallRequest>,
    initialized: Mutex<HashSet<ConnectionId>>,
    writes_disabled: Arc<AtomicBool>,
    project_writes: Arc<AtomicBool>,
    records: Arc<AtomicBool>,
    log: McpLog,
}

impl Lines {
    fn forget(&self, connection: ConnectionId) {
        self.initialized.lock().remove(&connection);
    }
}

impl LineHandler for Lines {
    fn handle_line(&self, context: &ConnectionContext, line: String) -> BoxFuture<Vec<String>> {
        let flags = DispatchFlags {
            writes_disabled: self.writes_disabled.load(Ordering::SeqCst),
            project_writes: self.project_writes.load(Ordering::SeqCst),
            records: self.records.load(Ordering::SeqCst),
            initialized: context.resume || self.initialized.lock().contains(&context.connection),
        };
        let replies = match dispatch(&line, &context.identity, &flags) {
            Dispatch::Reply(reply) => {
                if let Some(entry) = refused_call(&line, &reply, &context.identity) {
                    self.log.record(entry);
                }
                vec![reply]
            }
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
                    vec![tool_error_reply(&id, SERVER_STOPPED)]
                } else {
                    return Box::pin(async move {
                        match answer.recv().await {
                            Ok(line) => vec![line],
                            Err(_) => vec![tool_error_reply(&id, SERVER_STOPPED)],
                        }
                    });
                }
            }
        };
        Box::pin(async move { replies })
    }
}

/// The log entry of a `tools/call` the dispatcher answered itself (an unknown tool, a caller or
/// write refusal, invalid arguments), or `None` for any other line.
fn refused_call(line: &str, reply: &str, identity: &SessionIdentity) -> Option<LogEntry> {
    let request: Value = serde_json::from_str(line).ok()?;
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let params = request.get("params");
    let reply: Value = serde_json::from_str(reply).ok()?;
    let error = reply
        .pointer("/result/content/0/text")
        .or_else(|| reply.pointer("/error/message"))
        .and_then(Value::as_str)
        .unwrap_or("refused")
        .to_string();
    Some(LogEntry {
        seq: 0,
        at: 0,
        session: log_session(identity),
        tool: params
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        arguments: params
            .and_then(|params| params.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({})),
        result: None,
        error: Some(error),
        duration_ms: 0,
        flags: LogFlags {
            override_: false,
            refused: true,
        },
    })
}

/// Runs each tool call on the foreground and answers it once its handler resolves.
async fn serve_calls(
    host: Entity<ToolHost>,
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
        let call = host.update(cx, |host, cx| host.call(identity, id, tool, input, cx));
        let log = log.clone();
        cx.background_executor()
            .spawn(async move {
                let answer = call.await;
                log.record(answer.entry);
                reply.try_send(answer.line).ok();
            })
            .detach();
    }
}

/// A listening server; dropping it stops it.
struct Running {
    path: PathBuf,
    server: McpServer,
    /// Dropped to stop every future of the server (see [`StoppableSpawner`]).
    _stop: Sender<()>,
    _events: gpui::Task<()>,
    _calls: gpui::Task<()>,
}

/// The IDE MCP server (design D16's `McpServer`): a global entity.
pub struct McpService {
    options: ServerOptions,
    shared: Arc<Shared>,
    host: Option<Entity<ToolHost>>,
    log: Option<(McpLog, Receiver<McpLogEvent>)>,
    status: ServerStatus,
    running: Option<Running>,
    enabled: bool,
    manual: Option<Registration>,
    writes_disabled: Arc<AtomicBool>,
    /// `workflows.project_writes`, kept current for the dispatcher on the background.
    project_writes: Arc<AtomicBool>,
    /// `workflows.records`, kept current for the dispatcher on the background.
    records: Arc<AtomicBool>,
    seams_installed: bool,
    liveness: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ServerEvent> for McpService {}

struct GlobalMcpService(Entity<McpService>);

impl Global for GlobalMcpService {}

impl McpService {
    /// Builds the service as the app's global and applies `mcp.enabled`.
    pub fn install(options: ServerOptions, cx: &mut App) -> Entity<Self> {
        let store = WorkStore::global(cx);
        let service = Self::create(options, store, cx);
        cx.set_global(GlobalMcpService(service.clone()));
        service
    }

    /// Builds the service over `store` and applies `mcp.enabled`.
    pub fn create(
        options: ServerOptions,
        store: Option<Entity<WorkStore>>,
        cx: &mut App,
    ) -> Entity<Self> {
        let service = cx.new(|cx| Self::new(options, store, cx));
        service.update(cx, |service, cx| service.apply_settings(cx));
        service
    }

    fn new(
        options: ServerOptions,
        store: Option<Entity<WorkStore>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = store.map(|store| {
            let clock = options.clock.clone();
            cx.new(|_| ToolHost::new(store, clock))
        });
        let shared = Arc::new(Shared {
            registry: SessionRegistry::new(),
            exe: options.exe.clone(),
            reach: Mutex::new(Err(SERVER_OFF.to_string())),
        });
        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(|service, cx| service.apply_settings(cx)),
            cx.on_app_quit(|service, cx| {
                service.stop(cx);
                async {}
            }),
        ];
        Self {
            options,
            shared,
            host,
            log: None,
            status: ServerStatus::Off,
            running: None,
            enabled: false,
            manual: None,
            writes_disabled: Arc::new(AtomicBool::new(false)),
            project_writes: Arc::new(AtomicBool::new(false)),
            records: Arc::new(AtomicBool::new(false)),
            seams_installed: false,
            liveness: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalMcpService>()
            .map(|global| global.0.clone())
    }

    pub fn status(&self) -> &ServerStatus {
        &self.status
    }

    /// The socket while the server listens.
    pub fn socket_path(&self) -> Option<&Path> {
        self.running.as_ref().map(|running| running.path.as_path())
    }

    /// The number of open connections.
    pub fn client_count(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |running| running.server.connection_count())
    }

    pub fn registry(&self) -> &SessionRegistry {
        &self.shared.registry
    }

    pub fn tool_host(&self) -> Option<&Entity<ToolHost>> {
        self.host.as_ref()
    }

    /// The call log, once the server has started.
    pub fn log(&self) -> Option<&McpLog> {
        self.log.as_ref().map(|(log, _)| log)
    }

    /// The call log's events, once the server has started.
    pub fn log_events(&self) -> Option<Receiver<McpLogEvent>> {
        self.log.as_ref().map(|(_, events)| events.clone())
    }

    pub fn chat_seam(&self) -> ChatSeam {
        ChatSeam {
            shared: self.shared.clone(),
        }
    }

    pub fn node_seam(&self) -> NodeSeam {
        NodeSeam {
            shared: self.shared.clone(),
        }
    }

    /// Whether write tools are refused (the session's read-only toggle; off at every start).
    pub fn writes_disabled(&self) -> bool {
        self.writes_disabled.load(Ordering::SeqCst)
    }

    pub fn set_writes_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        self.writes_disabled.store(disabled, Ordering::SeqCst);
        cx.notify();
    }

    /// Starts or stops the server to follow `mcp.enabled`.
    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let project_writes =
            WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.project_writes);
        self.project_writes.store(project_writes, Ordering::SeqCst);
        let records = WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.records);
        self.records.store(records, Ordering::SeqCst);
        let enabled = McpSettings::get_global(cx).enabled;
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.install_seams(cx);
            self.start(cx);
        } else {
            self.stop(cx);
            self.manual = None;
            self.uninstall_seams(cx);
            self.set_status(ServerStatus::Off, cx);
        }
    }

    fn install_seams(&mut self, cx: &mut Context<Self>) {
        (self.options.node_seam)(Some(self.node_seam()));
        if self.options.chat_seam {
            bongos_chat_engine::set_launch_extras(self.chat_seam(), cx);
        }
        self.seams_installed = true;
    }

    fn uninstall_seams(&mut self, cx: &mut Context<Self>) {
        if !self.seams_installed {
            return;
        }
        (self.options.node_seam)(None);
        if self.options.chat_seam {
            bongos_chat_engine::clear_launch_extras(cx);
        }
        self.seams_installed = false;
    }

    /// Starts listening, unless off or already listening. A failure leaves the status
    /// `Down { reason }` and the seams answering the reason.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if !self.enabled || self.running.is_some() {
            return;
        }
        self.watch_chats(cx);
        self.load_manual_token();
        match self.bind(cx) {
            Ok(running) => {
                *self.shared.reach.lock() = Ok(running.path.clone());
                self.running = Some(running);
                self.set_status(ServerStatus::Up { clients: 0 }, cx);
            }
            Err(reason) => {
                log::error!("mcp: the server did not start: {reason}");
                *self.shared.reach.lock() = Err(reason.clone());
                self.set_status(ServerStatus::Down { reason }, cx);
            }
        }
    }

    /// Stops listening: closes every connection and removes the socket. Registrations and the
    /// manual token are kept.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = self.running.take() {
            let path = running.path.clone();
            drop(running);
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != io::ErrorKind::NotFound
            {
                log::warn!("mcp: cannot remove {}: {error}", path.display());
            }
        }
        let reason = if self.enabled {
            SERVER_STOPPED
        } else {
            SERVER_OFF
        };
        *self.shared.reach.lock() = Err(reason.to_string());
        let status = if self.enabled {
            ServerStatus::Down {
                reason: SERVER_STOPPED.to_string(),
            }
        } else {
            ServerStatus::Off
        };
        self.set_status(status, cx);
    }

    /// Stops and starts again on the same socket path, so bridges resume their sessions.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.stop(cx);
        self.start(cx);
    }

    fn set_status(&mut self, status: ServerStatus, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status.clone();
            cx.emit(ServerEvent::Status(status));
            cx.notify();
        }
    }

    fn connections_changed(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            let clients = self.client_count();
            self.set_status(ServerStatus::Up { clients }, cx);
        }
    }

    fn open_log(&mut self) -> McpLog {
        if let Some((log, _)) = &self.log {
            return log.clone();
        }
        let clock = self.options.clock.clone();
        let opened = match self.options.log {
            LogChoice::File => McpLog::open(&self.options.data_dir, clock),
            LogChoice::Memory => McpLog::memory_only(clock),
        };
        let log = opened.0.clone();
        self.log = Some(opened);
        log
    }

    fn bind(&mut self, cx: &mut Context<Self>) -> Result<Running, String> {
        let host = self.host.clone().ok_or(NO_WORK_STORE)?;
        let log = self.open_log();
        let (path, listener) = bind_socket(&self.options.socket)?;
        let (stop, stopped) = smol::channel::bounded::<()>(1);
        let (calls, requests) = smol::channel::unbounded();
        let lines = Arc::new(Lines {
            calls,
            initialized: Mutex::new(HashSet::new()),
            writes_disabled: self.writes_disabled.clone(),
            project_writes: self.project_writes.clone(),
            records: self.records.clone(),
            log: log.clone(),
        });
        let spawner = Arc::new(StoppableSpawner {
            executor: cx.background_executor().clone(),
            stopped,
        });
        let (server, events) = McpServer::new(
            self.shared.registry.clone(),
            lines.clone(),
            spawner,
            self.options.peer_check.clone(),
            self.options.server,
        );
        if let Err(error) = server.start(listener) {
            fs::remove_file(&path).ok();
            return Err(format!("cannot listen on {}: {error}", path.display()));
        }
        let calls_log = log.clone();
        let calls_task = cx.spawn(async move |_, cx| {
            serve_calls(host, calls_log, requests, cx).await;
        });
        let events_task = cx.spawn(async move |service, cx| {
            while let Ok(event) = events.recv().await {
                match event {
                    ConnectionEvent::Refused { reason, peer } => {
                        log.record(refused_entry(&reason, &peer));
                    }
                    ConnectionEvent::Closed { connection } => lines.forget(connection),
                    ConnectionEvent::Accepted { .. } => {}
                }
                if service
                    .update(cx, |service, cx| service.connections_changed(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Running {
            path,
            server,
            _stop: stop,
            _events: events_task,
            _calls: calls_task,
        })
    }

    /// Follows the running chats' live processes, so `list_chats` reports "running".
    fn watch_chats(&mut self, cx: &mut Context<Self>) {
        if self.liveness.is_some() || !self.options.chat_seam {
            return;
        }
        let (Some((sessions, live)), Some(host)) = (running_chats(cx), self.host.clone()) else {
            return;
        };
        let live = Arc::new(Mutex::new(live));
        host.update(cx, |host, _| {
            host.set_chat_liveness(Some(Arc::new(RuntimeLiveness(live.clone()))));
        });
        self.liveness = Some(sessions.observe(
            Box::new(move |id, running, _| {
                let mut live = live.lock();
                if running {
                    live.insert(id.to_string());
                } else {
                    live.remove(id);
                }
            }),
            cx,
        ));
    }

    /// The executable a client runs as the bridge.
    pub fn exe(&self) -> &Path {
        &self.options.exe
    }

    /// The file holding the manual token, which the bridge reads when `BONGOS_MCP_TOKEN` is unset.
    pub fn manual_token_file(&self) -> PathBuf {
        self.manual_token_path()
    }

    fn manual_token_path(&self) -> PathBuf {
        self.options.data_dir.join(LOG_DIR).join(MANUAL_TOKEN_FILE)
    }

    /// Registers the manual token on file, if there is a valid one and it is not registered yet.
    /// A cached token whose file is gone is dropped, so the next request mints a new one. A file
    /// that is not 64 hex digits or not mode 0600 is ignored (and replaced when minting).
    fn load_manual_token(&mut self) {
        let path = self.manual_token_path();
        if !path.exists() {
            self.manual = None;
            return;
        }
        if self.manual.is_some() {
            return;
        }
        let private = fs::metadata(&path)
            .map(|meta| meta.permissions().mode() & 0o777 == 0o600)
            .unwrap_or(false);
        if !private {
            return;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            let secret = text.trim();
            if secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                self.manual = Some(
                    self.shared
                        .registry
                        .register_with_token(SessionToken::from_secret(secret), manual_identity()),
                );
            }
        }
    }

    /// The manual setup's token (D13): the one on file, else a new one written there (0600).
    /// Refused while the server is off.
    pub fn manual_token(&mut self) -> Result<SessionToken, String> {
        if !self.enabled {
            return Err(SERVER_OFF.to_string());
        }
        self.load_manual_token();
        if let Some(registration) = &self.manual {
            return Ok(registration.token().clone());
        }
        let token = SessionToken::generate();
        let path = self.manual_token_path();
        write_private(&path, token.expose_secret())
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        self.manual = Some(
            self.shared
                .registry
                .register_with_token(token.clone(), manual_identity()),
        );
        Ok(token)
    }
}

/// Writes `text` to `path` with mode 0600, creating its directory with mode 0700.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // An older file may be readable by others: remove it and create a fresh one, so the token is
    // never written into a file with looser permissions.
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.sync_all()
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
