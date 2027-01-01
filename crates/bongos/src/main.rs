// Disable command line from opening on release mode
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod git_credential_mode;
mod zed;

#[cfg(test)]
mod bundled_fonts_tests;

#[cfg(test)]
mod document_types_tests;

#[cfg(all(test, not(target_os = "windows")))]
mod chat_report_args_tests;

#[cfg(test)]
mod main_source_tests;

#[cfg(test)]
mod startup_env_tests;

// Ensure the binary name stays in sync with APP_NAME so that the paths used
// at runtime (data dir, config dir, etc.) match what the binary is called.
const _: () = assert!(
    paths::APP_NAME_LOWERCASE
        .as_bytes()
        .eq_ignore_ascii_case(env!("CARGO_BIN_NAME").as_bytes()),
    "paths::APP_NAME_LOWERCASE must match the binary name. \
     Forks: update APP_NAME in crates/paths/src/paths.rs when renaming the binary.",
);

use anyhow::{Context as _, Result};
use clap::Parser;
use cli::FORCE_CLI_MODE_ENV_VAR_NAME;
use client::{Client, UserStore};
use collections::HashMap;
use db::kvp::{GlobalKeyValueStore, KeyValueStore};
use editor::Editor;
use extension::ExtensionHostProxy;
use fs::{Fs, RealFs};
use futures::{FutureExt as _, StreamExt, channel::oneshot, future::Shared};
use git::GitHostingProviderRegistry;
use git_ui::clone::clone_and_open;
use gpui::{App, AppContext, Application, AsyncApp, QuitMode, Task, TaskExt, UpdateGlobal as _};
use gpui_platform;

use language::LanguageRegistry;
use project_panel::ProjectPanel;

use assets::Assets;
use bongos_engine_start::engine_parts::{self, Part};
use bongos_shell_env::{
    CaptureDriver, EnvSink, LoginShellDriver, ProcessEnv, ServiceHooks, ShellEnvironment, StartEnv,
};
use node_runtime::{NodeBinaryOptions, NodeRuntime};
use parking_lot::Mutex;
use project::{project_settings::ProjectSettings, trusted_worktrees};
use release_channel::{AppCommitSha, AppVersion, ReleaseChannel};
use session::{AppSession, Session};
use settings::{BaseKeymap, Settings, SettingsStore, watch_config_file};
use std::{
    cell::RefCell,
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process,
    rc::Rc,
    sync::{Arc, LazyLock, OnceLock},
    time::Instant,
};
use theme::{ActiveTheme, GlobalTheme, ThemeRegistry};
use theme_settings::load_user_theme;
use util::ResultExt;
use uuid::Uuid;
use workspace::{
    AppState, MultiWorkspace, SerializedWorkspaceLocation, SessionWorkspace, Toast,
    WorkspaceSettings, WorkspaceStore, notifications::NotificationId, restore_multiworkspace,
};
use zed::{
    OpenListener, OpenRequest, RawOpenRequest, build_window_options, derive_paths_with_position,
    edit_prediction_registry, handle_cli_connection, handle_keymap_file_changes,
    initialize_workspace, open_paths_with_positions,
};

use crate::zed::{OpenRequestKind, eager_load_active_theme};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn build_application() -> Application {
    let platform = gpui_platform::current_platform(false);
    if std::env::var("ZED_EXPERIMENTAL_A11Y").as_deref() == Ok("1") {
        Application::with_platform(platform)
    } else {
        Application::new_inaccessible(platform)
    }
}

fn files_not_created_on_launch(errors: HashMap<io::ErrorKind, Vec<&Path>>) {
    let message = "bongos failed to launch";
    let error_details = errors
        .into_iter()
        .flat_map(|(kind, paths)| {
            #[allow(unused_mut)] // for non-unix platforms
            let mut error_kind_details = match paths.len() {
                0 => return None,
                1 => format!(
                    "{kind} when creating directory {:?}",
                    paths.first().expect("match arm checks for a single entry")
                ),
                _many => format!("{kind} when creating directories {paths:?}"),
            };

            #[cfg(unix)]
            {
                if kind == io::ErrorKind::PermissionDenied {
                    error_kind_details.push_str("\n\nConsider using chown and chmod tools for altering the directories permissions if your user has corresponding rights.\
                        \nFor example, `sudo chown $(whoami):staff ~/.config` and `chmod +uwrx ~/.config`");
                }
            }

            Some(error_kind_details)
        })
        .collect::<Vec<_>>().join("\n\n");

    eprintln!("{message}: {error_details}");
    build_application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            if let Ok(window) = cx.open_window(gpui::WindowOptions::default(), |_, cx| {
                cx.new(|_| gpui::Empty)
            }) {
                window
                    .update(cx, |_, window, cx| {
                        let response = window.prompt(
                            gpui::PromptLevel::Critical,
                            message,
                            Some(&error_details),
                            &["Exit"],
                            cx,
                        );

                        cx.spawn_in(window, async move |_, cx| {
                            response.await?;
                            cx.update(|_, cx| cx.quit())
                        })
                        .detach_and_log_err(cx);
                    })
                    .log_err();
            } else {
                fail_to_open_window(anyhow::anyhow!("{message}: {error_details}"), cx)
            }
        })
}

fn fail_to_open_window_async(e: anyhow::Error, cx: &mut AsyncApp) {
    cx.update(|cx| fail_to_open_window(e, cx));
}

fn fail_to_open_window(e: anyhow::Error, _cx: &mut App) {
    eprintln!("bongos failed to open a window: {e:?}");
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        process::exit(1);
    }

    // Maybe unify this with gpui::platform::linux::platform::ResultExt::notify_err(..)?
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        use ashpd::desktop::notification::{Notification, NotificationProxy, Priority};
        _cx.spawn(async move |_cx| {
            let Ok(proxy) = NotificationProxy::new().await else {
                process::exit(1);
            };

            let notification_id = "dev.bongos.Oops";
            proxy
                .add_notification(
                    notification_id,
                    Notification::new("bongos failed to launch")
                        .body(Some(format!("{e:?}").as_str()))
                        .priority(Priority::High)
                        .icon(ashpd::desktop::Icon::with_names(&[
                            "dialog-question-symbolic",
                        ])),
                )
                .await
                .ok();

            process::exit(1);
        })
        .detach();
    }
}
/// Starts this process's shell environment service and returns the wait for its first capture.
/// Call it once the user settings are loaded and before any window or project is created.
/// Nothing waits for the capture here; the returned task resolves once the capture is done,
/// whether it succeeded or failed.
fn start_shell_environment(
    start: StartEnv,
    driver: Arc<dyn CaptureDriver>,
    sink: Arc<dyn EnvSink>,
    cx: &mut App,
) -> Shared<Task<()>> {
    start_shell_environment_with(start, driver, sink, ServiceHooks::system(), cx)
}

/// [`start_shell_environment`] with the given hooks.
fn start_shell_environment_with(
    start: StartEnv,
    driver: Arc<dyn CaptureDriver>,
    sink: Arc<dyn EnvSink>,
    hooks: ServiceHooks,
    cx: &mut App,
) -> Shared<Task<()>> {
    bongos_shell_env::init_with(start, driver, sink, hooks, cx);
    match ShellEnvironment::global(cx) {
        Some(environment) => environment.read(cx).settled(),
        None => Task::ready(()).shared(),
    }
}

/// A receiver that gets its message once `settled` resolves: the signal the node runtime waits
/// for before it looks for `node` on PATH.
fn shell_env_loaded(settled: Shared<Task<()>>, cx: &App) -> oneshot::Receiver<()> {
    let (loaded_tx, loaded_rx) = oneshot::channel();
    cx.background_spawn(async move {
        settled.await;
        loaded_tx.send(()).ok();
    })
    .detach();
    loaded_rx
}

/// `start` without the variables bongos removes from its own environment at startup (the CLI's
/// flag, which [`FORCE_CLI_MODE`] removes after the start environment is taken). The shell
/// environment service sets every variable of the start environment that is missing, so a
/// removed one left in would come back and every terminal would inherit it.
fn without_consumed_vars(mut start: StartEnv) -> StartEnv {
    start.0.remove(FORCE_CLI_MODE_ENV_VAR_NAME);
    start.0.remove(bongos_attach_model::ATTACH_ENV);
    start
}

/// Reads the attach variable and removes it from the process environment, so no child (agent,
/// terminal, task) inherits it. Nothing on Windows.
#[cfg(unix)]
fn take_attach_env() -> Option<std::ffi::OsString> {
    let value = std::env::var_os(bongos_attach_model::ATTACH_ENV);
    // No thread is started yet, the same precedent as `FORCE_CLI_MODE`.
    unsafe { std::env::remove_var(bongos_attach_model::ATTACH_ENV) };
    value
}

#[cfg(not(unix))]
fn take_attach_env() -> Option<std::ffi::OsString> {
    None
}

static STARTUP_TIME: OnceLock<Instant> = OnceLock::new();

/// What the window makes after its signer starts (its client and languages) and uses once the
/// engine is started.
struct WindowUi {
    client: Arc<Client>,
    languages: Arc<LanguageRegistry>,
    node_runtime: NodeRuntime,
    extension_host_proxy: Arc<ExtensionHostProxy>,
}

/// `task: ship group` starts the finish run of a group through the lanes' direct start, which
/// leaves the request for the lanes where a dispatcher runs here or the records are not local.
struct DirectGroupFinish(bongos_lanes::group_finish::DirectFinish);

impl bongos_work::FinishStarter for DirectGroupFinish {
    fn start(
        &self,
        group: String,
    ) -> futures::future::BoxFuture<'static, anyhow::Result<bongos_work::FinishStarted>> {
        use bongos_lanes::group_finish::FinishStart;
        use bongos_work::FinishStarted;
        use futures::FutureExt as _;
        self.0
            .start(group)
            .map(|started| {
                started.map(|started| match started {
                    FinishStart::Left => FinishStarted::Left,
                    FinishStart::Started => FinishStarted::Started,
                    FinishStart::Unrecorded { run, error } => FinishStarted::Unrecorded {
                        run,
                        error: format!("{error:#}"),
                    },
                })
            })
            .boxed()
    }
}

