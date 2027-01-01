//! `bongos --engine-host <project id>`: a process with no window that hosts the workflow engine
//! of one project. It starts only the parts the engine needs, so it runs without a display. It
//! takes the project's writer (from a window that holds it, by a handover; it exits at once when
//! another engine host holds it), serves the project's socket in host mode, runs the lanes'
//! dispatcher, logs to `<logs>/engine-host-<12 hex>.log`, and exits once idle for
//! `lanes.host.idle_exit_seconds`.
//!
//! With `--read <name> [args...]` the same headless start runs one read mode instead (see
//! [`bongos_engine_host::ReadModes`]): it opens the project's store for reading only, never as
//! the writer, prints what the mode returns on stdout and exits. Exit codes: 0 done, 1 a setting
//! is off or the project cannot be read, 2 no read mode of that name is registered.
//!
//! `bongos --engine-host --checkout <path>` starts the same host from a checkout of the project's
//! repository instead of a project id (see [`run_checkout`]). It exits with
//! [`checkout::NOT_READY_EXIT_CODE`] (3), one line per missing thing on standard error, when the
//! project cannot run under the authority its checkout's `main` names.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{process, rc::Rc, sync::Arc};

use anyhow::anyhow;
use bongos_engine_host::checkout::{
    self, CheckoutExit, CheckoutRequest, GitCheckoutReader, GitRemoteProbe, REMOTE_PROBE_TIMEOUT,
    RunnerProfile, prepare_checkout,
};
use bongos_engine_host::{
    ClientOptions, EngineHostProcess, HostProcessOptions, ReadExit, ReadModes, ReadProject,
    host_log_path, is_newer_schema_refusal, take_host_writer,
};
use bongos_engine_protocol::exit::ExitClass;
use bongos_lanes::LanesSettings;
use bongos_net::ProxySettings;
use bongos_project_repo::{
    AuthoritySettings, ClientKind, Git, Location, RepositoryLocations, StateApplyHooks, StateStore,
    StateWriter,
};
use bongos_shell_env::{
    CaptureDriver, EnvSink, LoginShellDriver, ProcessEnv, ServiceHooks, StartEnv,
};
use bongos_work::{OpenedProject, ProjectOpening};
use fs::{Fs, RealFs};
use gpui::{App, Task, UpdateGlobal as _};
use gpui_tokio::Tokio;
use http_client::HttpClient;
use parking_lot::Mutex;
use release_channel::{AppCommitSha, AppVersion};
use reqwest_client::ReqwestClient;
use settings::{Settings, SettingsStore};
use util::rotating_log::RotatingLogFile;

/// The name of the program that runs the engine host, as its messages name it.
static PROGRAM: OnceLock<String> = OnceLock::new();

fn program() -> &'static str {
    PROGRAM.get().map_or("bongos", String::as_str)
}

/// The message naming the first setting the engine host needs that is off.
fn first_setting_off(cx: &App) -> Option<&'static str> {
    if !bongos_work::WorkSettings::get_global(cx).enabled {
        Some("work is off (work.enabled)")
    } else if !bongos_project_repo::ProjectRepositorySettings::get_global(cx).enabled {
        Some("project repositories are off (project_repository.enabled)")
    } else if !bongos_workflow::WorkflowsSettings::get_global(cx).enabled {
        Some("workflows are off (workflows.enabled)")
    } else if !LanesSettings::get_global(cx).enabled {
        Some("lanes are off (lanes.enabled)")
    } else {
        None
    }
}

/// The message naming the first setting a read mode needs that is off: the lanes' own settings
/// are checked by the command line and by the features whose modes these are.
fn first_read_setting_off(cx: &App) -> Option<&'static str> {
    if !bongos_work::WorkSettings::get_global(cx).enabled {
        Some("work is off (work.enabled)")
    } else if !bongos_project_repo::ProjectRepositorySettings::get_global(cx).enabled {
        Some("project repositories are off (project_repository.enabled)")
    } else {
        None
    }
}

/// What this process does once its engine is initialized.
pub enum Mode {
    Host,
    /// Exit 0 once the engine is initialized and every setting it needs is on.
    Probe,
    /// Run the read mode named first, with the arguments after it.
    Read(Vec<String>),
}

/// How the process ends early: its exit code and the line it prints on stderr.
#[derive(Debug)]
pub struct Exit {
    pub(crate) code: i32,
    pub(crate) message: String,
}

