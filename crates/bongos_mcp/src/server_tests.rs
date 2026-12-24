//! The server's lifecycle against a real `WorkStore` over a temporary directory and a real socket
//! in a short temporary directory. Clients are blocking sockets on their own threads (each read
//! has a generous hang guard); the test waits on server and log events, never on a timer.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use ::fs::RealFs;
use bongos_chat_engine::{ChatLaunchExtras as _, ChatLaunchInfo, LaunchExtras};
use bongos_chat_model::Agent;
use bongos_mcp_model::{
    Clock, SOCKET_ENV, SessionKind, SocketDirInputs, TOKEN_ENV, TOOLS, host_socket_file_name,
    socket_file_name,
};
use bongos_work::{WorkDirs, WorkSettings, WorkStore, WorkStoreEvent};
use bongos_work_model::{AuthorKind, layout};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::launch_extras::{
    NodeLaunchExtras as _, NodeLaunchExtrasOutput, NodeLaunchInfo,
};
use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::record::NodeKey;
use gpui::{AppContext as _, Entity, Subscription, TestAppContext, UpdateGlobal as _};
use parking_lot::Mutex;
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use smol::channel::Receiver;
use tempfile::TempDir;

use super::*;
use crate::listener::current_uid;

/// How long a client waits for a line before the test fails instead of hanging.
const HANG_GUARD: Duration = Duration::from_secs(60);

struct FixedClock;

impl Clock for FixedClock {
    fn now_millis(&self) -> i64 {
        1_796_033_600_000
    }
}

const TODOS: &str =
    "\n[[todos]]\nname = \"implement\"\nrole = \"produces-branch\"\nstate = \"open\"\n";

fn task_toml(id: &str, goal: &str, todos: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2026-11-08T10:00:00Z\n{todos}"
    )
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The project `alpha` (id `proj-a`) with the leaves `t-1`, `t-2` and `t-3`; returns its dir.
fn seed(root: &Path) -> PathBuf {
    let dir = layout::project_dir(root, "alpha");
    write(
        &layout::project_file(&dir),
        "schema = 1\nid = \"proj-a\"\ntitle = \"Alpha\"\n",
    );
    write(&layout::task_file(&dir), &task_toml("g-a", "Alpha", ""));
    for (id, slug) in [("t-1", "one"), ("t-2", "two"), ("t-3", "three")] {
        let leaf = layout::child_dir(&dir, slug);
        write(&layout::task_file(&leaf), &task_toml(id, slug, TODOS));
    }
    dir
}