fn main() {
    STARTUP_TIME.get_or_init(|| Instant::now());
    // Taken before anything below sets a variable, so the shell environment service can tell
    // the variables bongos was started with from the ones it changes.
    let start_env = without_consumed_vars(StartEnv::capture());
    bongos_engine_start::set_build_identity(
        option_env!("ZED_BUILD_ID"),
        option_env!("ZED_COMMIT_SHA"),
    );

    // `bongos --policy-hook <policy.json>` is a workflow's tool-call hook: it decides one call and
    // exits, before any settings, store or UI, because the agent CLI starts it for every call.
    bongos_unattended_model::hook::run_if_invoked();
    // `bongos --work-ahead-hook <try dir>` is the same for a leaf a lane works ahead of its parent.
    bongos_workflow::work_ahead_hook::run_if_invoked();
    // `bongos --git-credential <NAME> get` is git's credential helper for the hosted setup's push;
    // it answers from the variable and exits, before argument parsing would reject the flag.
    git_credential_mode::run_if_invoked();

    // If this process was re-executed as a Linux sandbox helper, run that mode
    // without returning. Must run before argument parsing: the wrapped command's
    // args are appended verbatim and would otherwise be misinterpreted as Zed's
    // own arguments.
    sandbox::run_sandbox_launcher_if_invoked();

    let attach_env = take_attach_env();

    #[cfg(unix)]
    util::prevent_root_execution();

    run_person_proof_if_invoked();

    let args = Args::parse();

    #[cfg(not(target_os = "windows"))]
    let attach_mode = bongos_attach_model::AttachMode::from_requested(
        bongos_attach_model::attach_requested(args.agent_attach, attach_env.as_deref()),
    );
    #[cfg(target_os = "windows")]
    let attach_mode = {
        let _ = attach_env;
        bongos_attach_model::AttachMode::Off
    };

    // `zed --askpass` Makes zed operate in nc/netcat mode for use with askpass
    #[cfg(not(target_os = "windows"))]
    if let Some(socket) = &args.askpass {
        askpass::main(socket);
        return;
    }

    // The re-entry modes: `--chat-report`, `--slack` and `--mcp-bridge` (before any settings,
    // logging, database or UI work) and `--engine-host`, which never opens a window and is not
    // the app's single instance. The engine host runs here, ahead of `--printenv` and the other
    // early exits below, which keep the start for the app when they are given.
    bongos_engine_start::reentry::run_if_invoked(&start_env);

    // `--attach-bridge` relays an agent's stdio to the attachable app, or says there is none.
    #[cfg(not(target_os = "windows"))]
    if args.attach_bridge {
        let data_dir_override =
            bongos_server_model::data_dir_override(args.user_data_dir.as_deref());
        let custom = data_dir_override.is_some();
        if let Some(dir) = &data_dir_override {
            paths::set_custom_data_dir(dir);
        }
        std::process::exit(bongos_attach_model::bridge::main(
            paths::data_dir().clone(),
            custom,
        ));
    }

    #[cfg(target_os = "windows")]
    if args.record_etw_trace {
        let zed_pid = args
            .etw_zed_pid
            .and_then(|pid| if pid >= 0 { Some(pid as u32) } else { None });
        let Some(output_path) = args.etw_output else {
            eprintln!("--etw-output is required for --record-etw-trace");
            process::exit(1);
        };

        let Some(etw_socket) = args.etw_socket else {
            eprintln!("--etw-socket is required for --record-etw-trace");
            process::exit(1);
        };

        if let Err(error) =
            etw_tracing::record_etw_trace(zed_pid, &output_path, etw_socket.as_str())
        {
            eprintln!("ETW trace recording failed: {error:#}");
            process::exit(1);
        }
        return;
    }

    #[cfg(all(not(debug_assertions), target_os = "windows"))]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

        if args.foreground {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    // `zed --printenv` Outputs environment variables as JSON to stdout
    if args.printenv {
        util::shell_env::print_env();
        return;
    }

    if args.dump_all_actions {
        dump_all_gpui_actions();
        return;
    }

    // Set custom data directory: `--user-data-dir`, else `$BONGOS_DATA_DIR`, the same choice the
    // single instance location makes, so its lock always guards the data directory in use.
    let data_dir_override = bongos_server_model::data_dir_override(args.user_data_dir.as_deref());
    if let Some(dir) = &data_dir_override {
        paths::set_custom_data_dir(dir);
    }
    let custom_data_dir = data_dir_override.is_some();

    // The job roots registry lives in the data directory, so it is opened once that is known.
    // A sandbox helper process has already been dispatched above and never opens it.
    bongos_confine::init();
    let project_hooks = std::sync::Arc::new(bongos_project_repo::ProjectHooks::new());
    // Before any project opens: the locations no job may write, the approval keys' directory, and
    // the trusted approvers approvals are verified against. This runs before the engine host
    // starts below, so a headless host, which never signs, still verifies windows' approvals.
    bongos_approvals::init(&project_hooks);

    #[cfg(target_os = "windows")]
    match util::get_zed_cli_path() {
        Ok(path) => askpass::set_askpass_program(path),
        Err(err) => {
            eprintln!("Error: {}", err);
            if std::option_env!("ZED_BUNDLE").is_some() {
                process::exit(1);
            }
        }
    }

    // These exits come before anything touches the disk, so `--version` creates no config or log files.
    let version = option_env!("ZED_BUILD_ID");
    let app_commit_sha =
        option_env!("ZED_COMMIT_SHA").map(|commit_sha| AppCommitSha::new(commit_sha.to_string()));
    let app_version = AppVersion::load(bongos_version::COMMITTED, version, app_commit_sha.clone());

    if args.version {
        println!("{}", bongos_version::version_line("bongos"));
        println!("{}", bongos_version::fork_line());
        return;
    }

    // The watcher host never opens a window either, and runs beside the app.
    bongos_engine_start::reentry::run_watcher_host_if_invoked();

    if args.system_specs {
        let system_specs = system_specs::SystemSpecs::new_stateless(
            app_version,
            app_commit_sha,
            *release_channel::RELEASE_CHANNEL,
            client::telemetry::os_name(),
            client::telemetry::os_version(),
        );
        println!("bongos System Specs (from CLI):\n{}", system_specs);
        return;
    }

    let file_errors = bongos_engine_start::init_paths();
    if !file_errors.is_empty() {
        files_not_created_on_launch(file_errors);
        return;
    }

    // Decide what this start does about first-run setup before the initial config files are
    // written, so writing them never makes a fresh machine look set up.
    let first_run = bongos_setup::startup::detect_then_ensure(
        &bongos_setup::startup::StartupDirs::from_paths(),
        bongos_setup::startup::gate_from_defaults(),
        bongos_app::ensure_config_files,
    );

    zlog::init();

    if stdout_is_a_pty() {
        zlog::init_output_stdout();
    } else {
        let result = zlog::init_output_file(paths::log_file(), Some(paths::old_log_file()));
        if let Err(err) = result {
            eprintln!("Could not open log file: {}... Defaulting to stdout", err);
            zlog::init_output_stdout();
        };
    }
    ztracing::init();

    rayon::ThreadPoolBuilder::new()
        .num_threads(std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)))
        .stack_size(10 * 1024 * 1024)
        .thread_name(|ix| format!("RayonWorker{}", ix))
        .build_global()
        .unwrap();

    log::info!(
        "========== starting bongos version {}, sha {} ==========",
        app_version,
        app_commit_sha
            .as_ref()
            .map(|sha| sha.short())
            .as_deref()
            .unwrap_or("unknown"),
    );

    #[cfg(windows)]
    check_for_conpty_dll();

    // Held for the life of the process: while it lives this process is the channel's one instance.
    #[cfg(unix)]
    let instance_guard = match claim_single_instance(&args, attach_mode) {
        SingleInstance::Skipped => None,
        SingleInstance::Primary(guard) => Some(guard),
        // The running instance has this launch; it says nothing more on success, and a failed
        // hand-over already said why.
        SingleInstance::AlreadyRunning { handed_over } => {
            if !handed_over {
                process::exit(1);
            }
            return;
        }
    };

    // Only the process that took the instance lock free may offer (and delete) the recovery files
    // an earlier run left behind.
    #[cfg(unix)]
    let took_instance_lock = instance_guard.is_some();
    #[cfg(not(unix))]
    let took_instance_lock = false;

    let app = build_application().with_assets(Assets);

    let app_db = db::AppDatabase::new();
    let system_id = app.background_executor().spawn(system_id());
    let installation_id = app
        .background_executor()
        .spawn(installation_id(KeyValueStore::from_app_db(&app_db)));
    let session_id = Uuid::new_v4().to_string();
    let session = app.background_executor().spawn(Session::new(
        session_id,
        KeyValueStore::from_app_db(&app_db),
    ));

    let (open_listener, mut open_rx) = OpenListener::new();

    #[cfg(unix)]
    if let Some(guard) = &instance_guard {
        crate::zed::listen_for_cli_connections(guard, open_listener.clone())
            .context("listening on the single instance socket")
            .log_err();
    }

    #[cfg(target_os = "windows")]
    if !*zed_env_vars::ZED_STATELESS
        && *release_channel::RELEASE_CHANNEL != ReleaseChannel::Dev
        && !crate::zed::windows_only_instance::handle_single_instance(open_listener.clone(), &args)
    {
        println!("bongos is already running");
        return;
    }

    // Bongos never installs a crash handler or uploads minidumps. Keep the backtrace-on-panic hook.
    force_backtrace();

    let git_hosting_provider_registry = Arc::new(GitHostingProviderRegistry::new());
    let git_binary_path =
        if cfg!(target_os = "macos") && option_env!("ZED_BUNDLE").as_deref() == Some("true") {
            app.path_for_auxiliary_executable("git")
                .context("could not find git binary path")
                .log_err()
        } else {
            None
        };
    if let Some(git_binary_path) = &git_binary_path {
        log::info!("Using git binary path: {:?}", git_binary_path);
    }

    let fs = Arc::new(RealFs::new(git_binary_path, app.background_executor()));
    let (user_keymap_file_rx, user_keymap_watcher) = watch_config_file(
        &app.background_executor(),
        fs.clone(),
        paths::keymap_file().clone(),
    );

    app.on_open_urls({
        let open_listener = open_listener.clone();
        move |urls| {
            open_listener.open(RawOpenRequest {
                urls,
                diff_paths: Vec::new(),
                ..Default::default()
            })
        }
    });
    app.on_reopen(move |cx| {
        if let Some(app_state) = AppState::try_global(cx) {
            // While the server is on, a dock click brings up a window and a failure leaves the
            // process running.
            if bongos_server::survival::keeps_running(cx) {
                ensure_window(app_state, cx).detach();
                return;
            }
            cx.spawn({
                async move |cx| {
                    if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                        fail_to_open_window_async(e, cx)
                    }
                }
            })
            .detach();
        }
    });

    app.run(move |cx| {
        let shell_env_settled = init_core(
            CoreInputs {
                app_db,
                app_version,
                app_commit_sha,
                first_run,
                fs: fs.clone(),
                start_env,
                user_keymap_file_rx,
                user_keymap_watcher,
            },
            cx,
        );
        let window_ui = init_services_and_engines(
            EngineInputs {
                fs: fs.clone(),
                git_hosting_provider_registry,
                open_listener: open_listener.clone(),
                attach_mode,
                custom_data_dir,
                project_hooks,
            },
            shell_env_settled,
            cx,
        );
        let app_state = init_extensions(
            ExtensionInputs {
                fs,
                system_id,
                installation_id,
                session,
            },
            window_ui,
            cx,
        );
        init_ui(
            UiInputs {
                args,
                open_listener,
                open_rx,
                took_instance_lock,
            },
            app_state,
            cx,
        );
    });
}

