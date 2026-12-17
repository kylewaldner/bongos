//! The startup wiring of the shell environment: the window process starts its service without
//! waiting for the capture, the node runtime's signal follows the first capture whether it
//! succeeds or fails, and the engine host starts its own service only when it hosts.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use bongos_engine_start::engine_host::{Mode, init_shell_environment, load_user_settings_from};
use bongos_shell_env::{
    CaptureDriver, EnvMap, EnvSink as _, EnvStatus, RecordingEnv, ServiceHooks, ShellEnvSettings,
    ShellEnvironment, StartEnv, diff, merge,
};
use futures::{
    FutureExt as _,
    channel::oneshot,
    future::{self, BoxFuture},
};
use gpui::{App, TestAppContext};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use util::shell_env::CaptureFailure;
use workspace::MultiWorkspace;

use crate::{shell_env_loaded, start_shell_environment_with, without_consumed_vars};

/// A driver whose captures stay pending until the test answers them.
#[derive(Default)]
struct FakeDriver {
    calls: AtomicUsize,
    replies: Mutex<Vec<oneshot::Sender<Result<EnvMap, CaptureFailure>>>>,
}

impl FakeDriver {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Answers the one capture asked for so far.
    fn answer(&self, result: Result<EnvMap, CaptureFailure>) {
        let mut replies = self
            .replies
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert_eq!(replies.len(), 1, "expected one capture");
        if replies.remove(0).send(result).is_err() {
            panic!("the capture was dropped before its answer");
        }
    }
}

impl CaptureDriver for FakeDriver {
    fn capture(
        &self,
        _shell: PathBuf,
        _directory: PathBuf,
        deadline: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<EnvMap, CaptureFailure>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (reply, answer) = oneshot::channel();
        self.replies
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(reply);
        async move {
            let _deadline = deadline;
            answer.await.unwrap_or_else(|_| {
                Err(CaptureFailure::NotRun {
                    error: "the test dropped the reply".to_string(),
                })
            })
        }
        .boxed()
    }
}

/// One process's service inputs: a temporary home holding a login shell file, a start
/// environment naming it, a pending driver and a recording sink.
struct Inputs {
    home: TempDir,
    start: StartEnv,
    driver: Arc<FakeDriver>,
    sink: Arc<RecordingEnv>,
}

impl Inputs {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("a temporary home");
        let shell = home.path().join("login-shell");
        std::fs::write(&shell, "").expect("the login shell file");
        let start = StartEnv::from_map(env(&[
            ("PATH", "/start/bin:/usr/bin"),
            ("SHELL", &shell.to_string_lossy()),
        ]));
        let sink = Arc::new(RecordingEnv::new(start.0.clone()));
        Self {
            home,
            start,
            driver: Arc::new(FakeDriver::default()),
            sink,
        }
    }

    /// Hooks that never read this machine: the temporary home, no passwd shell, and a deadline
    /// that never comes.
    fn hooks(&self) -> ServiceHooks {
        ServiceHooks {
            home_dir: self.home.path().to_path_buf(),
            passwd_shell: Arc::new(|| None),
            deadline: Box::new(|_| future::pending().boxed()),
        }
    }

    fn start_window(&self, cx: &mut App) -> future::Shared<gpui::Task<()>> {
        start_shell_environment_with(
            self.start.clone(),
            self.driver.clone(),
            self.sink.clone(),
            self.hooks(),
            cx,
        )
    }

    fn start_engine_host(&self, mode: &Mode, cx: &mut App) {
        init_shell_environment(
            mode,
            self.start.clone(),
            self.driver.clone(),
            self.sink.clone(),
            self.hooks(),
            cx,
        );
    }
}

fn env(vars: &[(&str, &str)]) -> EnvMap {
    vars.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// The CLI's flag, which startup removes from the process, is not in the start environment, so
/// the service's changes never set it again for terminals to inherit.
#[test]
fn start_env_leaves_out_the_force_cli_mode_flag() {
    let start = without_consumed_vars(StartEnv::from_map(env(&[
        (cli::FORCE_CLI_MODE_ENV_VAR_NAME, "1"),
        ("PATH", "/usr/bin"),
    ])));
    assert_eq!(start, StartEnv::from_map(env(&[("PATH", "/usr/bin")])));

    // The process after startup: the flag removed, nothing else changed.
    let current = env(&[("PATH", "/usr/bin")]);
    let target = merge(&start, Some(&env(&[("PATH", "/usr/bin")])), &[], &|_| true);
    assert_eq!(diff(&current, &target, &start), Vec::new());
}

fn status(cx: &TestAppContext) -> EnvStatus {
    cx.read(|cx| {
        let environment = ShellEnvironment::global(cx).expect("a shell environment");
        environment.read(cx).state().status.clone()
    })
}

fn with_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
}