impl Exit {
    fn new(class: ExitClass, message: impl std::fmt::Display) -> Self {
        Self {
            code: class.code(),
            message: format!("{} engine host: {message}", program()),
        }
    }

    pub(crate) fn exit(self) -> ! {
        eprintln!("{}", self.message);
        process::exit(self.code)
    }
}

/// How the host ends when it is refused the writer. A state written by a newer bongos exits 1 at
/// once, with the message alone. Started from a checkout, another engine on the same checkout is
/// a thing this one lacks to run, like the rest of the checkout's readiness (exit 3).
pub(crate) fn refusal(from_checkout: bool, message: String) -> Exit {
    let class = if is_newer_schema_refusal(&message) {
        ExitClass::Refused
    } else if from_checkout {
        ExitClass::HostStart
    } else {
        ExitClass::Refused
    };
    Exit::new(class, message)
}

fn fail(class: ExitClass, message: impl std::fmt::Display) -> ! {
    Exit::new(class, message).exit()
}

/// What the process goes on to do once its settings are checked.
pub(crate) enum Started {
    /// The probe: every setting the engine host needs is on.
    Ready,
    /// Become the engine host of the project.
    Host,
    /// The read mode runs; the task ends with what it prints.
    Read(Task<anyhow::Result<String>>),
}

/// Reads the user settings file once; a missing file counts as empty.
pub(crate) fn load_user_settings(cx: &mut App) {
    if let Err(exit) = load_user_settings_from(paths::settings_file(), cx) {
        exit.exit();
    }
}

/// The user settings layer of a runner engine: the selected profile's `[runner.settings]` table.
/// No settings file of the machine is read.
pub(crate) fn load_runner_settings(runner: &RunnerProfile, cx: &mut App) -> Result<(), Exit> {
    let origin = format!("the runner settings of profile {}", runner.name);
    apply_user_settings(&runner.settings_json, Path::new(&origin), cx)
}

/// Loads the user settings layer once and returns the file Slack re-reads: the settings file at
/// `user_file` (a missing one counts as empty), or, for a runner engine, the selected profile's
/// table, with `user_file` never read.
pub(crate) fn load_settings_layer(
    runner: Option<&RunnerProfile>,
    user_file: &Path,
    state_dir: &Path,
    cx: &mut App,
) -> Result<PathBuf, Exit> {
    match runner {
        Some(runner) => {
            load_runner_settings(runner, cx)?;
            runner_settings_file(runner, state_dir)
        }
        None => {
            load_user_settings_from(user_file, cx)?;
            Ok(user_file.to_path_buf())
        }
    }
}

/// The file Slack re-reads its settings from under a runner label: the selected table, written
/// to the state directory, so that the machine's own settings file is never read.
fn runner_settings_file(runner: &RunnerProfile, state_dir: &Path) -> Result<PathBuf, Exit> {
    let path = state_dir.join("runner-settings.json");
    std::fs::write(&path, &runner.settings_json).map_err(|error| {
        Exit::new(
            ExitClass::Refused,
            format!("cannot write {}: {error}", path.display()),
        )
    })?;
    Ok(path)
}

/// Reads the user settings file at `path` once; a missing file counts as empty.
pub fn load_user_settings_from(path: &Path, cx: &mut App) -> Result<(), Exit> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_string(),
        Err(error) => {
            return Err(Exit::new(
                ExitClass::Refused,
                format!("cannot read {}: {error}", path.display()),
            ));
        }
    };
    apply_user_settings(&text, path, cx)
}

/// Starts the shell environment service of a host, so the nodes it launches get the login
/// shell's PATH. The probe and the read modes start none: they exit before a node could run.
/// Call once the user settings are loaded. A failed capture is logged by the service and
/// leaves the environment the process was started with.
pub fn init_shell_environment(
    mode: &Mode,
    start: StartEnv,
    driver: Arc<dyn CaptureDriver>,
    sink: Arc<dyn EnvSink>,
    hooks: ServiceHooks,
    cx: &mut App,
) {
    if matches!(mode, Mode::Host) {
        bongos_shell_env::init_with(start, driver, sink, hooks, cx);
    }
}

/// Applies the text of the user settings file at `path`.
pub(crate) fn apply_user_settings(text: &str, path: &Path, cx: &mut App) -> Result<(), Exit> {
    let parsed = SettingsStore::update_global(cx, |store, cx| store.set_user_settings(text, cx));
    if let Err(error) = parsed.result() {
        return Err(Exit::new(
            ExitClass::Refused,
            format!("{}: {error:#}", path.display()),
        ));
    }
    Ok(())
}