/// What `init_core` takes from `main`.
struct CoreInputs {
    app_db: db::AppDatabase,
    app_version: semver::Version,
    app_commit_sha: Option<AppCommitSha>,
    first_run: bongos_setup::startup::FirstRun,
    fs: Arc<RealFs>,
    start_env: StartEnv,
    user_keymap_file_rx: futures::channel::mpsc::UnboundedReceiver<String>,
    user_keymap_watcher: Task<()>,
}

/// What `init_services_and_engines` takes from `main`.
struct EngineInputs {
    fs: Arc<RealFs>,
    git_hosting_provider_registry: Arc<GitHostingProviderRegistry>,
    open_listener: OpenListener,
    attach_mode: bongos_attach_model::AttachMode,
    custom_data_dir: bool,
    project_hooks: Arc<bongos_project_repo::ProjectHooks>,
}

/// What `init_extensions` takes from `main`.
struct ExtensionInputs {
    fs: Arc<RealFs>,
    system_id: Task<Result<IdType>>,
    installation_id: Task<Result<IdType>>,
    session: Task<Session>,
}

/// What `init_ui` takes from `main`.
struct UiInputs {
    args: Args,
    open_listener: OpenListener,
    open_rx: futures::channel::mpsc::UnboundedReceiver<RawOpenRequest>,
    took_instance_lock: bool,
}

/// Group one: the database, settings, shell environment, keymap, HTTP client and file system.
fn init_core(inputs: CoreInputs, cx: &mut App) -> Shared<Task<()>> {
    let CoreInputs {
        app_db,
        app_version,
        app_commit_sha,
        first_run,
        fs,
        start_env,
        user_keymap_file_rx,
        user_keymap_watcher,
    } = inputs;
    cx.set_global(app_db);
    let db_trusted_paths = match workspace::WorkspaceDb::global(cx).fetch_trusted_worktrees() {
        Ok(trusted_paths) => trusted_paths,
        Err(e) => {
            log::error!("Failed to do initial trusted worktrees fetch: {e:#}");
            HashMap::default()
        }
    };
    trusted_worktrees::init(db_trusted_paths, cx);
    menu::init();
    zed_actions::init();

    release_channel::init(app_version, cx);
    gpui_tokio::init(cx);
    if let Some(app_commit_sha) = app_commit_sha {
        AppCommitSha::set_global(app_commit_sha, cx);
    }
    settings::init(cx);
    bongos_setup::startup::set_first_run(first_run, cx);
    settings_profile_selector::restore_active_profile(paths::state_dir(), cx);
    zlog_settings::init(cx);
    zed::watch_settings_files(fs.clone(), cx);
    // The user settings are loaded by now, so the first capture honors them. This runs
    // before any window or project exists: a project's environment follows the shell
    // environment only when the service is there when the project is created.
    let shell_env_settled = start_shell_environment(
        start_env,
        Arc::new(LoginShellDriver),
        Arc::new(ProcessEnv),
        cx,
    );
    // The notice observer finds the service the line above set.
    bongos_shell_env_ui::init(cx);
    handle_keymap_file_changes(user_keymap_file_rx, user_keymap_watcher, cx);

    let user_agent = bongos_version::user_agent(std::env::consts::OS, std::env::consts::ARCH);
    let http = bongos_engine_start::engine_host::guarded_http_client(&user_agent, cx)
        .expect("could not start HTTP client");
    cx.set_http_client(http);

    <dyn Fs>::set_global(fs.clone(), cx);
    shell_env_settled
}

/// Group two: the engine's inputs, its parts, and the views that read them.
fn init_services_and_engines(
    inputs: EngineInputs,
    shell_env_settled: Shared<Task<()>>,
    cx: &mut App,
) -> Rc<RefCell<Option<WindowUi>>> {
    let EngineInputs {
        fs,
        git_hosting_provider_registry,
        open_listener,
        attach_mode,
        custom_data_dir,
        project_hooks,
    } = inputs;
    let work_dirs = bongos_work::WorkDirs::new(util::paths::home_dir(), paths::data_dir());
    let inbox_root = work_dirs.root.clone();
    let window_ui: Rc<RefCell<Option<WindowUi>>> = Rc::new(RefCell::new(None));
    let signer_setup = {
        let fs = fs.clone();
        let window_ui = window_ui.clone();
        let git_hosting_provider_registry = git_hosting_provider_registry.clone();
        let open_listener = open_listener.clone();
        move |cx: &mut App| {
            GitHostingProviderRegistry::set_global(git_hosting_provider_registry.clone(), cx);
            git_hosting_providers::init(cx);

            OpenListener::set_global(cx, open_listener.clone());

            extension::init(cx);
            let extension_host_proxy = ExtensionHostProxy::global(cx);

            let client = Client::production(cx);
            cx.set_http_client(client.http_client());
            let mut languages = LanguageRegistry::new(cx.background_executor().clone());
            languages.set_language_server_download_dir(paths::languages_dir().clone());
            let languages = Arc::new(languages);
            let (mut tx, rx) = watch::channel(None);
            cx.observe_global::<SettingsStore>(move |cx| {
                let settings = &ProjectSettings::get_global(cx).node;
                let options = NodeBinaryOptions {
                    allow_path_lookup: !settings.ignore_system_version,
                    // TODO: Expose this setting
                    allow_binary_download: true,
                    use_paths: settings.path.as_ref().map(|node_path| {
                        let node_path = PathBuf::from(shellexpand::tilde(node_path).as_ref());
                        let npm_path = settings
                            .npm_path
                            .as_ref()
                            .map(|path| PathBuf::from(shellexpand::tilde(&path).as_ref()));
                        (
                            node_path.clone(),
                            npm_path.unwrap_or_else(|| {
                                let base_path = PathBuf::new();
                                node_path.parent().unwrap_or(&base_path).join("npm")
                            }),
                        )
                    }),
                };
                tx.send(Some(options)).log_err();
            })
            .detach();
            ui::on_new_scrollbars::<SettingsStore>(cx);

            let node_runtime = NodeRuntime::new(
                client.http_client(),
                Some(shell_env_loaded(shell_env_settled, cx)),
                rx,
            );

            debug_adapter_extension::init(extension_host_proxy.clone(), cx);
            languages::init(languages.clone(), fs.clone(), node_runtime.clone(), cx);
            bongos_languages::init(&languages);
            bongos_prompts::register_language(&languages);
            bongos_builder::register_language(&languages);
            bongos_kotlin::init(
                &languages,
                bongos_kotlin::KotlinDirs {
                    state_dir: paths::state_dir().clone(),
                    logs_dir: paths::logs_dir().clone(),
                    install_root: paths::languages_dir().join("kotlin"),
                    config_dir: paths::config_dir().clone(),
                },
                cx,
            );
            bongos_java::init(
                &languages,
                bongos_java::JavaDirs {
                    languages_dir: paths::languages_dir().clone(),
                    config_dir: paths::config_dir().clone(),
                },
                cx,
            );
            bongos_terraform::init(
                &languages,
                bongos_terraform::TerraformDirs {
                    languages_dir: paths::languages_dir().clone(),
                    config_dir: paths::config_dir().clone(),
                },
                cx,
            );
            bongos_language_status::init(paths::logs_dir(), cx);
            *window_ui.borrow_mut() = Some(WindowUi {
                client,
                languages,
                node_runtime,
                extension_host_proxy,
            });
        }
    };
    let work_setup = {
        move |cx: &mut App| {
            bongos_inbox::set_work_tree(
                |cx| bongos_work::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()),
                cx,
            );
            bongos_inbox::set_source_note_source(
                |now, cx| match bongos_work::OpenProjectRepos::listed(cx).as_slice() {
                    [loaded] => loaded.repo().source_note(now),
                    _ => None,
                },
                cx,
            );
            bongos_inbox::InboxActions::set_task_focus(
                |id, workspace, window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            bongos_work::focus_task(id, workspace, window, cx)
                        })
                        .ok();
                },
                cx,
            );
            bongos_inbox::InboxActions::set_run_focus(
                |id, workspace, window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            bongos_workflow_ui::run_view::focus_run(id, workspace, window, cx)
                        })
                        .ok();
                },
                cx,
            );
            bongos_chat::init(
                bongos_chat::ChatDirs::new(util::paths::home_dir(), paths::data_dir()),
                chat_channel_config(),
                cx,
            );
            // The per-machine records a project removal counts and forgets, beside the
            // chats' (which `bongos_chat::init` registers).
            let hooks = bongos_project_repo::project_hooks(cx)
                .expect("the engine installs the project hooks before its parts");
            bongos_approvals::project_sources::init(paths::data_dir(), &hooks);
            bongos_inbox::project_sources::init(
                bongos_inbox::InboxDirs::new(&inbox_root),
                bongos_work::task_of_project(cx),
                &hooks,
            );
            bongos_work::recent_records::init(
                workspace::WorkspaceDb::global(cx),
                bongos_work::folders_of_project(bongos_work::locations_path(cx)),
                &hooks,
            );
        }
    };
    let window_inputs = engine_parts::WindowInputs {
        // Person approvals are signed here, in a window process; the headless engine host
        // registers no signer, and neither does an app started attachable, which an agent
        // may drive.
        attached: attach_mode == bongos_attach_model::AttachMode::On,
        after_signer: Box::new(signer_setup),
        after_work: Box::new(work_setup),
        inbox_view: Box::new(bongos_inbox::init),
        work_view: Box::new(bongos_work::init),
        production_seams: Box::new(|cx| {
            bongos_work::install_production_seams(
                Some(Arc::new(DirectGroupFinish(
                    bongos_lanes::group_finish::DirectFinish::spawn(cx),
                ))),
                cx,
            )
        }),
        records_sink: Box::new(|cx| {
            bongos_lanes::group_jobs::set_records_sink(
                |records, cx| {
                    bongos_work::GroupRecordCache::set(records, cx);
                    bongos_work::RowChipsRegistry::changed(cx);
                },
                cx,
            )
        }),
        echo: Box::new(|line, cx| {
            let line = line.to_string();
            if let Some(window) = cx.active_window() {
                window
                    .update(cx, |_, window, cx| {
                        bongos_minibuffer::message(window, cx, line)
                    })
                    .ok();
            }
        }),
    };
    let engine_inputs = engine_parts::EngineInputs {
        fs: fs.clone(),
        work_dirs,
        mcp: bongos_mcp::McpDirs {
            data_dir: paths::data_dir().clone(),
            custom_data_dir,
        },
        project_hooks,
        role: engine_parts::RoleInputs::Window(window_inputs),
    };
    engine_parts::init(engine_inputs, cx);
    // The work views that no engine part reads need the work part and the HTTP client the
    // signer setup made.
    engine_parts::require(Part::Work, cx);
    bongos_prompts::init(cx);
    bongos_builder::init(
        fs.clone(),
        bongos_builder::BuilderDirs::new(util::paths::home_dir()),
        cx,
    );
    bongos_extensions::init(cx);
    bongos_linear::init(cx);
    bongos_linear::init_client(cx);
    bongos_slack::init(cx);
    bongos_slack::bridge_handler::install(&slack_bridge_program(), cx);
    bongos_notion::init(cx);
    bongos_terminal::init(cx);
    bongos_notion::init_client(cx);
    engine_parts::require(Part::Checks, cx);
    bongos_checks_ui::init(cx);
    bongos_review::init(cx);
    bongos_diagram::init(cx);
    bongos_suggest::init(fs.clone(), cx);
    engine_parts::require(Part::Lanes, cx);
    bongos_lanes_ui::init(cx);
    bongos_scratch::init(cx);
    bongos_attach::init(cx, attach_mode);
    engine_parts::require(Part::Work, cx);
    bongos_notes::init(cx);
    bongos_scratch::init_notes(
        bongos_scratch::ScratchDirs::new(paths::data_dir().join("scratch")),
        Arc::new(bongos_scratch::SystemClock),
        window_ui
            .borrow()
            .as_ref()
            .expect("the languages are made after the signer")
            .languages
            .clone(),
        cx,
    );
    engine_parts::require(Part::Graph, cx);
    bongos_graph_ui::init(cx);
    bongos_markdown::init(cx);
    engine_parts::require(Part::Pools, cx);
    bongos_pools_ui::init(cx);
    engine_parts::require(Part::ProjectProfile, cx);
    bongos_project_profile_ui::init(cx);
    engine_parts::require(Part::Unattended, cx);
    bongos_unattended_ui::init(cx);
    window_ui
}

