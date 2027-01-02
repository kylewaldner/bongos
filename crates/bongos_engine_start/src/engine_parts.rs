//! The engine's parts, in the one order each kind of process starts them. A part is one engine
//! crate's start or one named wiring call. The window ([`EngineRole::Window`], the app) and the
//! engine host ([`EngineRole::Host`], `bongos --engine-host` and `bongos-headless`) both start
//! their engine through [`init`], each with its own [`order`].
//!
//! The core of a process (its database, settings, shell environment, network and the [`Fs`]
//! global) is set up by each binary before [`init`]. The window's views (and the crates a headless
//! binary never links) start after [`init`] returns, each view's init preceded by [`require`] of
//! the part its documentation says to call after. The two window setups that a later part's start
//! reads (what the window's languages and clients need before its work, and its chats before the
//! MCP server) are [`WindowInputs`] called at their part's place.

use std::sync::Arc;

use bongos_work::WorkDirs;
use fs::Fs;
use gpui::{App, Global};
use settings::Settings as _;

/// The kind of process an engine starts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineRole {
    /// The app, with its windows.
    Window,
    /// A process with no window that hosts a project's engine.
    Host,
}

/// Which kinds of process start a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartRole {
    Both,
    Window,
    Host,
}

/// The stage of an engine's start a part belongs to. Each order starts its groups in this order:
/// every part of a group before any part of a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PartGroup {
    /// The process's database, settings, shell environment, network and [`Fs`]. Each binary sets
    /// these up before [`init`]; no [`Part`] is in this group.
    Core,
    /// What starts before work: the approvals, the window's hosting and the inbox's engine.
    Services,
    /// The engines themselves.
    Engines,
    /// The wiring of one engine into another, after every engine has started.
    Extensions,
    /// The window's views, started by the app after [`init`]; no [`Part`] is in this group.
    Ui,
}

/// One part of the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// Watches the approvals of the open projects.
    ApprovalsWatch,
    /// The inbox's engine. A window starts it through its inbox crate (`bongos_inbox::init`
    /// starts the engine itself, with its views); a host starts the engine alone.
    InboxEngine,
    /// Work: the window's work crate (with its views) or the engine's.
    Work,
    Workflow,
    /// The MCP server: a window serves its agents, a host the nodes it launches.
    Mcp,
    Checks,
    Lanes,
    /// Notifications. A window also echoes them in its minibuffer, words presence by its focus and
    /// meets what an engine host forwards to it.
    Notify,
    /// Only a host forwards its notifications to the windows attached to it, and words presence
    /// by how many there are.
    NotifyHost,
    /// Only a headless engine sets up a hosted child.
    HostedSetup,
    Graph,
    Pools,
    GroupJobs,
    /// Only a window installs what its group branch commands run on.
    WorkSeams,
    /// Only a window makes the `land-group` built-in choose each leaf's checks from its project.
    LandingGroup,
    ProjectProfile,
    /// Only a runner (a host) caches the facts of its machine.
    CacheFacts,
    ProjectCheck,
    Unattended,
    Supervision,
    /// The supervision writer, told whether it runs in a window.
    SupervisionWriter,
    /// The hosted engine: the `github` host command and read mode.
    HostedEngine,
    EngineHost,
    Authority,
    /// Only a window attaches to or serves a project's host, before its projects open.
    WindowHosting,
    /// Only a window signs person approvals (none when started attachable, as an agent may drive
    /// it).
    ApprovalSigner,
    /// Only a window keeps the group records where its row chips read them.
    RecordsSink,
}

impl Part {
    /// Which kinds of process start this part.
    pub fn role(self) -> PartRole {
        match self {
            Part::NotifyHost | Part::HostedSetup | Part::CacheFacts => PartRole::Host,
            Part::WorkSeams
            | Part::LandingGroup
            | Part::WindowHosting
            | Part::ApprovalSigner
            | Part::RecordsSink => PartRole::Window,
            Part::ApprovalsWatch
            | Part::InboxEngine
            | Part::Work
            | Part::Workflow
            | Part::Mcp
            | Part::Checks
            | Part::Lanes
            | Part::Notify
            | Part::Graph
            | Part::Pools
            | Part::GroupJobs
            | Part::ProjectProfile
            | Part::ProjectCheck
            | Part::Unattended
            | Part::Supervision
            | Part::SupervisionWriter
            | Part::HostedEngine
            | Part::EngineHost
            | Part::Authority => PartRole::Both,
        }
    }