/// The application's HTTP client, as every bongos process builds it: reqwest with the `proxy`
/// setting (else the environment's proxy) and `user_agent`, behind the guard that refuses Zed's
/// hosts. Needs the Tokio runtime ([`gpui_tokio::init`]) and the settings.
pub fn guarded_http_client(user_agent: &str, cx: &mut App) -> anyhow::Result<Arc<dyn HttpClient>> {
    let proxy_url = ProxySettings::get_global(cx).proxy_url();
    let http = {
        let _guard = Tokio::handle(cx).enter();
        ReqwestClient::proxy_and_user_agent(proxy_url, user_agent)?
    };
    Ok(Arc::new(bongos_net::GuardedHttpClient::new(Arc::new(http))))
}

/// Gives the engine host the window's HTTP client, built with `user_agent` (a client without
/// one is gpui's placeholder, over which Slack makes no request), and the Slack of an engine
/// host with its files in `slack_dir`: the `slack-read` and `slack-post` workflow steps, which
/// read `connection.toml` and the user settings file again before every try. Call once the user
/// settings are loaded.
#[cfg(test)]
pub(crate) fn init_network(user_agent: &str, slack_dir: PathBuf, cx: &mut App) -> Result<(), Exit> {
    init_network_with(user_agent, slack_dir, paths::settings_file().clone(), cx)
}

/// [`init_network`] with the settings file Slack re-reads: a runner engine gives its own.
pub(crate) fn init_network_with(
    user_agent: &str,
    slack_dir: PathBuf,
    settings_file: PathBuf,
    cx: &mut App,
) -> Result<(), Exit> {
    let http = guarded_http_client(user_agent, cx).map_err(|error| {
        Exit::new(
            ExitClass::Refused,
            format!("could not start the HTTP client: {error:#}"),
        )
    })?;
    cx.set_http_client(http);
    bongos_slack_engine::init_engine_host_in(slack_dir, settings_file, cx);
    Ok(())
}

/// Checks the settings `mode` needs and, for a read mode, starts it. `locations` is the record of
/// project repositories.
pub(crate) fn start(
    project_id: &str,
    mode: Mode,
    locations: Option<&Path>,
    cx: &mut App,
) -> Result<Started, Exit> {
    let checked = |cx: &App| match first_setting_off(cx) {
        Some(message) => Err(Exit::new(ExitClass::Refused, message)),
        None => Ok(()),
    };
    match mode {
        Mode::Probe => checked(&*cx).map(|()| Started::Ready),
        Mode::Host => checked(&*cx).map(|()| Started::Host),
        Mode::Read(words) => {
            if let Some(message) = first_read_setting_off(cx) {
                return Err(Exit::new(ExitClass::Refused, message));
            }
            read(project_id, &words, locations, cx).map(Started::Read)
        }
    }
}

/// The version of this process: the committed version, so a host and a client built together
/// agree on it. The lanes' words give it to the project socket's server as the version it must run.
pub fn process_version() -> semver::Version {
    let (build_id, commit_sha) = crate::build_identity();
    AppVersion::load(
        bongos_version::COMMITTED,
        build_id,
        commit_sha.map(|commit_sha| AppCommitSha::new(commit_sha.to_string())),
    )
}

/// The paths and the version, before the headless app is made.
fn init_process(program_name: &str) -> semver::Version {
    PROGRAM.get_or_init(|| program_name.to_string());
    let file_errors = crate::init_paths();
    if !file_errors.is_empty() {
        fail(
            ExitClass::Refused,
            format!("cannot create directories: {file_errors:?}"),
        );
    }
    process_version()
}