#[gpui::test]
async fn window_start_opens_a_workspace_while_the_capture_waits(cx: &mut TestAppContext) {
    let app_state = crate::zed::tests::init_test(cx);
    let inputs = Inputs::new();
    let _settled = cx.update(|cx| inputs.start_window(cx));
    assert_eq!(status(cx), EnvStatus::Waiting);
    // A first run has no user settings file: the defaults hold while the capture waits.
    cx.read(|cx| {
        assert_eq!(
            ShellEnvSettings::get_global(cx),
            &ShellEnvSettings {
                inherit: true,
                extra_paths: Vec::new(),
            }
        );
    });

    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let _window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| cx.windows().len()), 1);
    assert_eq!(status(cx), EnvStatus::Waiting);
    assert_eq!(inputs.driver.calls(), 1);

    inputs
        .driver
        .answer(Ok(env(&[("PATH", "/shell/bin"), ("EDITOR", "vim")])));
    cx.run_until_parked();
    assert_eq!(status(cx), EnvStatus::Ready);
    assert_eq!(
        inputs.sink.current().get("EDITOR").map(String::as_str),
        Some("vim")
    );
}

#[gpui::test]
async fn node_runtime_signal_follows_the_first_capture(cx: &mut TestAppContext) {
    with_settings(cx);
    let inputs = Inputs::new();
    let mut loaded = cx.update(|cx| {
        let settled = inputs.start_window(cx);
        shell_env_loaded(settled, cx)
    });
    cx.run_until_parked();
    assert_eq!(loaded.try_recv(), Ok(None));

    inputs.driver.answer(Ok(env(&[("PATH", "/shell/bin")])));
    cx.run_until_parked();
    assert_eq!(status(cx), EnvStatus::Ready);
    assert_eq!(loaded.try_recv(), Ok(Some(())));
}

#[gpui::test]
async fn node_runtime_signal_resolves_when_the_capture_fails(cx: &mut TestAppContext) {
    with_settings(cx);
    let inputs = Inputs::new();
    let mut loaded = cx.update(|cx| {
        let settled = inputs.start_window(cx);
        shell_env_loaded(settled, cx)
    });
    cx.run_until_parked();
    assert_eq!(loaded.try_recv(), Ok(None));

    let failure = CaptureFailure::NotRun {
        error: "no such file".to_string(),
    };
    inputs.driver.answer(Err(failure.clone()));
    cx.run_until_parked();
    assert_eq!(status(cx), EnvStatus::Failed(failure));
    assert_eq!(loaded.try_recv(), Ok(Some(())));
    assert_eq!(inputs.sink.current(), inputs.start.0);
}

#[gpui::test]
async fn engine_host_honors_inherit_off_from_its_settings_file(cx: &mut TestAppContext) {
    with_settings(cx);
    let inputs = Inputs::new();
    let settings_file = inputs.home.path().join("settings.json");
    std::fs::write(
        &settings_file,
        r#"{ "shell_environment": { "inherit": false } }"#,
    )
    .expect("the settings file");
    cx.update(|cx| {
        if let Err(exit) = load_user_settings_from(&settings_file, cx) {
            panic!("the settings load: {exit:?}");
        }
        inputs.start_engine_host(&Mode::Host, cx);
    });
    cx.run_until_parked();

    assert_eq!(status(cx), EnvStatus::Off);
    assert_eq!(inputs.driver.calls(), 0);
    assert_eq!(inputs.sink.current(), inputs.start.0);
}

#[gpui::test]
async fn engine_host_read_and_probe_start_no_service(cx: &mut TestAppContext) {
    with_settings(cx);
    let inputs = Inputs::new();
    cx.update(|cx| {
        inputs.start_engine_host(&Mode::Probe, cx);
        inputs.start_engine_host(&Mode::Read(vec!["status".to_string()]), cx);
    });
    cx.run_until_parked();

    assert!(cx.read(|cx| ShellEnvironment::global(cx).is_none()));
    assert_eq!(inputs.driver.calls(), 0);
    assert!(inputs.sink.applied().is_empty());
}

#[gpui::test]
async fn window_and_engine_host_each_run_their_own_service(
    window_cx: &mut TestAppContext,
    host_cx: &mut TestAppContext,
) {
    with_settings(window_cx);
    with_settings(host_cx);
    let window = Inputs::new();
    let host = Inputs::new();
    let _settled = window_cx.update(|cx| window.start_window(cx));
    host_cx.update(|cx| host.start_engine_host(&Mode::Host, cx));
    window_cx.run_until_parked();
    host_cx.run_until_parked();
    assert_eq!(window.driver.calls(), 1);
    assert_eq!(host.driver.calls(), 1);

    window.driver.answer(Ok(env(&[("PATH", "/shell/bin")])));
    window_cx.run_until_parked();
    host_cx.run_until_parked();
    assert_eq!(status(window_cx), EnvStatus::Ready);
    assert_eq!(status(host_cx), EnvStatus::Waiting);
    assert_eq!(host.sink.current(), host.start.0);
    assert_eq!(
        window.sink.current().get("PATH").map(String::as_str),
        Some("/shell/bin:/start/bin:/usr/bin")
    );
}