    /// The stage of the start this part belongs to.
    pub fn group(self) -> PartGroup {
        match self {
            Part::ApprovalsWatch
            | Part::ApprovalSigner
            | Part::WindowHosting
            | Part::InboxEngine => PartGroup::Services,
            Part::WorkSeams
            | Part::LandingGroup
            | Part::RecordsSink
            | Part::NotifyHost
            | Part::CacheFacts => PartGroup::Extensions,
            Part::Work
            | Part::Workflow
            | Part::Mcp
            | Part::Checks
            | Part::Lanes
            | Part::Notify
            | Part::HostedSetup
            | Part::Graph
            | Part::Pools
            | Part::GroupJobs
            | Part::ProjectProfile
            | Part::ProjectCheck
            | Part::Unattended
            | Part::Supervision
            | Part::SupervisionWriter
            | Part::HostedEngine
            | Part::EngineHost
            | Part::Authority => PartGroup::Engines,
        }
    }

    /// The parts this one needs started before it, in every order that holds both.
    pub fn requires(self) -> &'static [Part] {
        match self {
            // The inbox's start reads the work directories that work's start takes.
            Part::Work => &[Part::InboxEngine],
            // Unattended asserts the workflows' settings are registered.
            Part::Unattended => &[Part::Workflow],
            // The graph follows the lanes' setting from its start.
            Part::Graph => &[Part::Lanes],
            Part::NotifyHost => &[Part::Notify],
            Part::WorkSeams => &[Part::Work],
            Part::LandingGroup => &[Part::Checks],
            Part::RecordsSink => &[Part::GroupJobs],
            // The hosted engine serves what the lanes, pools, profile and supervision engines hold.
            Part::HostedEngine => &[
                Part::Lanes,
                Part::Pools,
                Part::ProjectProfile,
                Part::Supervision,
                Part::SupervisionWriter,
            ],
            _ => &[],
        }
    }
}

/// What a start says when `part` starts before `missing`, which it needs.
pub(crate) fn requirement_error(part: Part, missing: Part) -> String {
    format!("{part:?} needs {missing:?} started first")
}

/// Panics with `message` in a debug build; a release build logs it and goes on.
fn report(message: String) {
    if cfg!(debug_assertions) {
        panic!("{message}");
    }
    log::error!("{message}");
}

/// What a UI init says when it runs before `part`.
pub(crate) fn not_started_error(part: Part) -> String {
    format!("{part:?} is not started: call this after its part starts")
}

/// For a UI init whose documentation says "Call after" an engine part: reports (see [`report`]) if
/// `part` has not started.
pub fn require(part: Part, cx: &App) {
    if !started(cx).contains(&part) {
        report(not_started_error(part));
    }
}

const WINDOW_ORDER: &[Part] = &[
    Part::ApprovalsWatch,
    Part::ApprovalSigner,
    Part::WindowHosting,
    Part::InboxEngine,
    Part::Work,
    Part::Workflow,
    Part::Checks,
    Part::Lanes,
    Part::Notify,
    Part::Authority,
    Part::Mcp,
    Part::Graph,
    Part::Pools,
    Part::GroupJobs,
    Part::ProjectProfile,
    Part::ProjectCheck,
    Part::Unattended,
    Part::Supervision,
    Part::SupervisionWriter,
    Part::HostedEngine,
    Part::EngineHost,
    Part::WorkSeams,
    Part::LandingGroup,
    Part::RecordsSink,
];

const HOST_ORDER: &[Part] = &[
    Part::ApprovalsWatch,
    Part::InboxEngine,
    Part::Work,
    Part::Workflow,
    Part::Checks,
    Part::Lanes,
    Part::Notify,
    Part::Authority,
    Part::Mcp,
    Part::HostedSetup,
    Part::Graph,
    Part::Pools,
    Part::GroupJobs,
    Part::ProjectProfile,
    Part::ProjectCheck,
    Part::Unattended,
    Part::Supervision,
    Part::SupervisionWriter,
    Part::HostedEngine,
    Part::EngineHost,
    Part::NotifyHost,
    Part::CacheFacts,
];

/// The parts `role` starts, in order.
pub fn order(role: EngineRole) -> &'static [Part] {
    match role {
        EngineRole::Window => WINDOW_ORDER,
        EngineRole::Host => HOST_ORDER,
    }
}