/// A short temporary directory (socket paths stay under 100 bytes).
fn short_temp() -> (TempDir, PathBuf) {
    let system = std::env::temp_dir();
    let root = if system.as_os_str().len() <= 32 {
        system
    } else {
        PathBuf::from("/tmp")
    };
    let temp = tempfile::Builder::new()
        .prefix("bms")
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

struct Env {
    _temp: TempDir,
    base: PathBuf,
    project: PathBuf,
    service: Entity<McpService>,
    statuses: Receiver<ServerStatus>,
    /// Every install (`true`) and removal (`false`) of the node seam.
    node_slot: Arc<Mutex<Vec<bool>>>,
    _subscriptions: Vec<Subscription>,
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.mcp.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

impl Env {
    async fn new(cx: &mut TestAppContext, enabled: bool, headless: bool) -> Self {
        Self::with(cx, enabled, headless, |_| {}).await
    }

    /// `prepare` runs on the base directory before the service is built.
    async fn with(
        cx: &mut TestAppContext,
        enabled: bool,
        headless: bool,
        prepare: impl FnOnce(&Path),
    ) -> Self {
        let (temp, base) = short_temp();
        let project = seed(&base.join("work"));
        prepare(&base);
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            WorkSettings::register(cx);
            McpSettings::register(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.work.get_or_insert_default().enabled = Some(true);
                    content.project_repository.get_or_insert_default().enabled = Some(false);
                    content.mcp.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        let fs = Arc::new(RealFs::new(None, cx.executor()));
        let dirs = WorkDirs::for_test(base.join("work"));
        let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
        let (loaded, wait) = smol::channel::unbounded();
        let store_subscription = cx.update(|cx| {
            cx.subscribe(&store, move |_, event, _| {
                if matches!(event, WorkStoreEvent::Changed) {
                    loaded.try_send(()).ok();
                }
            })
        });
        while store.read_with(cx, |store, _| store.snapshot().is_none()) {
            wait.recv().await.unwrap();
        }

        let node_slot = Arc::new(Mutex::new(Vec::new()));
        let slot = node_slot.clone();
        let data_dir = base.join("data");
        let options = ServerOptions {
            socket: SocketDirInputs {
                xdg_runtime_dir: None,
                data_dir: data_dir.clone(),
                custom_data_dir: true,
                uid: current_uid(),
                pid: std::process::id(),
                host: headless,
            },
            data_dir,
            exe: PathBuf::from("/opt/bongos/bin/bongos"),
            clock: Arc::new(FixedClock),
            peer_check: Arc::new(SystemPeerCheck),
            server: ServerConfig::new(current_uid()),
            node_seam: Arc::new(move |seam: Option<NodeSeam>| slot.lock().push(seam.is_some())),
            chat_seam: !headless,
            log: if headless {
                LogChoice::Memory
            } else {
                LogChoice::File
            },
        };
        let service = cx.update(|cx| McpService::create(options, Some(store), cx));
        let (sender, statuses) = smol::channel::unbounded();
        let status_subscription = cx.update(|cx| {
            cx.subscribe(&service, move |_, event: &ServerEvent, _| {
                let ServerEvent::Status(status) = event;
                sender.try_send(status.clone()).ok();
            })
        });
        Self {
            _temp: temp,
            base,
            project,
            service,
            statuses,
            node_slot,
            _subscriptions: vec![store_subscription, status_subscription],
        }
    }

    fn status(&self, cx: &mut TestAppContext) -> ServerStatus {
        self.service
            .read_with(cx, |service, _| service.status().clone())
    }

    /// Waits for the status to become `wanted`.
    async fn status_becomes(&self, cx: &mut TestAppContext, wanted: ServerStatus) {
        let executor = cx.executor();
        while self.status(cx) != wanted {
            let event = smol::future::or(async { Some(self.statuses.recv().await) }, async {
                executor.timer(HANG_GUARD).await;
                None
            })
            .await;
            match event {
                Some(received) => {
                    received.unwrap();
                }
                None => panic!("hang guard: the status never became {wanted:?}"),
            }
        }
    }

    fn socket(&self, cx: &mut TestAppContext) -> PathBuf {
        self.service
            .read_with(cx, |service, _| {
                service.socket_path().map(Path::to_path_buf)
            })
            .expect("the server listens")
    }

    fn chat_info(&self, chat_id: &str, task: Option<&str>) -> ChatLaunchInfo {
        ChatLaunchInfo {
            chat_id: chat_id.to_string(),
            agent: Agent::Claude,
            chat_type: "implement".to_string(),
            launch_dir: self.base.join("runtime").join(chat_id),
            cwd: self.base.clone(),
            scope_dir: self.project.clone(),
            task_id: task.map(str::to_string),
            project_dir: Some(self.project.clone()),
        }
    }

    fn node_info(&self, run: &str, task: &str) -> NodeLaunchInfo {
        NodeLaunchInfo {
            run: run.to_string(),
            node: NodeKey::new("work", 1),
            workflow: "ship".to_string(),
            task: task.to_string(),
            project: Some(self.project.clone()),
            mcp_scope: self.project.join(task),
            scope: bongos_workflow_model::McpScope::Task,
            own_subtree_edits: false,
            try_dir: self.base.join("tries").join(run),
        }
    }

    fn launch_chat(
        &self,
        cx: &mut TestAppContext,
        chat_id: &str,
        task: Option<&str>,
    ) -> Result<LaunchExtras, String> {
        let info = self.chat_info(chat_id, task);
        cx.update(|cx| {
            let seam = self.service.read(cx).chat_seam();
            seam.prepare(&info, cx)
        })
    }

    fn launch_node(
        &self,
        cx: &mut TestAppContext,
        run: &str,
        task: &str,
    ) -> Result<NodeLaunchExtrasOutput, String> {
        let seam = self.service.read_with(cx, |service, _| service.node_seam());
        seam.prepare(&self.node_info(run, task))
    }

    fn log_entries(&self, cx: &mut TestAppContext) -> Vec<LogEntry> {
        self.service
            .read_with(cx, |service, _| service.log().map(McpLog::entries))
            .unwrap_or_default()
    }
}

/// The socket and token of a rendered client configuration.
fn reach(config: &str) -> (PathBuf, String) {
    let config: Value = serde_json::from_str(config).unwrap();
    let env = &config["mcpServers"]["bongos"]["env"];
    (
        PathBuf::from(env[SOCKET_ENV].as_str().unwrap()),
        env[TOKEN_ENV].as_str().unwrap().to_string(),
    )
}

fn chat_reach(extras: &LaunchExtras) -> (PathBuf, String) {
    reach(&extras.files[0].1)
}

/// Runs `work` on its own thread and resolves with its answer.
async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        sender.send_blocking(work()).ok();
    });
    receiver.recv().await.expect("the client thread panicked")
}

