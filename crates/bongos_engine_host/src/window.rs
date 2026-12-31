//! A window opening projects as the first process (the writer, serving the project's socket while
//! lanes are on) or as a later one (a client of the writer, reading the store itself and sending
//! every write through the socket). [`install_window`] makes the app's projects open this way.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{ClientKind, StateEvent};
use bongos_work::{OpenedProject, ProjectOpening};
use bongos_workflow::{WorkflowEngine, WorkflowEvent};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, BorrowAppContext as _, Global};
use parking_lot::Mutex;
use settings::SettingsStore;

use crate::access::{EngineAccess, EngineAccesses};
use crate::attach::{OpenedState, open_state};
use crate::client::{ClientOptions, HostClient};
use crate::handover::{EngineRuns, HandoverTimes, install_handovers};
use crate::protocol::{HostEvent, HostMode, HostTopic};
use crate::server::{EngineServer, HostNotifications};
use crate::writer_host::{WriterHost, WriterOptions};

/// What a window needs to host or attach to a project.
#[derive(Clone)]
pub struct WindowHosting {
    pub bongos_version: String,
    /// The log a client names when the writer does not answer.
    pub log: PathBuf,
    /// Where the sockets go: [`crate::default_hosts_dir`] outside tests.
    pub hosts_dir: PathBuf,
    /// Whether `lanes.enabled` is on: while it is, the writer serves its socket.
    pub lanes_enabled: Rc<dyn Fn(&App) -> bool>,
    /// The handover's timeouts from the lanes settings.
    pub handover_times: Rc<dyn Fn(&App) -> HandoverTimes>,
}

/// The projects this window holds the writer of, announced in `host.json` and served on their
/// sockets while lanes are on.
#[derive(Default)]
pub struct WriterHosts(pub(crate) Vec<WriterHost>);

impl Global for WriterHosts {}

impl WriterHosts {
    /// Sends `event` to every client of every project this process serves.
    pub fn broadcast(event: &HostEvent, cx: &App) {
        let Some(hosts) = cx.try_global::<Self>() else {
            return;
        };
        for host in &hosts.0 {
            if let Some(server) = host.server() {
                server.broadcast(event);
            }
        }
    }

    pub fn hosts(&self) -> &[WriterHost] {
        &self.0
    }

    /// The notification side of every project this process serves.
    pub fn notifications(cx: &App) -> Vec<HostNotifications> {
        cx.try_global::<Self>().map_or_else(Vec::new, |hosts| {
            hosts
                .0
                .iter()
                .filter_map(WriterHost::server)
                .map(EngineServer::notifications)
                .collect()
        })
    }
}

type ReceivedHook = Rc<dyn Fn(bongos_notify_model::Event, &mut App)>;

/// The notification events this process's clients hear from their writers, handed to the hooks
/// on the main thread.
#[derive(Default)]
struct ReceivedNotifications {
    hooks: Vec<ReceivedHook>,
    sender: Option<mpsc::UnboundedSender<bongos_notify_model::Event>>,
}

impl Global for ReceivedNotifications {}

impl HostNotifications {
    /// Calls `hook` on the main thread for every notification event a client of this process
    /// hears from a writer elsewhere (a window attached to an engine host), from now on.
    pub fn observe_received(
        cx: &mut App,
        hook: impl Fn(bongos_notify_model::Event, &mut App) + 'static,
    ) {
        cx.default_global::<ReceivedNotifications>()
            .hooks
            .push(Rc::new(hook));
    }
}

/// Where a client's event loop sends the notification events it hears.
pub(crate) fn received_sender(cx: &mut App) -> mpsc::UnboundedSender<bongos_notify_model::Event> {
    if let Some(sender) = cx
        .try_global::<ReceivedNotifications>()
        .and_then(|received| received.sender.clone())
    {
        return sender;
    }
    let (sender, mut receiver) = mpsc::unbounded();
    cx.default_global::<ReceivedNotifications>().sender = Some(sender.clone());
    cx.spawn(async move |cx| {
        while let Some(event) = receiver.next().await {
            cx.update(|cx| {
                let hooks = cx
                    .try_global::<ReceivedNotifications>()
                    .map(|received| received.hooks.clone())
                    .unwrap_or_default();
                for hook in hooks {
                    hook(event.clone(), cx);
                }
            });
        }
    })
    .detach();
    sender
}

/// Hands a `Notify` a client heard to the received hooks; true when `event` was one.
pub(crate) fn pass_on_notify(
    event: &HostEvent,
    notify: &mpsc::UnboundedSender<bongos_notify_model::Event>,
) -> bool {
    match event {
        HostEvent::Notify { event } => {
            notify.unbounded_send(event.clone()).ok();
            true
        }
        _ => false,
    }
}