/// What the parts of an engine start from.
pub struct EngineInputs {
    pub fs: Arc<dyn Fs>,
    pub work_dirs: WorkDirs,
    pub mcp: bongos_mcp::McpDirs,
    /// The project hooks the binary made before `bongos_approvals::init`; [`Part::ApprovalsWatch`]
    /// installs this very `Arc` as the process global.
    pub project_hooks: Arc<bongos_project_repo::ProjectHooks>,
    pub role: RoleInputs,
}

/// What only one kind of process gives its parts.
pub enum RoleInputs {
    Window(WindowInputs),
    Host(HostInputs),
}

impl RoleInputs {
    fn role(&self) -> EngineRole {
        match self {
            RoleInputs::Window(_) => EngineRole::Window,
            RoleInputs::Host(_) => EngineRole::Host,
        }
    }
}

/// The window's halves of its parts that live in crates a headless binary never links, made by
/// the app and called at their part's place.
pub struct WindowInputs {
    /// Whether the app was started attachable: then it signs no person approvals.
    pub attached: bool,
    /// What the window sets up right after [`Part::ApprovalSigner`] starts: its globals,
    /// clients, languages and node runtime, which the work setup and the views read.
    pub after_signer: Box<dyn FnOnce(&mut App)>,
    /// What the window sets up right after [`Part::Work`] starts and before [`Part::Workflow`]:
    /// its chats (which [`Part::Mcp`] reads when its server starts), the inbox seams and the
    /// project removal records, which register in the project hooks. The other views of work
    /// (prompts, builder, extensions, Linear, Slack, Notion, terminal) start after `init` returns.
    pub after_work: Box<dyn FnOnce(&mut App)>,
    /// The inbox with its views (`bongos_inbox::init`), for [`Part::InboxEngine`].
    pub inbox_view: Box<dyn FnOnce(bongos_inbox_engine::InboxDirs, Arc<dyn Fs>, &mut App)>,
    /// Work with its views (`bongos_work::init`), for [`Part::Work`].
    pub work_view: Box<dyn FnOnce(Arc<dyn Fs>, WorkDirs, &mut App)>,
    /// Installs the group branch commands' production seams, for [`Part::WorkSeams`].
    pub production_seams: Box<dyn FnOnce(&mut App)>,
    /// Sets where the group records go for the row chips (the cache lives in work's view crate),
    /// for [`Part::RecordsSink`].
    pub records_sink: Box<dyn FnOnce(&mut App)>,
    /// Echoes a notification line in the active window, for [`Part::Notify`].
    pub echo: Box<dyn Fn(&str, &mut App)>,
}

/// What only a host gives its parts: nothing yet.
pub struct HostInputs;

/// The parts this process started, in the order they started.
#[derive(Default)]
struct StartedParts(Vec<Part>);

impl Global for StartedParts {}

/// The parts this process started, in the order they started; empty before [`init`].
pub fn started(cx: &App) -> &[Part] {
    cx.try_global::<StartedParts>()
        .map_or(&[], |started| started.0.as_slice())
}

/// Starts the parts of the engine in the order of the role `inputs` are for.
pub fn init(inputs: EngineInputs, cx: &mut App) {
    let role = inputs.role.role();
    let mut bodies = Bodies::new(inputs);
    // Before any part, so the parts that register in the hooks find them.
    bongos_project_repo::set_project_hooks(bodies.project_hooks.clone(), cx);
    run(order(role), &mut |part, cx| bodies.start(part, cx), cx);
    log::info!("{}", started_line(role, order(role)));
}

/// The line [`init`] logs after the parts start: `engine parts (<role>): a, b, c`, the role as
/// `window` or `host` and the parts by their names, in start order. An engine host's log file is
/// set up only after its engine started (it reads the lanes' settings), so the host logs the line
/// again when its log opens.
pub fn started_line(role: EngineRole, parts: &[Part]) -> String {
    let role = match role {
        EngineRole::Window => "window",
        EngineRole::Host => "host",
    };
    let names: Vec<String> = parts.iter().map(|part| format!("{part:?}")).collect();
    format!("engine parts ({role}): {}", names.join(", "))
}

/// Records and starts each of `parts` in turn.
pub(crate) fn run(parts: &[Part], start: &mut dyn FnMut(Part, &mut App), cx: &mut App) {
    for &part in parts {
        for &needed in part.requires() {
            if parts.contains(&needed) && !started(cx).contains(&needed) {
                report(requirement_error(part, needed));
            }
        }
        cx.default_global::<StartedParts>().0.push(part);
        start(part, cx);
    }
}