/// A blocking client of the socket, as the bridge is.
struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl Client {
    /// Connects and handshakes; the refusal reason on a refusal.
    fn connect(path: &Path, token: &str, resume: bool) -> Result<Client, String> {
        let stream = UnixStream::connect(path).map_err(|error| error.to_string())?;
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let writer = stream.try_clone().unwrap();
        let mut client = Client {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
        };
        client.send(&json!({ "bongos_mcp": 1, "token": token, "resume": resume }));
        let reply = client.receive().ok_or("closed during the handshake")?;
        if reply["ok"] == true {
            Ok(client)
        } else {
            Err(reply["error"].as_str().unwrap_or_default().to_string())
        }
    }

    fn send(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).unwrap();
    }

    /// The next line, or `None` at the end of the stream.
    fn receive(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = self
            .reader
            .read_line(&mut line)
            .expect("no answer within the hang guard");
        (read > 0).then(|| serde_json::from_str(line.trim()).unwrap())
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let reply = self.receive().expect("the server closed");
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    fn initialize(&mut self) {
        let reply = self.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
        assert!(reply["result"]["protocolVersion"].is_string(), "{reply}");
    }

    /// The result of a tool call: `Ok(structured output)` or `Err(tool error text)`.
    fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &reply["result"];
        assert!(result.is_object(), "{reply}");
        if result["isError"] == true {
            Err(result["content"][0]["text"].as_str().unwrap().to_string())
        } else {
            Ok(result["structuredContent"].clone())
        }
    }
}

fn connect(path: PathBuf, token: String, resume: bool) -> impl FnOnce() -> Result<Client, String> {
    move || Client::connect(&path, &token, resume)
}

#[gpui::test]
async fn server_off_has_no_socket_token_or_seams(cx: &mut TestAppContext) {
    let env = Env::new(cx, false, false).await;
    assert_eq!(env.status(cx), ServerStatus::Off);
    let data = env.base.join("data");
    // No socket, log or token directory was made.
    assert!(!data.exists());
    assert!(env.node_slot.lock().is_empty());
    cx.update(|cx| assert!(!bongos_chat_engine::has_launch_extras(cx)));
    let token = env.service.update(cx, |service, _| service.manual_token());
    assert_eq!(token.unwrap_err(), SERVER_OFF);
    assert_eq!(
        env.launch_node(cx, "run-1", "t-1").err().unwrap(),
        SERVER_OFF
    );
    assert!(!data.exists());

    // Turned on, then off again: the socket is gone, the seams removed and the token dead.
    set_enabled(cx, true);
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let socket = env.socket(cx);
    let manual = env
        .service
        .update(cx, |service, _| service.manual_token())
        .unwrap();
    cx.update(|cx| assert!(bongos_chat_engine::has_launch_extras(cx)));
    set_enabled(cx, false);
    env.status_becomes(cx, ServerStatus::Off).await;
    assert!(!socket.exists());
    assert_eq!(*env.node_slot.lock(), vec![true, false]);
    cx.update(|cx| assert!(!bongos_chat_engine::has_launch_extras(cx)));
    env.service.read_with(cx, |service, _| {
        assert!(service.registry().lookup(manual.expose_secret()).is_none());
        assert!(service.socket_path().is_none());
    });
    assert_eq!(env.launch_chat(cx, "c-1", None).err().unwrap(), SERVER_OFF);
}