/// Initializes the parts of the app the engine needs. `locations` is the record of project
/// locations work opens its projects from.
fn init_engine(
    mode: &Mode,
    start_env: StartEnv,
    app_db: db::AppDatabase,
    app_version: semver::Version,
    fs: Arc<RealFs>,
    locations: Option<PathBuf>,
    custom_data_dir: bool,
    runner: Option<&RunnerProfile>,
    cx: &mut App,
) {
    cx.set_global(app_db);
    release_channel::init(app_version, cx);
    gpui_tokio::init(cx);
    settings::init(cx);
    let slack_settings =
        load_settings_layer(runner, paths::settings_file(), paths::state_dir(), cx)
            .unwrap_or_else(|exit| exit.exit());
    init_shell_environment(
        mode,
        start_env,
        Arc::new(LoginShellDriver),
        Arc::new(ProcessEnv),
        ServiceHooks::system(),
        cx,
    );
    let user_agent = bongos_version::user_agent(std::env::consts::OS, std::env::consts::ARCH);
    if let Err(exit) = init_network_with(
        &user_agent,
        bongos_slack_engine::connection::default_dir(),
        slack_settings,
        cx,
    ) {
        exit.exit();
    }
    <dyn Fs>::set_global(fs.clone(), cx);
    bongos_approvals::watch(cx);
    let mut dirs = bongos_work::WorkDirs::new(util::paths::home_dir(), paths::data_dir());
    dirs.locations = locations;
    // The headless engine runs the refreshes of a remote authority's cache, which deliver the
    // remote inbox items into this maildir.
    bongos_inbox_engine::init_engine(bongos_inbox_engine::InboxDirs::new(&dirs.root));
    bongos_work::init(fs, dirs, cx);
    bongos_workflow::init(cx);
    // The nodes this host launches reach its own MCP server (`mcp-<host pid>.sock`), so
    // their outcome reports go to the engine that runs them.
    bongos_mcp::init_headless(
        bongos_mcp::McpDirs {
            data_dir: paths::data_dir().clone(),
            custom_data_dir,
        },
        cx,
    );
    bongos_checks::init(cx);
    bongos_lanes::init(cx);
    bongos_notify::init(cx);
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
    bongos_hosted_setup::init(cx);
    bongos_graph::init(cx);
    bongos_pools::init(cx);
    bongos_lanes::group_jobs::init(cx);
    bongos_project_profile::init(cx);
    crate::cache_facts::init(cx);
    crate::project_check::init(cx);
    bongos_unattended::init(cx);
    bongos_supervision::init(cx);
    bongos_supervision::init_writer(false, Arc::new(bongos_core::time::SystemClock), cx);
    bongos_engine_host::init(cx);
    bongos_authority::init(cx);
}

/// Ends the start from a checkout: each line on standard error, then the exit code.
fn exit_checkout(exit: CheckoutExit) -> ! {
    for line in &exit.lines {
        eprintln!("{line}");
    }
    process::exit(exit.code)
}

/// `bongos --engine-host --checkout <path>`: starts the engine host of the project in the
/// checkout at `checkout` and never returns. The checkout's `main` says the project's authority;
/// what it lacks ends the process with [`checkout::NOT_READY_EXIT_CODE`] before any work is
/// taken (see [`bongos_engine_host::checkout`]). `custom_data_dir` says the data directory was
/// given with `--user-data-dir`. `program_name` is how the messages name the program.
/// `start_env` is the environment the process was started with, for the shell environment
/// service.
pub fn run_checkout(
    program_name: &str,
    checkout: PathBuf,
    custom_data_dir: bool,
    start_env: StartEnv,
) -> ! {
    let app_version = init_process(program_name);
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => fail(ExitClass::Refused, error),
    };
    let request = CheckoutRequest {
        checkout,
        state_dir: paths::state_dir().clone(),
    };
    let reader = GitCheckoutReader { git: git.clone() };
    let probe = GitRemoteProbe {
        git,
        timeout: REMOTE_PROBE_TIMEOUT,
    };
    // A runner engine (it has a label) runs the profile on main that lists the label, and its
    // settings table is the user settings layer. Selected before the app and its settings.
    let runner = match checkout::process_environment().runner_label {
        Some(label) => {
            match futures::executor::block_on(checkout::read_runner_profile(
                &label,
                &request.checkout,
                &reader,
            )) {
                Ok(runner) => Some(runner),
                Err(exit) => exit_checkout(exit),
            }
        }
        None => None,
    };
    // Before the app: the cache record it opens the project from is made here.
    let prepared = match futures::executor::block_on(prepare_checkout(&request, &reader, &probe)) {
        Ok(prepared) => prepared,
        Err(exit) => exit_checkout(exit),
    };
    let app = gpui_platform::headless();
    let app_db = db::AppDatabase::new();
    let fs = Arc::new(RealFs::new(None, app.background_executor()));

    app.run(move |cx| {
        init_engine(
            &Mode::Host,
            start_env,
            app_db,
            app_version,
            fs,
            Some(prepared.record),
            custom_data_dir,
            runner.as_ref(),
            cx,
        );
        if let Some(message) = first_setting_off(cx) {
            fail(ExitClass::Refused, message);
        }
        host(prepared.location, Some(prepared.authority.system), cx);
    });
    process::exit(ExitClass::Done.code())
}