/// Group three: the window's stores and app state, then the extension host and theme extension.
fn init_extensions(
    inputs: ExtensionInputs,
    window_ui: Rc<RefCell<Option<WindowUi>>>,
    cx: &mut App,
) -> Arc<AppState> {
    let ExtensionInputs {
        fs,
        system_id,
        installation_id,
        session,
    } = inputs;
    let WindowUi {
        client,
        languages,
        node_runtime,
        extension_host_proxy,
    } = window_ui
        .borrow_mut()
        .take()
        .expect("the window's languages are made");
    let user_store = cx.new(|cx| UserStore::new(client.clone(), cx));
    let workspace_store = cx.new(|cx| WorkspaceStore::new(client.clone(), cx));

    language_extension::init(
        language_extension::LspAccess::ViaWorkspaces({
            let workspace_store = workspace_store.clone();
            Arc::new(move |cx: &mut App| {
                workspace_store.update(cx, |workspace_store, cx| {
                    Ok(workspace_store
                        .workspaces()
                        .filter_map(|weak| weak.upgrade())
                        .map(|workspace: gpui::Entity<workspace::Workspace>| {
                            workspace.read(cx).project().read(cx).lsp_store()
                        })
                        .collect())
                })
            })
        }),
        extension_host_proxy.clone(),
        languages.clone(),
    );

    Client::set_global(client.clone(), cx);

    zed::init(cx);
    #[cfg(target_os = "macos")]
    zed::move_to_applications::init(cx);
    project::Project::init(&client, cx);
    debugger_ui::init(cx);
    debugger_tools::init(cx);
    feature_flags::FeatureFlagStore::init(cx);

    let system_id = cx.foreground_executor().block_on(system_id).ok();
    let installation_id = cx.foreground_executor().block_on(installation_id).ok();
    let session = cx.foreground_executor().block_on(session);

    let telemetry = client.telemetry();
    telemetry.start(
        system_id.as_ref().map(|id| id.to_string()),
        installation_id.as_ref().map(|id| id.to_string()),
        session.id().to_owned(),
        cx,
    );

    // We should rename these in the future to `first app open`, `first app open for release channel`, and `app open`
    if let (Some(system_id), Some(installation_id)) = (&system_id, &installation_id) {
        match (&system_id, &installation_id) {
            (IdType::New(_), IdType::New(_)) => {
                telemetry::event!("App First Opened");
                telemetry::event!("App First Opened For Release Channel");
            }
            (IdType::Existing(_), IdType::New(_)) => {
                telemetry::event!("App First Opened For Release Channel");
            }
            (_, IdType::Existing(_)) => {
                telemetry::event!("App Opened");
            }
        }
    }
    let app_session = cx.new(|cx| AppSession::new(session, cx));

    let app_state = Arc::new(AppState {
        languages,
        client: client.clone(),
        user_store,
        fs: fs.clone(),
        build_window_options,
        workspace_store,
        node_runtime,
        session: app_session,
    });
    AppState::set_global(app_state.clone(), cx);

    dap_adapters::init(cx);
    extension_host::init(
        extension_host_proxy.clone(),
        app_state.fs.clone(),
        app_state.client.clone(),
        app_state.node_runtime.clone(),
        cx,
    );

    theme_settings::init(theme::LoadThemes::All(Box::new(Assets)), cx);
    eager_load_active_theme(fs.clone(), cx);
    theme_extension::init(
        extension_host_proxy,
        ThemeRegistry::global(cx),
        cx.background_executor().clone(),
    );
    command_palette::init(cx);
    bongos_extensions::init_reconcile(cx);

    app_state
}

/// Group four: the views, actions, windows and open handling.
fn init_ui(inputs: UiInputs, app_state: Arc<AppState>, cx: &mut App) {
    let UiInputs {
        args,
        open_listener,
        mut open_rx,
        took_instance_lock,
    } = inputs;
    bongos_workflow_ui::init(cx);
    bongos_hosted_ui::init(cx);
    bongos_hosted_ui::register_openers(cx);
    bongos_supervision_ui::heal_command::init(cx);
    let copilot_chat_configuration = copilot_chat::CopilotChatConfiguration {
        enterprise_uri: language::language_settings::all_language_settings(None, cx)
            .edit_predictions
            .copilot
            .enterprise_uri
            .clone(),
    };
    copilot_chat::init(
        app_state.fs.clone(),
        app_state.client.http_client(),
        copilot_chat_configuration,
        cx,
    );

    copilot_ui::init(&app_state, cx);
    language_model::init(cx);
    language_models::init(app_state.client.clone(), cx);
    ai_settings::init(cx);
    edit_prediction_ui::init(cx);
    snippet_provider::init(cx);
    edit_prediction_registry::init(app_state.client.clone(), cx);
    zed::watch_user_agents_md(app_state.fs.clone(), cx);

    recent_projects::init(cx);

    load_embedded_fonts(cx);

    editor::init(cx);
    image_viewer::init(cx);
    diagnostics::init(cx);

    audio::init(cx);
    workspace::init(app_state.clone(), cx);
    ui_prompt::init(cx);

    go_to_line::init(cx);
    file_finder::init(cx);
    outline::init(cx);
    project_symbols::init(cx);
    project_panel::init(cx);
    outline_panel::init(cx);
    tasks_ui::init(cx);
    snippets_ui::init(cx);
    search::init(cx);
    cx.set_global(workspace::PaneSearchBarCallbacks {
        setup_search_bar: |languages, toolbar, window, cx| {
            let search_bar = cx.new(|cx| search::BufferSearchBar::new(languages, window, cx));
            toolbar.update(cx, |toolbar, cx| {
                toolbar.add_item(search_bar, window, cx);
            });
        },
        wrap_div_with_search_actions: search::buffer_search::register_pane_search_actions,
    });
    vim::init(cx);
    terminal_view::init(cx);
    encoding_selector::init(cx);
    language_selector::init(cx);
    line_ending_selector::init(cx);
    toolchain_selector::init(cx);
    theme_selector::init(cx);
    settings_profile_selector::init(cx);
    language_tools::init(cx);
    title_bar::init(cx);
    git_ui::init(cx);
    markdown_preview::init(cx);
    csv_preview::init(cx);
    svg_preview::init(cx);
    settings_ui::init(cx);
    keymap_editor::init(cx);
    extensions_ui::init(cx);
    edit_prediction::init(cx);
    inspector_ui::init(app_state.clone(), cx);
    json_schema_store::init(cx);
    miniprofiler_ui::init(*STARTUP_TIME.get().unwrap(), cx);
    which_key::init(cx);
    bongos_minibuffer::init(cx);
    bongos_settings_editor::init(cx);
    bongos_setup::init(cx);
    bongos_setup::startup::init(cx);
    bongos_emacs::init(cx);
    bongos_window::init(cx);
    bongos_navigation::init(cx);
    bongos_buffers_core::init(cx);
    bongos_buffers::init(cx);
    bongos_buffer_list::init(cx);
    bongos_modes::init(cx);
    bongos_project_view::init(cx);
    bongos_runners::init(cx);
    bongos_save_flow::init(cx);
    bongos_avy::init(cx);
    bongos_undo_tree::init(cx);
    bongos_isearch::init(cx);
    bongos_query_replace::init(cx);
    bongos_search_face::init(cx);
    bongos_server::init(cx);
    // Before any window opens, so no buffer of this run can overwrite one of the files.
    let recovery_leftovers = bongos_server::set_aside_leftovers(took_instance_lock, cx);
    zed::install_isearch_kill_source(cx);
    #[cfg(target_os = "windows")]
    etw_tracing::init(cx);

    cx.observe_global::<SettingsStore>({
        let http = app_state.client.http_client();
        let client = app_state.client.clone();
        move |cx| {
            for &mut window in cx.windows().iter_mut() {
                let background_appearance = cx.theme().window_background_appearance();
                window
                    .update(cx, |_, window, _| {
                        window.set_background_appearance(background_appearance)
                    })
                    .ok();
            }

            cx.set_text_rendering_mode(
                match WorkspaceSettings::get_global(cx).text_rendering_mode {
                    settings::TextRenderingMode::PlatformDefault => {
                        gpui::TextRenderingMode::PlatformDefault
                    }
                    settings::TextRenderingMode::Subpixel => gpui::TextRenderingMode::Subpixel,
                    settings::TextRenderingMode::Grayscale => gpui::TextRenderingMode::Grayscale,
                },
            );

            let new_host = &client::ClientSettings::get_global(cx).server_url;
            if &http.base_url() != new_host {
                http.set_base_url(new_host);
                if client.status().borrow().is_connected() {
                    client.reconnect(&cx.to_async());
                }
            }
        }
    })
    .detach();
    app_state.languages.set_theme(cx.theme().clone());
    cx.observe_global::<GlobalTheme>({
        let languages = app_state.languages.clone();
        move |cx| {
            languages.set_theme(cx.theme().clone());
        }
    })
    .detach();
    telemetry::event!(
        "Settings Changed",
        setting = "theme",
        value = cx.theme().name.to_string()
    );
    telemetry::event!(
        "Settings Changed",
        setting = "keymap",
        value = BaseKeymap::get_global(cx).to_string()
    );
    app_state.client.telemetry().flush_events().detach();

    let fs = app_state.fs.clone();
    load_user_themes_in_background(fs.clone(), cx);
    watch_themes(fs.clone(), cx);
    #[cfg(debug_assertions)]
    watch_languages(fs.clone(), app_state.languages.clone(), cx);

    zed::menus::set_menus(cx);
    zed::menus::init(cx);

    initialize_workspace(app_state.clone(), cx);
    cx.on_action({
        let app_state = app_state.clone();
        move |_: &bongos_server::survival::EnsureWindow, cx| {
            ensure_window(app_state.clone(), cx).detach();
        }
    });

    cx.activate(true);

    let urls: Vec<_> = args
        .paths_or_urls
        .iter()
        .map(|arg| parse_url_arg(arg))
        .collect();

    // Check if any diff paths are directories to determine diff_all mode
    let diff_all_mode = args
        .diff
        .chunks(2)
        .any(|pair| Path::new(&pair[0]).is_dir() || Path::new(&pair[1]).is_dir());

    let diff_paths: Vec<[String; 2]> = args
        .diff
        .chunks(2)
        .map(|chunk| [chunk[0].clone(), chunk[1].clone()])
        .collect();

    if !urls.is_empty() || !diff_paths.is_empty() {
        open_listener.open(RawOpenRequest {
            urls,
            diff_paths,
            diff_all: diff_all_mode,
            ..Default::default()
        })
    }

    let (current_session_id, last_session_id) = {
        let session = app_state.session.read(cx);
        (
            session.id().to_owned(),
            session.last_session_id().map(|id| id.to_owned()),
        )
    };

    let restore_task = match open_rx
        .try_recv()
        .ok()
        .and_then(|request| OpenRequest::parse(request, cx).log_err())
    {
        Some(request) if request.is_focus_app_only() => cx.spawn({
            let app_state = app_state.clone();
            async move |cx| {
                if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                    fail_to_open_window_async(e, cx)
                }
            }
        }),
        Some(request) => {
            handle_open_request(request, app_state.clone(), cx);
            Task::ready(())
        }
        None => cx.spawn({
            let app_state = app_state.clone();
            async move |cx| {
                if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                    fail_to_open_window_async(e, cx)
                }
            }
        }),
    };

    cx.spawn({
        let db = workspace::WorkspaceDb::global(cx);
        let fs = app_state.fs.clone();
        let kvp = KeyValueStore::global(cx);
        async move |cx| {
            restore_task.await;
            // The first window's offers start here, the recovery offer first, and the login
            // offer once that one is over, so the two questions never overlap.
            let recovery_done = recovery_leftovers.map(|leftovers| {
                let fs = fs.clone();
                cx.update(|cx| bongos_server::offer_recovery_at_first_window(leftovers, fs, cx))
            });
            if took_instance_lock {
                cx.spawn(async move |cx| {
                    if let Some(recovery_done) = recovery_done {
                        recovery_done.await.ok();
                    }
                    // The first-run setup flow takes the keys while it is open.
                    cx.update(|cx| bongos_setup::startup::first_run_flow_closed(cx))
                        .await
                        .ok();
                    cx.update(|cx| bongos_server::offer_login_at_first_window(kvp, cx))
                        .await
                        .ok();
                })
                .detach();
            }
            db.garbage_collect_workspaces(
                fs.as_ref(),
                &current_session_id,
                last_session_id.as_deref(),
            )
            .await
        }
    })
    .detach_and_log_err(cx);

    let app_state = app_state.clone();

    cx.spawn(async move |cx| {
        while let Some(urls) = open_rx.next().await {
            cx.update(|cx| {
                if let Some(request) = OpenRequest::parse(urls, cx).log_err() {
                    handle_open_request(request, app_state.clone(), cx);
                }
            });
        }
    })
    .detach();
}