/// Makes every project this process opens from now on open through the engine host's rules.
/// Call before `bongos_work::init` opens the first project, so every project opens this way.
pub fn install_window(hosting: WindowHosting, cx: &mut App) {
    let clients: Arc<Mutex<HashMap<String, HostClient>>> = Arc::default();
    let executor = cx.background_executor().clone();
    let mut options = ClientOptions::new(
        ClientKind::Window,
        hosting.bongos_version.clone(),
        hosting.log.clone(),
    );
    options.moving_timeout = (hosting.handover_times)(cx).start_timeout;
    // An engine host that asks for this window's writer gets it (the handover).
    install_handovers(
        Rc::new(EngineRuns),
        hosting.handover_times.clone(),
        options.clone(),
        cx,
    );
    let project_hooks = bongos_project_repo::project_hooks(cx).unwrap_or_default();
    let opener_clients = clients.clone();
    let notify = received_sender(cx);
    let opener = Arc::new(
        move |location: &bongos_project_repo::Location| -> Result<_> {
            match open_state(location, &project_hooks, options.clone(), executor.clone())? {
                OpenedState::Writer(writer) => Ok(OpenedProject::Writer(writer)),
                OpenedState::Client { client, reader, .. } => {
                    let events =
                        client.subscribe(Some(vec![HostTopic::State, HostTopic::Notifications]))?;
                    let changes = state_changes(events, notify.clone(), &executor);
                    opener_clients
                        .lock()
                        .insert(location.id.clone(), client.clone());
                    Ok(OpenedProject::Client {
                        reader,
                        sink: Arc::new(client),
                        changes: Some(changes),
                    })
                }
            }
        },
    );
    let served_hosting = hosting.clone();
    let closed_clients = clients.clone();
    let served = Rc::new(
        move |loaded: &Arc<bongos_project_repo::LoadedProject>, cx: &mut App| {
            serve(&served_hosting, &clients, loaded.repo(), cx);
        },
    );
    ProjectOpening::install(opener, Some(served), cx);
    ProjectOpening::install_closed(
        Rc::new(move |id: &str, cx: &mut App| unserve(&closed_clients, id, cx)),
        cx,
    );
    // The writer serves its socket only while lanes are on.
    cx.observe_global::<SettingsStore>(move |cx| {
        if cx.has_global::<WriterHosts>() {
            set_serving((hosting.lanes_enabled)(cx), cx);
        }
    })
    .detach();
    broadcast_runs(cx);
}

/// Sends every change of a run to the clients of the projects this process serves.
pub(crate) fn broadcast_runs(cx: &mut App) {
    WorkflowEngine::observe(cx, |event, cx| {
        let WorkflowEvent::Changed {
            run,
            task_id,
            state,
        } = event;
        WriterHosts::broadcast(
            &HostEvent::RunChanged {
                run: run.clone(),
                subject: task_id.clone(),
                lifecycle: format!("{state:?}"),
            },
            cx,
        );
    });
}

fn set_serving(serve: bool, cx: &mut App) {
    cx.update_global::<WriterHosts, _>(|hosts, cx| {
        for host in &mut hosts.0 {
            if let Err(error) = host.set_serving(serve, cx) {
                log::error!("the engine host socket: {error:#}");
            }
        }
    });
}

/// The state events of the writer as the project's own change events; its notification events go
/// to `notify`.
pub(crate) fn state_changes(
    mut events: mpsc::UnboundedReceiver<HostEvent>,
    notify: mpsc::UnboundedSender<bongos_notify_model::Event>,
    executor: &gpui::BackgroundExecutor,
) -> mpsc::UnboundedReceiver<StateEvent> {
    let (sender, receiver) = mpsc::unbounded();
    executor
        .spawn(async move {
            while let Some(event) = events.next().await {
                if pass_on_notify(&event, &notify) {
                    continue;
                }
                if let HostEvent::StateChanged {
                    generation,
                    task_ids,
                    namespaces,
                } = event
                {
                    let event = StateEvent::Changed {
                        generation,
                        task_ids,
                        namespaces,
                    };
                    if sender.unbounded_send(event).is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
    receiver
}

/// Runs once a project is served: the writer announces itself, a client points its writes at
/// the writer.
pub(crate) fn serve(
    hosting: &WindowHosting,
    clients: &Mutex<HashMap<String, HostClient>>,
    repo: &bongos_project_repo::ProjectRepo,
    cx: &mut App,
) {
    let id = repo.location().id.clone();
    let holds_writer = repo.state().and_then(|state| state.writer()).is_some();
    if holds_writer {
        let mut options =
            WriterOptions::window(&hosting.bongos_version, (hosting.lanes_enabled)(cx));
        options.hosts_dir = hosting.hosts_dir.clone();
        debug_assert_eq!(options.mode, HostMode::Window);
        match WriterHost::start(repo.clone(), options, cx) {
            Ok(host) => cx.default_global::<WriterHosts>().0.push(host),
            Err(error) => log::error!("announcing the engine host of {id}: {error:#}"),
        }
        let access = EngineAccess::Local(repo.clone());
        access.hook_up_checks(cx);
        EngineAccesses::set(id, access, cx);
    } else if let Some(client) = clients.lock().remove(&id) {
        let access = EngineAccess::Remote(client);
        access.hook_up_checks(cx);
        EngineAccesses::set(id, access, cx);
    }
}

/// Runs as the project `id` is closed here, before its writer is released: undoes [`serve`].
/// Its writer host is dropped (the socket closes and `host.json` no longer names this process),
/// its access is forgotten, and a client opened for it but never served goes.
pub(crate) fn unserve(clients: &Mutex<HashMap<String, HostClient>>, id: &str, cx: &mut App) {
    if cx.has_global::<WriterHosts>() {
        cx.global_mut::<WriterHosts>()
            .0
            .retain(|host| host.repo().location().id != id);
    }
    EngineAccesses::remove(id, cx);
    clients.lock().remove(id);
}