/// Starts the engine host for `project_id` and never returns. `custom_data_dir` says the data
/// directory was given with `--user-data-dir`. `program_name` is how the messages name the
/// program. `start_env` is the environment the process was started with, for the shell
/// environment service.
pub fn run(
    program_name: &str,
    project_id: String,
    mode: Mode,
    custom_data_dir: bool,
    start_env: StartEnv,
) -> ! {
    let app_version = init_process(program_name);
    let app = gpui_platform::headless();
    let app_db = db::AppDatabase::new();
    let fs = Arc::new(RealFs::new(None, app.background_executor()));

    app.run(move |cx| {
        let locations = Some(bongos_project_repo::RepositoryLocations::default_path());
        init_engine(
            &mode,
            start_env,
            app_db,
            app_version,
            fs,
            locations.clone(),
            custom_data_dir,
            None,
            cx,
        );

        match start(&project_id, mode, locations.as_deref(), cx) {
            Err(exit) => exit.exit(),
            Ok(Started::Ready) => {
                println!("engine host ready");
                process::exit(ExitClass::Done.code());
            }
            Ok(Started::Host) => match find_location(&project_id, locations.as_deref()) {
                Ok(location) => host(location, None, cx),
                Err(exit) => exit.exit(),
            },
            Ok(Started::Read(running)) => cx
                .spawn(async move |_| match running.await {
                    Ok(output) => {
                        let mut stdout = std::io::stdout().lock();
                        let written = writeln!(stdout, "{}", output.trim_end_matches('\n'))
                            .and_then(|()| stdout.flush());
                        if let Err(error) = written {
                            fail(ExitClass::Refused, format!("writing the output: {error}"));
                        }
                        process::exit(ExitClass::Done.code());
                    }
                    Err(error) => match error.downcast_ref::<ReadExit>() {
                        Some(exit) => finish_read(exit),
                        None => fail(ExitClass::Refused, format!("{error:#}")),
                    },
                })
                .detach(),
        }
    });
    process::exit(ExitClass::Done.code())
}

/// Starts the read mode named by the first of `words` against the project's store, opened for
/// reading only; the task ends with the mode's output.
fn read(
    project_id: &str,
    words: &[String],
    locations: Option<&Path>,
    cx: &mut App,
) -> Result<Task<anyhow::Result<String>>, Exit> {
    // Work's startup opens every known project, by default as its writer. A read mode never takes
    // a project's writer lock, so every such open is refused here (before that startup task runs,
    // which is once this setup returns); the mode reads through its own reader below.
    let refuse = Arc::new(|location: &Location| -> anyhow::Result<OpenedProject> {
        Err(anyhow!(
            "a read mode opens no project as writer ({})",
            location.id
        ))
    });
    ProjectOpening::install(refuse, None, cx);
    let Some((name, args)) = words.split_first() else {
        return Err(Exit::new(
            ExitClass::Usage,
            "--read needs the name of a read mode",
        ));
    };
    if !ReadModes::is_registered(name, cx) {
        return Err(Exit {
            code: ExitClass::Usage.code(),
            message: format!("{}: no read mode {name} is registered", program()),
        });
    }
    let location = find_location(project_id, locations)?;
    ReadProject::set(location.clone(), cx);
    let reader = StateStore::open_reader(&location)
        .map_err(|error| Exit::new(ExitClass::Refused, format!("{error:#}")))?;
    let Some(running) = ReadModes::run(name, args, &reader, cx) else {
        return Err(Exit::new(
            ExitClass::Usage,
            format!("no read mode {name} is registered"),
        ));
    };
    Ok(cx.spawn(async move |_| {
        // The mode was handed the reader for the call only; it stays open until the answer is in.
        let _reader = reader;
        running.await
    }))
}

/// Ends a read mode that chose its exit code: its output on standard output, its message on
/// standard error, exactly as the mode wrote them.
fn finish_read(exit: &ReadExit) -> ! {
    if !exit.stdout.is_empty() {
        let mut stdout = std::io::stdout().lock();
        let written = writeln!(stdout, "{}", exit.stdout.trim_end_matches('\n'))
            .and_then(|()| stdout.flush());
        if let Err(error) = written {
            fail(ExitClass::Refused, format!("writing the output: {error}"));
        }
    }
    if !exit.stderr.is_empty() {
        eprintln!("{}", exit.stderr.trim_end_matches('\n'));
    }
    process::exit(exit.code)
}