fn handle_open_request(request: OpenRequest, app_state: Arc<AppState>, cx: &mut App) {
    if let Some(kind) = request.kind {
        match kind {
            OpenRequestKind::CliConnection(connection) => {
                cx.spawn(async move |cx| handle_cli_connection(connection, app_state, cx).await)
                    .detach();
            }
            OpenRequestKind::FocusApp => {
                cx.spawn(async move |cx| {
                    if workspace::activate_any_workspace_window(cx).is_some() {
                        return anyhow::Ok(());
                    }
                    restore_or_create_workspace(app_state, cx).await
                })
                .detach_and_log_err(cx);
            }
            OpenRequestKind::Notification { target } => {
                bongos_notify::open_target(&target, cx);
            }
            OpenRequestKind::Extension { extension_id } => {
                cx.spawn(async move |cx| {
                    let workspace =
                        workspace::get_any_active_multi_workspace(app_state, cx.clone()).await?;
                    workspace.update(cx, |_, window, cx| {
                        window.dispatch_action(
                            Box::new(zed_actions::Extensions {
                                category_filter: None,
                                id: Some(extension_id),
                            }),
                            cx,
                        );
                    })
                })
                .detach_and_log_err(cx);
            }
            OpenRequestKind::DockMenuAction { index } => {
                cx.perform_dock_menu_action(index);
            }
            OpenRequestKind::BuiltinJsonSchema { schema_path } => {
                workspace::with_active_or_new_workspace(cx, |_workspace, window, cx| {
                    cx.spawn_in(window, async move |workspace, cx| {
                        let res = async move {
                            let json = app_state.languages.language_for_name("JSONC").await.ok();
                            let lsp_store = workspace.update(cx, |workspace, cx| {
                                workspace
                                    .project()
                                    .update(cx, |project, _| project.lsp_store())
                            })?;
                            let uri = format!("bongos://schemas/{}", schema_path);
                            let json_schema_content =
                                json_schema_store::handle_schema_request(lsp_store, uri, cx)
                                    .await?;
                            let json_schema_value: serde_json::Value =
                                serde_json::from_str(&json_schema_content)
                                    .context("Failed to parse JSON Schema")?;
                            let json_schema_content =
                                serde_json::to_string_pretty(&json_schema_value)
                                    .context("Failed to serialize JSON Schema as JSON")?;
                            let buffer_task = workspace.update(cx, |workspace, cx| {
                                workspace.project().update(cx, |project, cx| {
                                    project.create_buffer(json, false, cx)
                                })
                            })?;

                            let buffer = buffer_task.await?;

                            workspace.update_in(cx, |workspace, window, cx| {
                                buffer.update(cx, |buffer, cx| {
                                    buffer.edit([(0..0, json_schema_content)], None, cx);
                                    buffer.edit(
                                        [(0..0, format!("// {} JSON Schema\n", schema_path))],
                                        None,
                                        cx,
                                    );
                                });

                                workspace.add_item_to_active_pane(
                                    Box::new(cx.new(|cx| {
                                        let mut editor =
                                            editor::Editor::for_buffer(buffer, None, window, cx);
                                        editor.set_read_only(true);
                                        editor
                                    })),
                                    None,
                                    true,
                                    window,
                                    cx,
                                );
                            })
                        }
                        .await;
                        res.context("Failed to open builtin JSON Schema").log_err();
                    })
                    .detach();
                });
            }
            OpenRequestKind::Setting { setting_path } => {
                // bongos://settings/languages/$(language)/tab_size  - DONT SUPPORT
                // bongos://settings/languages/Rust/tab_size  - SUPPORT
                // languages.$(language).tab_size
                // [ languages $(language) tab_size]
                cx.spawn(async move |cx| {
                    let workspace =
                        workspace::get_any_active_multi_workspace(app_state, cx.clone()).await?;

                    workspace.update(cx, |_, window, cx| match setting_path {
                        None => window.dispatch_action(Box::new(zed_actions::OpenSettings), cx),
                        Some(setting_path) => window.dispatch_action(
                            Box::new(zed_actions::OpenSettingsAt {
                                path: setting_path,
                                target: None,
                            }),
                            cx,
                        ),
                    })
                })
                .detach_and_log_err(cx);
            }
            OpenRequestKind::GitClone { repo_url } => {
                workspace::with_active_or_new_workspace(cx, |_workspace, window, cx| {
                    if window.is_window_active() {
                        clone_and_open(
                            repo_url,
                            cx.weak_entity(),
                            window,
                            cx,
                            Arc::new(|workspace: &mut workspace::Workspace, window, cx| {
                                workspace::buffers::show_surface::<ProjectPanel>(
                                    workspace, true, window, cx,
                                );
                            }),
                        );
                        return;
                    }

                    let subscription = Rc::new(RefCell::new(None));
                    subscription.replace(Some(cx.observe_in(&cx.entity(), window, {
                        let subscription = subscription.clone();
                        let repo_url = repo_url;
                        move |_, workspace_entity, window, cx| {
                            if window.is_window_active() && subscription.take().is_some() {
                                clone_and_open(
                                    repo_url.clone(),
                                    workspace_entity.downgrade(),
                                    window,
                                    cx,
                                    Arc::new(|workspace: &mut workspace::Workspace, window, cx| {
                                        workspace::buffers::show_surface::<ProjectPanel>(
                                            workspace, true, window, cx,
                                        );
                                    }),
                                );
                            }
                        }
                    })));
                });
            }
            OpenRequestKind::GitCommit { sha } => {
                let base_open_options = zed::open_options_for_request(
                    request.open_behavior,
                    &workspace::SerializedWorkspaceLocation::Local,
                    cx,
                );
                cx.spawn(async move |cx| {
                    let paths_with_position =
                        derive_paths_with_position(app_state.fs.as_ref(), request.open_paths).await;
                    let (workspace, _results) = open_paths_with_positions(
                        &paths_with_position,
                        &[],
                        false,
                        app_state,
                        base_open_options,
                        cx,
                    )
                    .await?;

                    workspace
                        .update(cx, |multi_workspace, window, cx| {
                            multi_workspace
                                .workspace()
                                .clone()
                                .update(cx, |workspace, cx| {
                                    let Some(repo) =
                                        workspace.project().read(cx).active_repository(cx)
                                    else {
                                        log::error!("no active repository found for commit view");
                                        return Err(anyhow::anyhow!("no active repository found"));
                                    };

                                    git_ui::commit_view::CommitView::open(
                                        sha,
                                        repo.downgrade(),
                                        workspace.weak_handle(),
                                        None,
                                        None,
                                        window,
                                        cx,
                                    );
                                    Ok(())
                                })
                        })
                        .log_err();

                    anyhow::Ok(())
                })
                .detach_and_log_err(cx);
            }
        }

        return;
    }

    let mut task = None;
    if !request.open_paths.is_empty() || !request.diff_paths.is_empty() {
        let app_state = app_state.clone();
        let base_open_options = zed::open_options_for_request(
            request.open_behavior,
            &workspace::SerializedWorkspaceLocation::Local,
            cx,
        );
        task = Some(cx.spawn(async move |cx| {
            let paths_with_position =
                derive_paths_with_position(app_state.fs.as_ref(), request.open_paths).await;
            let (_window, results) = open_paths_with_positions(
                &paths_with_position,
                &request.diff_paths,
                request.diff_all,
                app_state,
                workspace::OpenOptions {
                    ..base_open_options
                },
                cx,
            )
            .await?;
            for result in results.into_iter().flatten() {
                if let Err(err) = result {
                    log::error!("Error opening path: {err:#}");
                }
            }
            anyhow::Ok(())
        }));
    }

    if let Some(task) = task {
        cx.spawn(async move |cx| {
            if let Err(err) = task.await {
                fail_to_open_window_async(err, cx);
            }
        })
        .detach();
    }
}