#[gpui::test]
async fn server_start_failure_is_down_and_seams_answer_the_reason(cx: &mut TestAppContext) {
    // A socket directory open to other users is refused, never chmodded.
    let env = Env::with(cx, true, false, |base| {
        let run = base.join("data").join("run");
        fs::create_dir_all(&run).unwrap();
        fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    })
    .await;
    let ServerStatus::Down { reason } = env.status(cx) else {
        panic!("expected down, got {:?}", env.status(cx));
    };
    assert!(reason.contains("open to other users"), "{reason}");
    // The chat seam is installed and answers the reason: the chat runtime logs it and launches
    // the chat without the server.
    cx.update(|cx| assert!(bongos_chat_engine::has_launch_extras(cx)));
    assert_eq!(
        env.launch_chat(cx, "c-1", Some("t-1")).err().unwrap(),
        reason
    );
    // The node seam answers the reason too: a node that declares the outcome channel fails up
    // front with it, any other node launches without the server.
    assert_eq!(*env.node_slot.lock(), vec![true]);
    assert_eq!(env.launch_node(cx, "run-1", "t-1").err().unwrap(), reason);
    env.service.read_with(cx, |service, _| {
        assert!(service.registry().is_empty());
        assert!(service.socket_path().is_none());
    });
}

#[gpui::test]
async fn started_server_socket_is_0600_in_a_0700_directory(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    let socket = env.socket(cx);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(socket.parent().unwrap()), 0o700);
}

#[gpui::test]
async fn server_restart_keeps_sessions_token_and_path(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let extras = env.launch_chat(cx, "c-1", Some("t-1")).unwrap();
    let (socket, token) = chat_reach(&extras);
    assert_eq!(socket, env.socket(cx));
    assert_eq!(
        socket.file_name().unwrap().to_str().unwrap(),
        socket_file_name(std::process::id())
    );
    let manual = env
        .service
        .update(cx, |service, _| service.manual_token())
        .unwrap();
    let manual_file = env.base.join("data").join("mcp").join(MANUAL_TOKEN_FILE);
    assert_eq!(
        fs::metadata(&manual_file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let mut client = off_thread(connect(socket.clone(), token.clone(), false))
        .await
        .unwrap();
    env.status_becomes(cx, ServerStatus::Up { clients: 1 })
        .await;
    let mut client = off_thread(move || {
        client.initialize();
        assert_eq!(
            client.call("get_context", json!({})).unwrap()["task"]["id"],
            "t-1"
        );
        client
    })
    .await;

    env.service.update(cx, |service, cx| service.restart(cx));
    // The old connection is closed, and the socket is back on the same path.
    assert!(off_thread(move || client.receive()).await.is_none());
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    assert_eq!(env.socket(cx), socket);
    assert!(socket.exists());

    // A resumed bridge calls a tool at once, without `initialize`.
    let output = off_thread({
        let (socket, token) = (socket.clone(), token.clone());
        move || {
            let mut client = Client::connect(&socket, &token, true).unwrap();
            client.call("get_context", json!({}))
        }
    })
    .await
    .unwrap();
    assert_eq!(output["task"]["id"], "t-1");
    // The manual token is the same one and still works.
    let again = env
        .service
        .update(cx, |service, _| service.manual_token())
        .unwrap();
    assert_eq!(again.expose_secret(), manual.expose_secret());
    assert_eq!(
        fs::read_to_string(&manual_file).unwrap().trim(),
        manual.expose_secret()
    );
    off_thread(connect(socket, manual.expose_secret().to_string(), true))
        .await
        .unwrap();
    env.service
        .read_with(cx, |service, _| assert_eq!(service.registry().len(), 2));
    drop(extras);
}

#[gpui::test]
async fn server_session_end_kills_its_token_and_drops_the_count(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let output = env.launch_node(cx, "run-1", "t-2").unwrap();
    let (socket, token) = reach(&output.config);
    let client = off_thread(connect(socket.clone(), token.clone(), false))
        .await
        .unwrap();
    env.status_becomes(cx, ServerStatus::Up { clients: 1 })
        .await;
    // The client disconnects: the count drops.
    drop(client);
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    // The try ends: its guard goes and its token with it.
    drop(output);
    let refused = off_thread(connect(socket, token, true))
        .await
        .err()
        .unwrap();
    assert_eq!(refused, "unknown token");
    env.service
        .read_with(cx, |service, _| assert!(service.registry().is_empty()));
}

#[gpui::test]
async fn server_session_end_closes_a_bridge_that_is_still_connected(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let output = env.launch_node(cx, "run-1", "t-2").unwrap();
    let (socket, token) = reach(&output.config);
    let mut client = off_thread(connect(socket, token, false)).await.unwrap();
    env.status_becomes(cx, ServerStatus::Up { clients: 1 })
        .await;
    let mut client = off_thread(move || {
        client.initialize();
        assert_eq!(
            client.call("get_context", json!({})).unwrap()["task"]["id"],
            "t-2"
        );
        client
    })
    .await;
    // The try ends while its bridge is still connected: the next call gets no answer and the
    // connection is closed.
    drop(output);
    let answer = off_thread(move || {
        client.send(&json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "get_context", "arguments": {} },
        }));
        client.receive()
    })
    .await;
    assert!(answer.is_none(), "{answer:?}");
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
}