/// Checks the agent CLIs here as a window does, so an agent node of a run this host starts finds
/// its CLI checked instead of failing at once as not checked yet. The agents and programs keep
/// this process's environment as their base, as they did before the health was kept.
pub(crate) fn init_agent_health(cx: &mut App) {
    bongos_chat_engine::init_health(std::env::vars().collect(), cx);
}

/// The lines a starting process writes first: `starting <program> <label>`, then, when the project
/// pins a release version other than `version`, `this project pins <pin>; this is <version>`.
pub(crate) fn start_lines(
    program: &str,
    label: &str,
    pin: Option<&str>,
    version: &str,
) -> Vec<String> {
    let mut lines = vec![format!("starting {program} {label}")];
    if let Some(pin) = pin.filter(|pin| *pin != version) {
        lines.push(format!("this project pins {pin}; this is {version}"));
    }
    lines
}

/// The release version `project.toml` text pins, when it is readable and valid.
pub(crate) fn pin_of(text: &str) -> Option<String> {
    bongos_project_repo_model::release::parse(text)
        .ok()
        .flatten()
        .map(|pin| pin.0)
}

/// The version pin of the project at `location`, `None` when there is none or its `project.toml`
/// cannot be read.
fn project_pin(location: &Location) -> Option<String> {
    let path = location
        .repository
        .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
        .join(bongos_project_repo_model::layout::PROJECT_FILE);
    pin_of(&std::fs::read_to_string(path).ok()?)
}

/// Writes `lines` to standard error and to the log.
fn write_start_lines(lines: &[String]) {
    for line in lines {
        eprintln!("{line}");
        log::info!("{line}");
    }
}

/// Sends this process's log to the project's engine host log, rotated at
/// `lanes.host.log_max_bytes`. The first line it writes, here and to standard error, names the
/// program and its version.
fn init_log(project_id: &str, cx: &App) {
    let path = host_log_path(paths::logs_dir(), project_id);
    let max_bytes = LanesSettings::get_global(cx).host.log_max_bytes;
    let file = match RotatingLogFile::open(&path, max_bytes) {
        Ok(file) => file,
        Err(error) => fail(ExitClass::Refused, format!("{error:#}")),
    };
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .format(|buf, record| {
            writeln!(
                buf,
                "{} {} {}: {}",
                chrono::Utc::now().to_rfc3339(),
                record.level(),
                record.target(),
                record.args()
            )
        })
        .target(env_logger::Target::Pipe(Box::new(file)))
        .init();
    write_start_lines(&start_lines(
        program(),
        &bongos_version::label(),
        None,
        bongos_version::version(),
    ));
}

/// The location of project `project_id` in the record of project repositories.
pub(crate) fn find_location(project_id: &str, locations: Option<&Path>) -> Result<Location, Exit> {
    let Some(path) = locations else {
        return Err(Exit::new(
            ExitClass::Refused,
            "this build keeps no record of project repositories",
        ));
    };
    let record = RepositoryLocations::load(path).map_err(|error| {
        Exit::new(
            ExitClass::Refused,
            format!("reading the project repositories: {error}"),
        )
    })?;
    record
        .locations()
        .iter()
        .find(|location| location.id == project_id)
        .cloned()
        .ok_or_else(|| {
            Exit::new(
                ExitClass::Refused,
                format!("no project repository {project_id} is known"),
            )
        })
}