async fn system_id() -> Result<IdType> {
    let key_name = "system_id".to_string();
    let db = GlobalKeyValueStore::global();

    if let Ok(Some(system_id)) = db.read_kvp(&key_name) {
        return Ok(IdType::Existing(system_id));
    }

    let system_id = Uuid::new_v4().to_string();

    db.write_kvp(key_name, system_id.clone()).await?;

    Ok(IdType::New(system_id))
}

async fn installation_id(db: KeyValueStore) -> Result<IdType> {
    let legacy_key_name = "device_id".to_string();
    let key_name = "installation_id".to_string();

    // Migrate legacy key to new key
    if let Ok(Some(installation_id)) = db.read_kvp(&legacy_key_name) {
        db.write_kvp(key_name, installation_id.clone()).await?;
        db.delete_kvp(legacy_key_name).await?;
        return Ok(IdType::Existing(installation_id));
    }

    if let Ok(Some(installation_id)) = db.read_kvp(&key_name) {
        return Ok(IdType::Existing(installation_id));
    }

    let installation_id = Uuid::new_v4().to_string();

    db.write_kvp(key_name, installation_id.clone()).await?;

    Ok(IdType::New(installation_id))
}

/// Brings up a window through [`bongos_server::ensure_window`]: focuses the window used most
/// recently, or opens one, with [`restore_or_create_workspace`] when the session kept no window.
/// A failure is logged and returned; the process keeps running.
pub(crate) fn ensure_window(app_state: Arc<AppState>, cx: &mut App) -> Task<Result<()>> {
    let fallback_state = app_state.clone();
    bongos_server::ensure_window(
        app_state,
        move |cx| cx.spawn(async move |cx| restore_or_create_workspace(fallback_state, cx).await),
        cx,
    )
}

pub(crate) async fn restore_or_create_workspace(
    app_state: Arc<AppState>,
    cx: &mut AsyncApp,
) -> Result<()> {
    if let Some(multi_workspaces) = restorable_workspaces(cx, &app_state).await {
        let mut error_count = 0;
        for multi_workspace in multi_workspaces {
            let result = match &multi_workspace.active_workspace.location {
                SerializedWorkspaceLocation::Local => {
                    restore_multiworkspace(multi_workspace, app_state.clone(), cx)
                        .await
                        .map(|_| ())
                }
                SerializedWorkspaceLocation::Remote(_) => {
                    log::warn!(
                        "Skipping restore of a remote workspace: remote projects are not supported"
                    );
                    Ok(())
                }
            };

            if let Err(error) = result {
                log::error!("Failed to restore workspace: {error:#}");
                error_count += 1;
            }
        }

        if error_count > 0 {
            let message = if error_count == 1 {
                "Failed to restore 1 workspace. Check logs for details.".to_string()
            } else {
                format!(
                    "Failed to restore {} workspaces. Check logs for details.",
                    error_count
                )
            };

            // Try to find an active workspace to show the toast
            let toast_shown = cx.update(|cx| {
                if let Some(window) = cx.active_window()
                    && let Some(multi_workspace) = window.downcast::<MultiWorkspace>()
                {
                    multi_workspace
                        .update(cx, |multi_workspace, _, cx| {
                            multi_workspace.workspace().update(cx, |workspace, cx| {
                                workspace.show_toast(
                                    Toast::new(NotificationId::unique::<()>(), message.clone()),
                                    cx,
                                )
                            });
                        })
                        .ok();
                    return true;
                }
                false
            });

            // If we couldn't show a toast (no windows opened successfully),
            // open a fallback empty workspace and show the error there
            if !toast_shown {
                log::error!("All workspace restorations failed. Opening fallback empty workspace.");
                cx.update(|cx| {
                    workspace::open_new(
                        Default::default(),
                        app_state.clone(),
                        cx,
                        |workspace, _window, cx| {
                            workspace.show_toast(
                                Toast::new(NotificationId::unique::<()>(), message),
                                cx,
                            );
                        },
                    )
                })
                .await?;
            }
        }

        // If every request left no window open (for example an unhandled url),
        // error_count stays 0 and the toast fallback above does not trigger.
        // Without this check, the app would exit silently.
        if cx.update(|cx| cx.windows().is_empty()) {
            cx.update(|cx| {
                workspace::open_new(
                    Default::default(),
                    app_state.clone(),
                    cx,
                    |workspace, window, cx| {
                        // The first-run flow is this window's one tab; a scratch buffer would take its
                        // focus.
                        if !bongos_setup::startup::first_run_flow_open(cx) {
                            Editor::new_file(workspace, &Default::default(), window, cx);
                        }
                    },
                )
            })
            .await?;
        }
    } else {
        cx.update(|cx| {
            workspace::open_new(
                Default::default(),
                app_state,
                cx,
                |workspace, window, cx| {
                    // The first-run flow is this window's one tab; a scratch buffer would take its
                    // focus.
                    if !bongos_setup::startup::first_run_flow_open(cx) {
                        Editor::new_file(workspace, &Default::default(), window, cx);
                    }
                },
            )
        })
        .await?;
    }

    Ok(())
}

async fn restorable_workspaces(
    cx: &mut AsyncApp,
    app_state: &Arc<AppState>,
) -> Option<Vec<workspace::SerializedMultiWorkspace>> {
    let locations = restorable_workspace_locations(cx, app_state).await?;
    Some(cx.update(|cx| workspace::read_serialized_multi_workspaces(locations, cx)))
}