/// The inputs of the parts not started yet.
struct Bodies {
    fs: Arc<dyn Fs>,
    work_dirs: Option<WorkDirs>,
    mcp: Option<bongos_mcp::McpDirs>,
    project_hooks: Arc<bongos_project_repo::ProjectHooks>,
    window: Option<WindowParts>,
}

/// The window's inputs, each taken by the part that uses it.
pub(crate) struct WindowParts {
    attached: bool,
    after_signer: Option<Box<dyn FnOnce(&mut App)>>,
    after_work: Option<Box<dyn FnOnce(&mut App)>>,
    inbox_view: Option<Box<dyn FnOnce(bongos_inbox_engine::InboxDirs, Arc<dyn Fs>, &mut App)>>,
    work_view: Option<Box<dyn FnOnce(Arc<dyn Fs>, WorkDirs, &mut App)>>,
    production_seams: Option<Box<dyn FnOnce(&mut App)>>,
    records_sink: Option<Box<dyn FnOnce(&mut App)>>,
    echo: Option<Box<dyn Fn(&str, &mut App)>>,
}

impl WindowParts {
    pub(crate) fn new(window: WindowInputs) -> Self {
        Self {
            attached: window.attached,
            after_signer: Some(window.after_signer),
            after_work: Some(window.after_work),
            inbox_view: Some(window.inbox_view),
            work_view: Some(window.work_view),
            production_seams: Some(window.production_seams),
            records_sink: Some(window.records_sink),
            echo: Some(window.echo),
        }
    }

    /// Runs what the window sets up right after `part` started: its signer setup after
    /// [`Part::ApprovalSigner`], its work setup after [`Part::Work`], once each.
    pub(crate) fn run_after(&mut self, part: Part, cx: &mut App) {
        let after = match part {
            Part::ApprovalSigner => self.after_signer.take().expect("one signer start"),
            Part::Work => self.after_work.take().expect("one work start"),
            _ => return,
        };
        after(cx);
    }
}

impl Bodies {
    fn new(inputs: EngineInputs) -> Self {
        let EngineInputs {
            fs,
            work_dirs,
            mcp,
            project_hooks,
            role,
        } = inputs;
        let window = match role {
            RoleInputs::Window(window) => Some(WindowParts::new(window)),
            RoleInputs::Host(HostInputs) => None,
        };
        Self {
            fs,
            work_dirs: Some(work_dirs),
            mcp: Some(mcp),
            project_hooks,
            window,
        }
    }

    fn is_window(&self) -> bool {
        self.window.is_some()
    }

    /// The window's inputs; only a window part or a window half asks for them.
    fn window(&mut self, part: Part) -> &mut WindowParts {
        match self.window.as_mut() {
            Some(window) => window,
            None => panic!("{part:?} has a window body, and this is not a window"),
        }
    }