/// Becomes the engine host of the project at `location`: takes its writer (or exits when another
/// live process holds it), opens only that project, and serves it once it is open. Started from a
/// checkout (`checkout` names the authority system of its `main`), it first opens the project's
/// authority system and serves only once that system lacks nothing.
fn host(location: Location, checkout: Option<String>, cx: &mut App) {
    let project_id = location.id.clone();
    let project_id = project_id.as_str();
    init_log(project_id, cx);
    // The location is known only here, so the pin line is written here, right after the first.
    if let Some(pin) = project_pin(&location) {
        write_start_lines(
            &start_lines(
                program(),
                &bongos_version::label(),
                Some(&pin),
                bongos_version::version(),
            )[1..],
        );
    }
    init_agent_health(cx);
    log::info!(
        "engine host of {project_id} starting (pid {})",
        process::id()
    );
    // After every feature registered its state hooks: opening the writer seals them. A window
    // that holds the writer is asked to hand it over; this waits (blocking) until it lets go.
    let start_timeout = LanesSettings::get_global(cx).host.start_timeout;
    let mut options = ClientOptions::new(
        ClientKind::Cli,
        AppVersion::global(cx).to_string(),
        host_log_path(paths::logs_dir(), project_id),
    );
    options.moving_timeout = start_timeout;
    let writer = match take_host_writer(
        &location,
        StateApplyHooks::global(),
        options,
        start_timeout,
        cx.background_executor().clone(),
    ) {
        Ok(writer) => Arc::new(writer),
        Err(message) => {
            log::info!("refused: {message}");
            log::logger().flush();
            refusal(checkout.is_some(), message).exit();
        }
    };
    log::info!("took the writer of {project_id}");
    if checkout.is_some() {
        verify_checkout_main(&location, &writer, cx);
    }

    let held: Arc<Mutex<Option<Arc<StateWriter>>>> = Arc::new(Mutex::new(Some(writer)));
    let id = project_id.to_string();
    let opener = Arc::new(move |opening: &Location| {
        if opening.id != id {
            return Err(anyhow!("the engine host of {id} opens no other project"));
        }
        held.lock()
            .take()
            .map(OpenedProject::Writer)
            .ok_or_else(|| anyhow!("the engine host opened {id} already"))
    });
    let id = project_id.to_string();
    // Once the project is open and its readiness is being asked, readiness has its own bound
    // (exit 3), so the open timeout below no longer applies.
    let checking = Rc::new(std::cell::Cell::new(false));
    let checking_set = checking.clone();
    let served = Rc::new(
        move |loaded: &Arc<bongos_project_repo::LoadedProject>, cx: &mut App| {
            let repo = loaded.repo().clone();
            if repo.location().id != id {
                return;
            }
            match &checkout {
                None => serve(repo, cx),
                Some(system) => {
                    checking_set.set(true);
                    serve_when_ready(repo, system, cx)
                }
            }
        },
    );
    ProjectOpening::install(opener, Some(served), cx);

    // A project that cannot be opened is only logged where it is opened; the host then holds a
    // writer it never serves, so it gives the lock back by exiting.
    let id = project_id.to_string();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(OPEN_TIMEOUT).await;
        if !checking.get() && !cx.update(|cx| EngineHostProcess::is_running(cx)) {
            log::error!(
                "{id} was not open after {}s; exiting",
                OPEN_TIMEOUT.as_secs()
            );
            log::logger().flush();
            fail(ExitClass::Refused, format!("could not open {id}"));
        }
    })
    .detach();
}

/// A fresh checkout cache has no verified commit, and the project's authority is read from the
/// verified definitions: under a remote authority the checkout's `main` is recorded as the
/// verified commit (as adding an existing project records it) before the project is opened, so
/// it opens under that authority and nothing compares master with the first commit meanwhile.
fn verify_checkout_main(location: &Location, writer: &Arc<StateWriter>, cx: &App) {
    let id = &location.id;
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("{id}: recording main as the verified commit: {error:#}");
            return;
        }
    };
    let repo = bongos_project_repo::ProjectRepo::new(location.clone(), git)
        .with_state(bongos_project_repo::StateHandle::Writer(writer.clone()));
    // The definition folders and checks the app registered, as the opened project uses.
    repo.use_registered_checks(cx);
    match futures::executor::block_on(repo.verify_main_when_unverified()) {
        Ok(Some(commit)) => log::info!("{id}: recorded main {commit} as the verified commit"),
        Ok(None) => {}
        Err(error) => log::warn!("{id}: recording main as the verified commit: {error:#}"),
    }
}