#[gpui::test]
async fn server_guard_dropped_before_launch_kills_the_token(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    // The launch fails between registration and spawning the process: its extras are dropped.
    let extras = env.launch_chat(cx, "c-1", Some("t-1")).unwrap();
    let (socket, token) = chat_reach(&extras);
    env.service
        .read_with(cx, |service, _| assert_eq!(service.registry().len(), 1));
    drop(extras);
    env.service
        .read_with(cx, |service, _| assert!(service.registry().is_empty()));
    let refused = off_thread(connect(socket.clone(), token, false))
        .await
        .err()
        .unwrap();
    assert_eq!(refused, "unknown token");
    // The same for a node try whose launch failed.
    let output = env.launch_node(cx, "run-1", "t-1").unwrap();
    let (_, token) = reach(&output.config);
    drop(output);
    let refused = off_thread(connect(socket, token, false))
        .await
        .err()
        .unwrap();
    assert_eq!(refused, "unknown token");
}

#[gpui::test]
async fn server_concurrent_callers_each_see_their_own_identity(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let first = env.launch_chat(cx, "c-1", Some("t-1")).unwrap();
    let second = env.launch_chat(cx, "c-2", Some("t-2")).unwrap();
    let node = env.launch_node(cx, "run-1", "t-3").unwrap();
    let sessions = [
        (chat_reach(&first), "t-1", "chat"),
        (chat_reach(&second), "t-2", "chat"),
        (reach(&node.config), "t-3", "step"),
    ];
    let barrier = Arc::new(Barrier::new(sessions.len()));
    let (sender, answers) = smol::channel::unbounded();
    for ((socket, token), task, kind) in sessions.clone() {
        let barrier = barrier.clone();
        let sender = sender.clone();
        std::thread::spawn(move || {
            let mut client = Client::connect(&socket, &token, false).unwrap();
            client.initialize();
            barrier.wait();
            let seen: Vec<(String, String)> = (0..5)
                .map(|_| {
                    let output = client.call("get_context", json!({})).unwrap();
                    (
                        output["task"]["id"].as_str().unwrap().to_string(),
                        output["session_type"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            sender.send_blocking((task, kind, seen)).ok();
        });
    }
    drop(sender);
    let mut finished = 0;
    while let Ok((task, kind, seen)) = answers.recv().await {
        for (seen_task, seen_kind) in seen {
            assert_eq!(seen_task, task);
            assert!(seen_kind.contains(kind), "{seen_kind} for {task}");
        }
        finished += 1;
    }
    assert_eq!(finished, 3);
    // Each logged call names the session that made it.
    let entries = env.log_entries(cx);
    assert_eq!(entries.len(), 15);
    for (id, count) in [("c-1", 5), ("c-2", 5), ("run-1/work#1", 5)] {
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.session.id == id)
                .count(),
            count,
            "{id}"
        );
    }
    drop((first, second, node));
}

#[gpui::test]
async fn server_logs_every_call_and_refusal(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let events = env
        .service
        .read_with(cx, |service, _| service.log_events())
        .unwrap();
    let extras = env.launch_chat(cx, "c-1", Some("t-1")).unwrap();
    let (socket, token) = chat_reach(&extras);
    let answers = off_thread({
        let (socket, token) = (socket.clone(), token.clone());
        move || {
            let mut client = Client::connect(&socket, &token, false).unwrap();
            client.initialize();
            vec![
                client.call("get_context", json!({})).map(|_| ()),
                client
                    .call("report_outcome", json!({ "kind": "none" }))
                    .map(|_| ()),
                client.call("no_such_tool", json!({})).map(|_| ()),
            ]
        }
    })
    .await;
    assert_eq!(
        answers,
        vec![
            Ok(()),
            Err("report_outcome is for workflow steps".to_string()),
            Err("unknown tool `no_such_tool`; call tools/list".to_string()),
        ]
    );
    let wrong = "0".repeat(64);
    let refused = off_thread(connect(socket, wrong.clone(), false))
        .await
        .err()
        .unwrap();
    assert_eq!(refused, "unknown token");
    // The refused connection is logged once the server has seen its event.
    let executor = cx.executor();
    loop {
        let event = smol::future::or(async { Some(events.recv().await) }, async {
            executor.timer(HANG_GUARD).await;
            None
        })
        .await
        .expect("hang guard: the refused connection was never logged")
        .unwrap();
        if let McpLogEvent::Recorded(entry) = event
            && entry.tool.is_none()
        {
            break;
        }
    }
    let entries = env.log_entries(cx);
    let summary: Vec<(Option<&str>, Option<&str>, bool)> = entries
        .iter()
        .map(|entry| {
            (
                entry.tool.as_deref(),
                entry.error.as_deref(),
                entry.flags.refused,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (Some("get_context"), None, false),
            (
                Some("report_outcome"),
                Some("report_outcome is for workflow steps"),
                true
            ),
            (
                Some("no_such_tool"),
                Some("unknown tool `no_such_tool`; call tools/list"),
                true
            ),
            (None, Some("unknown token"), true),
        ]
    );
    for entry in &entries[..3] {
        assert_eq!(entry.session.id, "c-1");
        assert_eq!(entry.session.label, "c-1");
    }
    // No entry holds a token.
    let written = serde_json::to_string(&entries).unwrap();
    assert!(!written.contains(&token) && !written.contains(&wrong));
    // The log file has them too.
    let file = fs::read_to_string(env.base.join("data").join("mcp").join("log.jsonl")).unwrap();
    assert_eq!(file.lines().count(), 4);
}

#[gpui::test]
async fn server_seams_render_configs_and_attribute_writes(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let socket = env.socket(cx);
    let extras = env.launch_chat(cx, "c-1", Some("t-1")).unwrap();
    let launch_dir = env.base.join("runtime").join("c-1");
    assert_eq!(
        extras.args,
        vec![
            "--mcp-config".to_string(),
            launch_dir
                .join(CHAT_CONFIG_FILE)
                .to_string_lossy()
                .into_owned()
        ]
    );
    assert_eq!(extras.files.len(), 1);
    assert_eq!(extras.files[0].0, CHAT_CONFIG_FILE);
    let config: Value = serde_json::from_str(&extras.files[0].1).unwrap();
    let server = &config["mcpServers"]["bongos"];
    assert_eq!(server["command"], "/opt/bongos/bin/bongos");
    assert_eq!(server["args"], json!(["--mcp-bridge"]));
    assert_eq!(server["env"][SOCKET_ENV], socket.to_string_lossy().as_ref());
    assert!(extras.guard.is_some());

    let node = env.launch_node(cx, "run-7", "t-2").unwrap();
    assert!(node.args.is_empty() && node.env.is_empty() && node.guard.is_some());
    let (node_socket, node_token) = reach(&node.config);
    assert_eq!(node_socket, socket);

    let (_, chat_token) = chat_reach(&extras);
    let (chat, step) = env.service.read_with(cx, |service, _| {
        let registry = service.registry();
        (
            registry.lookup(&chat_token).unwrap(),
            registry.lookup(&node_token).unwrap(),
        )
    });
    assert_eq!(
        chat.kind,
        SessionKind::Chat {
            chat_id: "c-1".into()
        }
    );
    assert_eq!(
        (chat.project.as_deref(), chat.task.as_deref()),
        (Some("alpha"), Some("t-1"))
    );
    assert_eq!(
        step.kind,
        SessionKind::Step {
            run: "run-7".into(),
            node: "work#1".into(),
            workflow: "ship".into(),
            scope: bongos_mcp_model::Scope::Task,
            own_subtree_edits: false,
        }
    );
    assert_eq!(
        (step.project.as_deref(), step.task.as_deref()),
        (Some("alpha"), Some("t-2"))
    );

    // Writes are attributed to the chat by name and to the workflow with its run and step.
    let host = env
        .service
        .read_with(cx, |service, _| service.tool_host().cloned())
        .unwrap();
    let mut named = chat;
    named.label = "Fix the login".into();
    let (chat_author, step_author) = host.read_with(cx, |host, _| {
        (
            host.write_context(&named).author,
            host.write_context(&step).author,
        )
    });
    assert_eq!(chat_author.kind(), AuthorKind::Agent);
    assert_eq!(chat_author.name, "Fix the login");
    assert_eq!(chat_author.chat.as_deref(), Some("c-1"));
    assert_eq!(step_author.kind(), AuthorKind::Workflow);
    assert_eq!(step_author.name, "ship");
    assert_eq!(step_author.run.as_deref(), Some("run-7"));
    assert_eq!(step_author.step.as_deref(), Some("work#1"));
}

#[gpui::test]
async fn headless_server_socket_serves_the_tool_list(cx: &mut TestAppContext) {
    // The engine host's server, built from this crate alone (no UI crate): a node of a run
    // connects to the socket and lists the tools.
    let env = Env::new(cx, true, true).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let output = env.launch_node(cx, "run-1", "t-1").unwrap();
    let (socket, token) = reach(&output.config);
    let reply = off_thread(move || {
        let mut client = Client::connect(&socket, &token, false).unwrap();
        client.initialize();
        client.request("tools/list", json!({}))
    })
    .await;
    let names: Vec<&str> = reply["result"]["tools"]
        .as_array()
        .expect("a tool list")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"report_outcome"), "{reply}");
    assert!(
        names.len() >= 2
            && names
                .iter()
                .all(|name| TOOLS.iter().any(|spec| spec.name == *name)),
        "{reply}"
    );
    drop(output);
}

#[gpui::test]
async fn server_engine_host_node_reports_to_its_own_engine(cx: &mut TestAppContext) {
    // The engine host's server: no chat seam, a memory-only log, and the host's own engine.
    let env = Env::new(cx, true, true).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    cx.update(|cx| {
        cx.set_global(WorkflowEngine::new(LayerDirs::default()));
        assert!(!bongos_chat_engine::has_launch_extras(cx));
    });
    assert_eq!(*env.node_slot.lock(), vec![true]);
    let socket = env.socket(cx);
    assert_eq!(
        socket.file_name().unwrap().to_str().unwrap(),
        host_socket_file_name(std::process::id())
    );
    // The host launches a node of a run its engine does not hold (it finished and was unloaded):
    // the real engine refuses the report, and the refusal is the tool's answer.
    let output = env.launch_node(cx, "run-9", "t-1").unwrap();
    let (node_socket, token) = reach(&output.config);
    assert_eq!(node_socket, socket);
    let answers = off_thread(move || {
        let mut client = Client::connect(&node_socket, &token, false).unwrap();
        client.initialize();
        (
            client.call(
                "report_outcome",
                json!({ "kind": "document", "path": "report.md" }),
            ),
            client.call("report_outcome", json!({ "kind": "none" })),
        )
    })
    .await;
    assert_eq!(answers.0.unwrap_err(), "No run run-9 is loaded.");
    let none_refusal = answers.1.unwrap_err();
    assert!(none_refusal.contains("run-9"), "{none_refusal}");
    let entries = env.log_entries(cx);
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| {
        entry.tool.as_deref() == Some("report_outcome")
            && entry.session.id == "run-9/work#1"
            && entry.error.is_some()
    }));
    env.service.read_with(cx, |service, _| {
        assert!(service.log().unwrap().is_memory_only());
    });
    // No log file is written by the engine host.
    assert!(!env.base.join("data").join("mcp").join("log.jsonl").exists());
    drop(output);
}