    fn start(&mut self, part: Part, cx: &mut App) {
        match part {
            Part::ApprovalsWatch => {
                bongos_project_repo::set_project_hooks(self.project_hooks.clone(), cx);
                bongos_approvals::watch(cx);
            }
            Part::ApprovalSigner => {
                if self.window(part).attached {
                    bongos_approvals::window::init_attached(cx);
                } else {
                    bongos_approvals::window::init_window(&self.project_hooks, cx);
                }
                self.window(part).run_after(part, cx);
            }
            Part::WindowHosting => bongos_engine_host::install_window(window_hosting(cx), cx),
            Part::InboxEngine => {
                let root = &self
                    .work_dirs
                    .as_ref()
                    .expect("the inbox starts before work")
                    .root;
                let dirs = bongos_inbox_engine::InboxDirs::new(root);
                if self.is_window() {
                    let fs = self.fs.clone();
                    let view = self
                        .window(part)
                        .inbox_view
                        .take()
                        .expect("one inbox start");
                    view(dirs, fs, cx);
                } else {
                    // The headless engine runs the refreshes of a remote authority's cache, which
                    // deliver the remote inbox items into this maildir.
                    bongos_inbox_engine::init_engine(dirs, &self.project_hooks, cx);
                }
            }
            Part::Work => {
                let dirs = self.work_dirs.take().expect("one work start");
                let fs = self.fs.clone();
                if self.is_window() {
                    let view = self.window(part).work_view.take().expect("one work start");
                    view(fs, dirs, cx);
                    self.window(part).run_after(part, cx);
                } else {
                    bongos_work::init(fs, dirs, cx);
                }
            }
            Part::Workflow => bongos_workflow::init(cx),
            Part::Mcp => {
                let dirs = self.mcp.take().expect("one MCP start");
                start_mcp(dirs, self.is_window(), cx);
            }
            Part::Checks => bongos_checks::init(cx),
            Part::Lanes => bongos_lanes::init(cx),
            Part::Notify => {
                bongos_notify::init(cx);
                if self.is_window() {
                    let echo = self.window(part).echo.take().expect("one notify start");
                    bongos_notify::set_echo(cx, echo);
                    bongos_notify::set_presence_provider(
                        cx,
                        Box::new(|cx| bongos_notify::Presence::Window {
                            focused: cx.active_window().is_some(),
                        }),
                    );
                    // What an engine host forwards to this window meets the window's own focus
                    // rule here.
                    bongos_engine_host::HostNotifications::observe_received(cx, |event, cx| {
                        bongos_notify::receive_forwarded(event, cx)
                    });
                }
            }
            Part::NotifyHost => {
                bongos_notify::set_presence_provider(
                    cx,
                    Box::new(|cx| bongos_notify::Presence::Host {
                        window_clients: bongos_engine_host::WriterHosts::notifications(cx)
                            .iter()
                            .map(bongos_engine_host::HostNotifications::window_clients)
                            .sum(),
                    }),
                );
                bongos_notify::set_forwarder(
                    cx,
                    Box::new(|event, cx| {
                        for notifications in bongos_engine_host::WriterHosts::notifications(cx) {
                            notifications.broadcast(event.clone());
                        }
                    }),
                );
            }
            Part::HostedSetup => bongos_hosted_setup::init(cx),
            Part::Graph => bongos_graph::init(cx),
            Part::Pools => bongos_pools::init(cx),
            Part::GroupJobs => bongos_lanes::group_jobs::init(cx),
            Part::WorkSeams => {
                let seams = self
                    .window(part)
                    .production_seams
                    .take()
                    .expect("one seams start");
                seams(cx);
            }
            Part::LandingGroup => bongos_checks::landing_group::install(cx),
            Part::RecordsSink => {
                let sink = self.window(part).records_sink.take().expect("one sink");
                sink(cx);
            }
            Part::ProjectProfile => bongos_project_profile::init(cx),
            Part::CacheFacts => crate::cache_facts::init(cx),
            Part::ProjectCheck => crate::project_check::init(cx),
            Part::Unattended => bongos_unattended::init(cx),
            Part::Supervision => bongos_supervision::init(cx),
            Part::SupervisionWriter => bongos_supervision::init_writer(
                self.is_window(),
                Arc::new(bongos_core::time::SystemClock),
                cx,
            ),
            Part::HostedEngine => bongos_hosted_engine::init(cx),
            Part::EngineHost => bongos_engine_host::init(cx),
            Part::Authority => {
                // The returned context is dropped on purpose: the settings observer `init`
                // installed owns it, and nothing else needs it.
                bongos_authority::init(self.project_hooks.clone(), cx);
            }
        }
    }
}

/// Registers the MCP settings and installs the server: a window serves its agents (a chat seam
/// and a call log); a host's nodes reach its own `mcp-host-<pid>.sock`, so their outcome reports
/// go to the engine that runs them, with no chat seam and a memory-only log.
fn start_mcp(dirs: bongos_mcp::McpDirs, window: bool, cx: &mut App) {
    bongos_mcp::start(dirs, !window, cx);
}

/// How a window attaches to or serves a project's host: the first process to open a project holds
/// its writer (and serves its socket while lanes are on), a later one attaches to it.
fn window_hosting(cx: &App) -> bongos_engine_host::WindowHosting {
    bongos_engine_host::WindowHosting {
        bongos_version: release_channel::AppVersion::global(cx).to_string(),
        log: paths::log_file().clone(),
        hosts_dir: bongos_engine_host::default_hosts_dir(),
        lanes_enabled: std::rc::Rc::new(|cx| bongos_lanes::LanesSettings::get_global(cx).enabled),
        handover_times: std::rc::Rc::new(|cx| {
            let host = &bongos_lanes::LanesSettings::get_global(cx).host;
            bongos_engine_host::HandoverTimes {
                start_timeout: host.start_timeout,
                handover_timeout: host.handover_timeout,
            }
        }),
    }
}