/// Opens the authority system of the project of a checkout (named `system` on its `main`) and
/// asks it what this engine lacks; serves the project only when it lacks nothing, and otherwise
/// exits with [`checkout::NOT_READY_EXIT_CODE`] and one line per missing thing, before any work
/// is taken.
fn serve_when_ready(repo: bongos_project_repo::ProjectRepo, system: &str, cx: &mut App) {
    let id = repo.location().id.clone();
    let not_ready = |exit: CheckoutExit| -> ! {
        for line in &exit.lines {
            log::info!("not ready: {line}");
        }
        log::logger().flush();
        exit_checkout(exit)
    };
    let engine = match bongos_authority::engine_id::load_or_create(paths::state_dir(), |name| {
        std::env::var(name).ok()
    }) {
        Ok(engine) => engine,
        Err(error) => fail(ExitClass::Refused, format!("{error:#}")),
    };
    // The flaky registry bounds its base reruns only on the hosted runner.
    bongos_checks::flaky_seams::HostedRunner::set(engine.is_hosted(), cx);
    let settings = AuthoritySettings::get_global(cx).clone();
    let opened = match repo.authority(engine, &settings) {
        Ok(opened) => opened,
        Err(error) => {
            bongos_inbox_engine::remote::RemoteInboxes::global().close(&id);
            not_ready(checkout::open_refused(&id, system, &error))
        }
    };
    // Under a remote authority the inbox publishes and delivers after each cache refresh.
    // With `github_lanes.enabled` on, it also publishes the items made after the first publish.
    let publish_after_complete = bongos_project_repo::GithubLanesSettings::try_get(cx)
        .is_some_and(|settings| settings.enabled);
    if let Err(error) = bongos_inbox_engine::remote::RemoteInboxes::global().open(
        &repo,
        cx.background_executor().clone(),
        publish_after_complete,
    ) {
        log::warn!("{id}: the remote inbox is not open: {error:#}");
    }
    let env = checkout::process_environment();
    cx.spawn(async move |cx| {
        let deadline = cx.background_executor().timer(checkout::READINESS_TIMEOUT);
        let ready = checkout::ready_then(&id, opened, &env, deadline, || {
            log::info!("{id} lacks nothing under its authority; serving it");
            cx.update(|cx| serve(repo, cx))
        })
        .await;
        if let Err(exit) = ready {
            not_ready(exit);
        }
    })
    .detach();
}

/// How often the engine host publishes where its run state comes from, for the windows that
/// hold no writer.
const SOURCE_FACTS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Keeps the facts a client window words its source note from (see
/// [`bongos_project_repo::ProjectRepo::source_note`]) current in the shared state: written only
/// when they change.
fn publish_source_facts(repo: bongos_project_repo::ProjectRepo, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            if let Err(error) = repo.publish_source_facts() {
                log::warn!("publishing the source of the run state: {error:#}");
            }
            cx.background_executor().timer(SOURCE_FACTS_INTERVAL).await;
        }
    })
    .detach();
}

/// How long the engine host may take to open its project before it gives up.
const OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Serves the opened project: `host.json`, the socket, the workflow engine, the lanes' commands,
/// and the idle exit.
fn serve(repo: bongos_project_repo::ProjectRepo, cx: &mut App) {
    let id = repo.location().id.clone();
    // The participant plans the profile's install steps and verify only when its runner label
    // is one of the profile's. On a hosted runner, a project with no pointer takes the profile
    // whose `[runner]` labels hold the label.
    if let Some(source) = bongos_project_profile::lane_source::global_source(cx) {
        source.set_runner_label(checkout::process_environment().runner_label);
        let role = std::env::var(bongos_pools::HOSTED_ROLE_VARIABLE).ok();
        source.set_hosted(
            bongos_pools::HostedRole::from_value(role.as_deref())
                != bongos_pools::HostedRole::Unhosted,
        );
    }
    publish_source_facts(repo.clone(), cx);
    let options = HostProcessOptions {
        bongos_version: AppVersion::global(cx).to_string(),
        hosts_dir: bongos_engine_host::default_hosts_dir(),
        idle_exit: LanesSettings::get_global(cx).host.idle_exit,
    };
    let on_exit = Box::new(move |_: &mut App| {
        log::info!("engine host of {id} stopped");
        log::logger().flush();
        process::exit(ExitClass::Done.code());
    });
    let busy = Rc::new(|cx: &App| {
        bongos_lanes::dispatcher_running(cx) || bongos_engine_host::HostBusySources::working(cx)
    });
    let drain = Rc::new(|cx: &mut App| bongos_lanes::drain_dispatcher(cx));
    if let Err(error) = EngineHostProcess::start(repo, options, busy, drain, on_exit, cx) {
        log::error!("serving the project: {error:#}");
        log::logger().flush();
        fail(ExitClass::Refused, format!("{error:#}"));
    }
    // The only workflow engine of the project runs here; it takes on the runs it finds.
    if bongos_workflow::WorkflowEngine::ensure(cx).is_none() {
        log::warn!("workflows are off; no runs start here");
    }
}