#[test]
fn node_identity_follows_the_workflows_mcp_scope() {
    let info = |scope| NodeLaunchInfo {
        run: "run-1".to_string(),
        node: NodeKey::new("work", 1),
        workflow: "ship".to_string(),
        task: "t-1".to_string(),
        project: Some(PathBuf::from("/p/files")),
        mcp_scope: PathBuf::from("/p/files/t-1"),
        scope,
        own_subtree_edits: false,
        try_dir: PathBuf::from("/p/tries"),
    };
    let scope_of = |scope| match node_identity(&info(scope)).kind {
        SessionKind::Step { scope, .. } => scope,
        other => panic!("not a step session: {other:?}"),
    };
    assert_eq!(scope_of(bongos_workflow_model::McpScope::Task), Scope::Task);
    assert_eq!(
        scope_of(bongos_workflow_model::McpScope::Project),
        Scope::Project
    );
}

#[gpui::test]
async fn server_manual_token_is_minted_again_when_its_file_is_unusable(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let file = env.base.join("data").join("mcp").join(MANUAL_TOKEN_FILE);
    let token = |cx: &mut TestAppContext| {
        env.service
            .update(cx, |service, _| service.manual_token())
            .unwrap()
            .expose_secret()
            .to_string()
    };
    let first = token(cx);
    // The file is gone: a restart drops the cached token and mints another, with a file.
    fs::remove_file(&file).unwrap();
    env.service.update(cx, |service, cx| service.restart(cx));
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let second = token(cx);
    assert_ne!(first, second);
    assert_eq!(fs::read_to_string(&file).unwrap().trim(), second);
    // A file that is not 64 hex digits is not adopted.
    fs::write(&file, "not-a-token\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    env.service.update(cx, |service, cx| {
        service.manual = None;
        service.restart(cx)
    });
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let third = token(cx);
    assert_eq!(third.len(), 64);
    assert_eq!(fs::read_to_string(&file).unwrap().trim(), third);
    // A file open to others is not adopted either, and the new one is private.
    fs::write(&file, format!("{}\n", "a".repeat(64))).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    env.service.update(cx, |service, cx| {
        service.manual = None;
        service.restart(cx)
    });
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    let fourth = token(cx);
    assert_ne!(fourth, "a".repeat(64));
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[gpui::test]
async fn server_stop_reports_the_status(cx: &mut TestAppContext) {
    let env = Env::new(cx, true, false).await;
    env.status_becomes(cx, ServerStatus::Up { clients: 0 })
        .await;
    env.service.update(cx, |service, cx| service.stop(cx));
    assert_eq!(
        env.status(cx),
        ServerStatus::Down {
            reason: SERVER_STOPPED.to_string()
        }
    );
}

struct FakeSessions(Vec<String>);

impl ChatSessions for FakeSessions {
    fn task_id(&self, _: &str, _: &App) -> Option<String> {
        None
    }

    fn running_ids(&self, _: &App) -> Vec<String> {
        self.0.clone()
    }

    fn observe(&self, _: Box<dyn Fn(&str, bool, &mut App) + 'static>, _: &mut App) -> Subscription {
        Subscription::new(|| {})
    }
}

#[gpui::test]
fn running_chats_without_chat_sessions_is_no_session(cx: &mut TestAppContext) {
    cx.update(|cx| assert!(running_chats(cx).is_none()));
}

#[gpui::test]
fn running_chats_reads_the_installed_chat_sessions(cx: &mut TestAppContext) {
    cx.update(|cx| {
        bongos_chat_engine::sessions::set_global(
            Arc::new(FakeSessions(vec!["chat-1".to_string()])),
            cx,
        );
        let (_, live) = running_chats(cx).expect("sessions are installed");
        assert_eq!(live, HashSet::from(["chat-1".to_string()]));
    });
}