pub(crate) async fn restorable_workspace_locations(
    cx: &mut AsyncApp,
    app_state: &Arc<AppState>,
) -> Option<Vec<SessionWorkspace>> {
    let (mut restore_behavior, db) = cx.update(|cx| {
        (
            WorkspaceSettings::get(None, cx).restore_on_startup,
            workspace::WorkspaceDb::global(cx),
        )
    });

    let session_handle = app_state.session.clone();
    let (last_session_id, last_session_window_stack) = cx.update(|cx| {
        let session = session_handle.read(cx);

        (
            session.last_session_id().map(|id| id.to_string()),
            session.last_session_window_stack(),
        )
    });

    if last_session_id.is_none()
        && matches!(
            restore_behavior,
            workspace::RestoreOnStartupBehavior::LastSession
        )
    {
        restore_behavior = workspace::RestoreOnStartupBehavior::LastWorkspace;
    }

    match restore_behavior {
        workspace::RestoreOnStartupBehavior::LastWorkspace => {
            workspace::last_opened_workspace_location(&db, app_state.fs.as_ref())
                .await
                .map(|(workspace_id, location, paths)| {
                    vec![SessionWorkspace {
                        workspace_id,
                        location,
                        paths,
                        window_id: None,
                    }]
                })
        }
        workspace::RestoreOnStartupBehavior::LastSession => {
            if let Some(last_session_id) = last_session_id {
                let ordered = last_session_window_stack.is_some();

                let mut locations = workspace::last_session_workspace_locations(
                    &db,
                    &last_session_id,
                    last_session_window_stack,
                    app_state.fs.as_ref(),
                )
                .await
                .filter(|locations| !locations.is_empty());

                // Since last_session_window_order returns the windows ordered front-to-back
                // we need to open the window that was frontmost last.
                if ordered && let Some(locations) = locations.as_mut() {
                    locations.reverse();
                }

                locations
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(crate) static FORCE_CLI_MODE: LazyLock<bool> = LazyLock::new(|| {
    let env_var = std::env::var(FORCE_CLI_MODE_ENV_VAR_NAME).ok().is_some();
    unsafe { std::env::remove_var(FORCE_CLI_MODE_ENV_VAR_NAME) };
    env_var
});

/// How chat hooks run the report client: this executable with `--chat-report`. Empty when the
/// executable's path is unknown, so no chat gets a channel.
fn chat_channel_config() -> bongos_chat::ChannelConfig {
    let reporter = match std::env::current_exe() {
        Ok(exe) => vec![
            exe.to_string_lossy().into_owned(),
            "--chat-report".to_string(),
        ],
        Err(error) => {
            log::error!("chats: cannot find the bongos executable for chat reports: {error}");
            Vec::new()
        }
    };
    bongos_chat::ChannelConfig { reporter }
}

/// How chat agents run the Slack bridge: this executable, then `--slack`.
fn slack_bridge_program() -> Vec<String> {
    match std::env::current_exe() {
        Ok(exe) => vec![exe.to_string_lossy().into_owned()],
        Err(error) => {
            log::error!("slack: cannot find the bongos executable for chats: {error}");
            Vec::new()
        }
    }
}

fn stdout_is_a_pty() -> bool {
    !*FORCE_CLI_MODE && io::stdout().is_terminal()
}

#[derive(Parser, Debug)]
#[command(name = "bongos", disable_version_flag = true, max_term_width = 100)]
struct Args {
    /// Print the bongos version and the Zed release it was forked from.
    #[arg(long)]
    version: bool,

    /// A sequence of space-separated paths or urls that you want to open.
    ///
    /// Use `path:line:row` syntax to open a file at a specific location.
    /// Non-existing paths and directories will ignore `:line:row` suffix.
    ///
    /// URLs can either be `file://` or `bongos://` scheme.
    paths_or_urls: Vec<String>,

    /// Pairs of file paths to diff. Can be specified multiple times.
    /// When directories are provided, recurses into them and shows all changed files in a single multi-diff view.
    #[arg(long, action = clap::ArgAction::Append, num_args = 2, value_names = ["OLD_PATH", "NEW_PATH"])]
    diff: Vec<String>,

    /// Sets a custom directory for all user data (e.g., database, extensions, logs).
    ///
    /// This overrides the default platform-specific data directory location.
    /// On macOS, the default is `~/Library/Application Support/bongos`.
    /// On Linux/FreeBSD, the default is `$XDG_DATA_HOME/bongos`.
    /// On Windows, the default is `%LOCALAPPDATA%\bongos`.
    #[arg(long, value_name = "DIR", verbatim_doc_comment)]
    user_data_dir: Option<String>,

    /// Prints system specs.
    ///
    /// Useful for reporting a bug that prevents bongos from starting.
    #[arg(long)]
    system_specs: bool,

    /// Run bongos in the foreground, only used on Windows, to match the behavior on macOS.
    #[arg(long)]
    #[cfg(target_os = "windows")]
    #[arg(hide = true)]
    foreground: bool,

    /// The dock action to perform. This is used on Windows only.
    #[arg(long)]
    #[cfg(target_os = "windows")]
    #[arg(hide = true)]
    dock_action: Option<usize>,

    /// Used for SSH/Git password authentication, to remove the need for netcat as a dependency,
    /// by having bongos act like netcat communicating over a Unix socket.
    #[arg(long)]
    #[cfg(not(target_os = "windows"))]
    #[arg(hide = true)]
    askpass: Option<String>,

    /// Sends one chat report over the chat channel socket, for an agent's hooks: `claude-hook`
    /// (reads the hook input on stdin) or `state <running|waiting|idle>`. Takes every word after it.
    #[cfg(not(target_os = "windows"))]
    #[arg(
        long,
        hide = true,
        num_args = 1..,
        allow_hyphen_values = true,
        value_names = ["MODE", "ARGS"]
    )]
    chat_report: Option<Vec<String>>,

    /// Runs one Slack operation for the chat agent this process runs in, over the chat channel
    /// socket: `read`, `channels`, `post` or `post-status`. Takes every word after it.
    #[cfg(not(target_os = "windows"))]
    #[arg(
        long,
        hide = true,
        num_args = 1..,
        allow_hyphen_values = true,
        value_names = ["OP", "ARGS"]
    )]
    slack: Option<Vec<String>>,

    /// Relays an agent's MCP stdio to the IDE's MCP server socket. The socket and token come from
    /// `BONGOS_MCP_SOCKET` and `BONGOS_MCP_TOKEN`.
    #[cfg(not(target_os = "windows"))]
    #[arg(long, hide = true)]
    mcp_bridge: bool,

    #[cfg(not(target_os = "windows"))]
    #[arg(long, help = bongos_attach_model::HELP)]
    agent_attach: bool,

    /// Relays an agent's attach stdio to the IDE; an app that is not attachable says so and exits.
    #[cfg(not(target_os = "windows"))]
    #[arg(long, hide = true)]
    attach_bridge: bool,

    #[arg(long, hide = true)]
    dump_all_actions: bool,

    /// Runs a headless host of the workflow engine for one project, with no window: the project
    /// with this id, or (given no id) the project of the checkout named by `--checkout`.
    #[arg(long, hide = true, value_name = "PROJECT_ID", num_args = 0..=1)]
    engine_host: Option<Option<String>>,

    /// With `--engine-host` and no project id, the checkout of the project's repository whose
    /// `main` says where the project's state lives. Exits 3 when the project cannot run there.
    #[arg(
        long,
        hide = true,
        value_name = "PATH",
        requires = "engine_host",
        conflicts_with_all = ["probe", "read"]
    )]
    checkout: Option<PathBuf>,

    /// Runs the watchers of one project over its writer's snapshot, with no window.
    #[arg(
        long,
        hide = true,
        value_name = "PROJECT_ID",
        conflicts_with = "engine_host"
    )]
    watcher_host: Option<String>,

    /// With `--engine-host`, exits 0 once the engine is initialized and its settings are on.
    #[arg(long, hide = true, requires = "engine_host")]
    probe: bool,

    /// With `--engine-host`, runs one read mode (its name, then its arguments, which may start
    /// with `--`) against the project's store opened for reading only, prints its output and
    /// exits.
    #[arg(
        long,
        hide = true,
        requires = "engine_host",
        conflicts_with = "probe",
        num_args = 1..,
        allow_hyphen_values = true,
        value_names = ["NAME", "ARGS"]
    )]
    read: Option<Vec<String>>,

    /// Output current environment variables as JSON to stdout
    #[arg(long, hide = true)]
    printenv: bool,

    /// Record an ETW trace. Must be run as administrator.
    #[cfg(target_os = "windows")]
    #[arg(long, hide = true)]
    record_etw_trace: bool,

    /// The PID of the bongos process to trace for heap analysis.
    #[cfg(target_os = "windows")]
    #[arg(long, hide = true, allow_hyphen_values = true)]
    etw_zed_pid: Option<i64>,

    /// Output path for the ETW trace file.
    #[cfg(target_os = "windows")]
    #[arg(long, hide = true)]
    etw_output: Option<PathBuf>,

    /// Unix socket path for IPC with the parent bongos process.
    #[cfg(target_os = "windows")]
    #[arg(long, hide = true)]
    etw_socket: Option<String>,
}

#[derive(Clone, Debug)]
enum IdType {
    New(String),
    Existing(String),
}

impl ToString for IdType {
    fn to_string(&self) -> String {
        match self {
            IdType::New(id) | IdType::Existing(id) => id.clone(),
        }
    }
}

#[cfg(unix)]
enum SingleInstance {
    /// No single instance check: a stateless run, or a dev build started without a data directory
    /// override (so `cargo run` beside an installed bongos works).
    Skipped,
    /// This process is the instance.
    Primary(bongos_server_model::InstanceGuard),
    /// Another process is the instance and was handed this launch's paths and URLs, or failed to
    /// take them.
    AlreadyRunning { handed_over: bool },
}

/// Takes the channel's instance lock before the app starts, or hands the paths and URLs of this
/// launch to the process holding it. An instance that holds the lock but never answers on its
/// socket is an error: this process exits rather than run as a second instance. With attach on,
/// the launch is handed over only to an instance listening on its own attach socket; any other
/// running instance is refused and sent nothing.
#[cfg(unix)]
fn claim_single_instance(
    args: &Args,
    attach_mode: bongos_attach_model::AttachMode,
) -> SingleInstance {
    use bongos_attach_model::{AttachMode, RunningInstance, SocketDirInputs, running_instance};
    use bongos_server_model::{Claim, InstanceLocation, LocationInputs, RealClock};

    let inputs = LocationInputs::from_env(args.user_data_dir.as_ref().map(PathBuf::from));
    let overridden = inputs.user_data_dir_flag.is_some() || inputs.env_data_dir.is_some();
    if *zed_env_vars::ZED_STATELESS
        || (*release_channel::RELEASE_CHANNEL == ReleaseChannel::Dev && !overridden)
    {
        return SingleInstance::Skipped;
    }
    let claimed = InstanceLocation::resolve(&inputs)
        .map_err(|error| anyhow::anyhow!(error))
        .and_then(|location| {
            let claim = bongos_server_model::claim(&location, &RealClock::new())?;
            Ok((location, claim))
        });
    match claimed {
        Ok((_, Claim::Primary(guard))) => SingleInstance::Primary(guard),
        Ok((location, Claim::Secondary(_)))
            if attach_mode == AttachMode::On
                && running_instance(
                    bongos_server_model::holder_pid(&location),
                    &SocketDirInputs::from_env(
                        paths::data_dir().clone(),
                        paths::has_custom_data_dir(),
                    ),
                ) == RunningInstance::Refuse =>
        {
            eprintln!("{}", bongos_attach_model::NOT_ATTACHABLE_RUNNING);
            process::exit(1);
        }
        Ok((_, Claim::Secondary(socket))) => SingleInstance::AlreadyRunning {
            handed_over: hand_launch_to_instance(&socket, args),
        },
        Err(error) => {
            log::error!("single instance check failed: {error:#}");
            eprintln!("bongos could not start: {error:#}");
            process::exit(1);
        }
    }
}

/// How long a secondary launch waits for the running instance to answer its request.
#[cfg(unix)]
const HAND_OVER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Hands this launch to the running instance on the wire the command line client uses: an `Open`
/// request carrying the paths, URLs and diffs, so a bare launch raises a window and a diff is
/// opened as one. A launch that already holds a command line client's handshake address (the client
/// started this process and lost the race for the instance lock) passes that address on as is, and
/// the client finishes the exchange itself. Returns whether the hand-over went through; a failure
/// is logged and printed.
#[cfg(unix)]
fn hand_launch_to_instance(socket: &std::os::unix::net::UnixDatagram, args: &Args) -> bool {
    if args
        .paths_or_urls
        .iter()
        .any(|arg| arg.starts_with("bongos-cli://"))
    {
        let mut handed_over = true;
        for arg in &args.paths_or_urls {
            if let Err(error) = socket.send(parse_url_arg(arg).as_bytes()) {
                log::error!("could not hand {arg} to the running bongos: {error}");
                eprintln!("bongos could not reach the running instance: {error}");
                handed_over = false;
            }
        }
        return handed_over;
    }
    if let Err(error) = send_open_request(socket, args) {
        log::error!("could not hand this launch to the running bongos: {error:#}");
        eprintln!("bongos could not reach the running instance: {error:#}");
        return false;
    }
    true
}

#[cfg(unix)]
fn send_open_request(socket: &std::os::unix::net::UnixDatagram, args: &Args) -> anyhow::Result<()> {
    use cli::{CliBehaviorSetting, CliRequest, CliResponse, IpcHandshake, ipc::IpcOneShotServer};

    let absolute = |path: &str| {
        std::fs::canonicalize(path)
            .or_else(|_| std::path::absolute(path))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string())
    };
    let diff_all = args
        .diff
        .chunks(2)
        .any(|pair| Path::new(&pair[0]).is_dir() || Path::new(&pair[1]).is_dir());
    let request = CliRequest::Open {
        paths: Vec::new(),
        urls: args
            .paths_or_urls
            .iter()
            .map(|arg| parse_url_arg(arg))
            .collect(),
        diff_paths: args
            .diff
            .chunks(2)
            .map(|pair| [absolute(&pair[0]), absolute(&pair[1])])
            .collect(),
        diff_all,
        wait: false,
        // The classic behavior never asks which one to use, which a launch with no one to ask
        // would have to answer for the person.
        open_behavior: cli::OpenBehavior::Classic,
        env: None,
        user_data_dir: args.user_data_dir.clone(),
        cwd: std::env::current_dir().ok(),
        new_window: false,
    };

    let (server, server_name) =
        IpcOneShotServer::<IpcHandshake>::new().context("handshake before the hand over")?;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("HandOver".to_string())
        .spawn(move || {
            let exchange = || -> anyhow::Result<()> {
                let (_, handshake) = server.accept().context("handshake after the hand over")?;
                let (tx, rx) = (handshake.requests, handshake.responses);
                tx.send(request)?;
                while let Ok(response) = rx.recv() {
                    match response {
                        CliResponse::Stdout { message } => println!("{message}"),
                        CliResponse::Stderr { message } => eprintln!("{message}"),
                        CliResponse::Exit { .. } => break,
                        CliResponse::PromptOpenBehavior => {
                            tx.send(CliRequest::SetOpenBehavior {
                                behavior: CliBehaviorSetting::ExistingWindow,
                            })?;
                        }
                        CliResponse::Ping
                        | CliResponse::Status { .. }
                        | CliResponse::QuitBlockers(_) => {}
                    }
                }
                Ok(())
            };
            done_tx.send(exchange()).ok();
        })
        .context("starting the hand over")?;

    socket
        .send(format!("bongos-cli://{server_name}").as_bytes())
        .context("sending the hand over address")?;
    done_rx
        .recv_timeout(HAND_OVER_TIMEOUT)
        .map_err(|_| anyhow::anyhow!("no answer within {} s", HAND_OVER_TIMEOUT.as_secs()))?
}

fn parse_url_arg(arg: &str) -> String {
    match std::fs::canonicalize(Path::new(&arg)) {
        Ok(path) => format!("file://{}", path.display()),
        Err(_) => {
            if arg.starts_with("file://")
                || arg.starts_with("bongos://")
                || arg.starts_with("bongos-cli://")
                || arg.starts_with("ssh://")
            {
                arg.into()
            } else {
                format!("file://{arg}")
            }
        }
    }
}

fn load_embedded_fonts(cx: &App) {
    let asset_source = cx.asset_source();
    let font_paths = asset_source.list("fonts").unwrap();
    let embedded_fonts = Mutex::new(Vec::new());
    let executor = cx.background_executor();

    cx.foreground_executor().block_on(executor.scoped(|scope| {
        for font_path in &font_paths {
            if !font_path.ends_with(".ttf") {
                continue;
            }

            scope.spawn(async {
                let font_bytes = asset_source.load(font_path).unwrap().unwrap();
                embedded_fonts.lock().push(font_bytes);
            });
        }
    }));

    cx.text_system()
        .add_fonts(embedded_fonts.into_inner())
        .unwrap();
}

/// Spawns a background task to load the user themes from the themes directory.
fn load_user_themes_in_background(fs: Arc<dyn fs::Fs>, cx: &mut App) {
    cx.spawn({
        let fs = fs.clone();
        async move |cx| {
            let theme_registry = cx.update(|cx| ThemeRegistry::global(cx));
            let themes_dir = paths::themes_dir().as_ref();
            match fs
                .metadata(themes_dir)
                .await
                .ok()
                .flatten()
                .map(|m| m.is_dir)
            {
                Some(is_dir) => {
                    anyhow::ensure!(is_dir, "Themes dir path {themes_dir:?} is not a directory")
                }
                None => {
                    fs.create_dir(themes_dir).await.with_context(|| {
                        format!("Failed to create themes dir at path {themes_dir:?}")
                    })?;
                }
            }

            let mut theme_paths = fs
                .read_dir(themes_dir)
                .await
                .with_context(|| format!("reading themes from {themes_dir:?}"))?;

            while let Some(theme_path) = theme_paths.next().await {
                let Some(theme_path) = theme_path.log_err() else {
                    continue;
                };
                if !theme_settings::is_user_theme_file(&theme_path) {
                    continue;
                }
                let Some(bytes) = fs.load_bytes(&theme_path).await.log_err() else {
                    continue;
                };

                load_user_theme(&theme_registry, &bytes).log_err();
            }

            cx.update(theme_settings::reload_theme);
            anyhow::Ok(())
        }
    })
    .detach_and_log_err(cx);
}

/// Spawns a background task to watch the themes directory for changes.
fn watch_themes(fs: Arc<dyn fs::Fs>, cx: &mut App) {
    use std::time::Duration;
    cx.spawn(async move |cx| {
        let (mut events, _) = fs
            .watch(paths::themes_dir(), Duration::from_millis(100))
            .await;

        while let Some(paths) = events.next().await {
            for event in paths {
                if !theme_settings::is_user_theme_file(&event.path) {
                    continue;
                }
                if fs.metadata(&event.path).await.ok().flatten().is_some() {
                    let theme_registry = cx.update(|cx| ThemeRegistry::global(cx));
                    if let Some(bytes) = fs.load_bytes(&event.path).await.log_err()
                        && load_user_theme(&theme_registry, &bytes).log_err().is_some()
                    {
                        cx.update(theme_settings::reload_theme);
                    }
                }
            }
        }
    })
    .detach()
}

#[cfg(debug_assertions)]
fn watch_languages(fs: Arc<dyn fs::Fs>, languages: Arc<LanguageRegistry>, cx: &mut App) {
    use std::time::Duration;

    cx.background_spawn(async move {
        let languages_src = Path::new("crates/grammars/src");
        let Some(languages_src) = fs.canonicalize(languages_src).await.log_err() else {
            return;
        };

        let (mut events, watcher) = fs.watch(&languages_src, Duration::from_millis(100)).await;

        // add subdirectories since fs.watch is not recursive on Linux
        if let Some(mut paths) = fs.read_dir(&languages_src).await.log_err() {
            while let Some(path) = paths.next().await {
                if let Some(path) = path.log_err()
                    && fs.is_dir(&path).await
                {
                    watcher.add(&path).log_err();
                }
            }
        }

        while let Some(event) = events.next().await {
            let has_language_file = event
                .iter()
                .any(|event| event.path.extension().is_some_and(|ext| ext == "scm"));
            if has_language_file {
                languages.reload();
            }
        }
    })
    .detach();
}

fn dump_all_gpui_actions() {
    #[derive(Debug, serde::Serialize)]
    struct ActionDef {
        name: &'static str,
        human_name: String,
        schema: Option<serde_json::Value>,
        deprecated_aliases: &'static [&'static str],
        deprecation_message: Option<&'static str>,
        documentation: Option<&'static str>,
    }
    let mut generator = settings::KeymapFile::action_schema_generator();
    let mut actions = gpui::generate_list_of_all_registered_actions()
        .map(|action| {
            let schema = (action.json_schema)(&mut generator)
                .map(|s| serde_json::to_value(s).expect("Failed to serialize action schema"));
            ActionDef {
                name: action.name,
                human_name: command_palette::humanize_action_name(action.name),
                schema,
                deprecated_aliases: action.deprecated_aliases,
                deprecation_message: action.deprecation_message,
                documentation: action.documentation,
            }
        })
        .collect::<Vec<ActionDef>>();

    actions.sort_by_key(|a| a.name);

    let schema_definitions = serde_json::to_value(generator.definitions())
        .expect("Failed to serialize schema definitions");

    let output = serde_json::json!({
        "actions": actions,
        "schema_definitions": schema_definitions,
    });

    io::Write::write(
        &mut std::io::stdout(),
        serde_json::to_string_pretty(&output).unwrap().as_bytes(),
    )
    .unwrap();
}

#[cfg(target_os = "windows")]
fn check_for_conpty_dll() {
    use windows::{
        Win32::{Foundation::FreeLibrary, System::LibraryLoader::LoadLibraryW},
        core::w,
    };

    if let Ok(hmodule) = unsafe { LoadLibraryW(w!("conpty.dll")) } {
        unsafe {
            FreeLibrary(hmodule)
                .context("Failed to free conpty.dll")
                .log_err();
        }
    } else {
        log::warn!("Failed to load conpty.dll. Terminal will work with reduced functionality.");
    }
}

fn force_backtrace() {
    let old_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // SAFETY: runs on the panicking thread; the variable is only read by the std backtrace code.
        unsafe { env::set_var("RUST_BACKTRACE", "1") };
        old_hook(info);
        // prevent the macOS crash dialog from popping up
        if cfg!(target_os = "macos") {
            std::process::exit(1);
        }
    }));
}

#[cfg(all(test, unix))]
mod attach_arg_tests {
    use super::{Args, take_attach_env};
    use bongos_attach_model::{ATTACH_ENV, AttachMode, attach_requested};
    use clap::Parser as _;

    #[test]
    fn attach_flags_parse_and_default_false() {
        let none = Args::try_parse_from(["bongos"]).unwrap();
        assert!(!none.agent_attach && !none.attach_bridge);
        let flags = Args::try_parse_from(["bongos", "--agent-attach", "--attach-bridge"]).unwrap();
        assert!(flags.agent_attach && flags.attach_bridge);
    }

    #[test]
    fn variable_alone_gives_on() {
        let env = std::ffi::OsString::from("1");
        let mode = AttachMode::from_requested(attach_requested(false, Some(env.as_os_str())));
        assert_eq!(mode, AttachMode::On);
        let other = std::ffi::OsString::from("true");
        let mode = AttachMode::from_requested(attach_requested(false, Some(other.as_os_str())));
        assert_eq!(mode, AttachMode::Off);
    }

    // The only test that mutates the process environment.
    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test must observe the environment of a real std child process"
    )]
    fn scrubbed_env_is_not_inherited_by_children() {
        unsafe { std::env::set_var(ATTACH_ENV, "1") };
        assert_eq!(take_attach_env().as_deref(), Some("1".as_ref()));
        let out = std::process::Command::new("env").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains(ATTACH_ENV));
        assert_eq!(take_attach_env(), None);
    }
}

#[cfg(test)]
mod url_arg_tests {
    use super::parse_url_arg;

    #[test]
    fn test_ssh_url_argument_is_passed_through() {
        assert_eq!(parse_url_arg("ssh://me@host/tmp"), "ssh://me@host/tmp");
        assert_eq!(parse_url_arg("bongos://open"), "bongos://open");
    }
}

/// `bongos --person-proof <plan document>`: the proof of a person the `github` words of a person's
/// own command acquire, in a headless app of kind person command (see
/// `bongos_engine_start::person_proof`). It runs before the arguments are parsed and exits.
fn run_person_proof_if_invoked() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(plan) = bongos_engine_start::person_proof::requested(&args) else {
        return;
    };
    // The data directory as the app chooses it, for the approvals directory: `$BONGOS_DATA_DIR`.
    if let Some(dir) = bongos_server_model::data_dir_override(None) {
        paths::set_custom_data_dir(&dir);
    }
    bongos_engine_start::person_proof::run(plan)
}
