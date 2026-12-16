use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use fs::{FakeFs, Fs as _};
use futures::{
    FutureExt as _,
    channel::oneshot,
    future::{self, BoxFuture},
};
use gpui::{Entity, Subscription, TestAppContext};
use serde_json::json;
use settings::{Settings as _, SettingsStore, WriteMode};
use tempfile::TempDir;
use util::shell_env::CaptureFailure;

use crate::{
    CaptureDriver, EnvChange, EnvMap, EnvSink as _, EnvStatus, RecordingEnv, ServiceHooks, ShellEnvEvent,
    ShellEnvSettings, ShellEnvironment, StartEnv, init_with, service::login_shell,
};

const START_PATH: &str = "/start/bin:/usr/bin";

fn env(vars: &[(&str, &str)]) -> EnvMap {
    vars.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Sets the flag when dropped, as the real driver kills the shell when its future is dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A capture the fake driver was asked for; the test answers it through `reply`.
struct PendingCapture {
    shell: PathBuf,
    directory: PathBuf,
    reply: oneshot::Sender<Result<EnvMap, CaptureFailure>>,
    dropped: Arc<AtomicBool>,
}

#[derive(Default)]
struct FakeDriver {
    calls: AtomicUsize,
    pending: Mutex<Vec<PendingCapture>>,
}

impl FakeDriver {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn take(&self) -> Vec<PendingCapture> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }

    fn take_one(&self) -> PendingCapture {
        let mut pending = self.take();
        assert_eq!(pending.len(), 1, "expected one capture");
        pending.remove(0)
    }
}

impl CaptureDriver for FakeDriver {
    fn capture(
        &self,
        shell: PathBuf,
        directory: PathBuf,
        deadline: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<EnvMap, CaptureFailure>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (reply, answer) = oneshot::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        self.pending.lock().unwrap().push(PendingCapture {
            shell,
            directory,
            reply,
            dropped: dropped.clone(),
        });
        let flag = DropFlag(dropped);
        async move {
            let _flag = flag;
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

struct Harness {
    fs: Arc<FakeFs>,
    home: TempDir,
    driver: Arc<FakeDriver>,
    sink: Arc<RecordingEnv>,
    start: StartEnv,
    environment: Entity<ShellEnvironment>,
    events: Rc<RefCell<Vec<(u64, EnvStatus)>>>,
    _subscription: Subscription,
}

impl Harness {
    fn shell(&self) -> PathBuf {
        self.home.path().join("login-shell")
    }

    fn extra(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn status(&self, cx: &TestAppContext) -> EnvStatus {
        self.environment
            .read_with(cx, |environment, _| environment.state().status.clone())
    }

    fn generation(&self, cx: &TestAppContext) -> u64 {
        self.environment
            .read_with(cx, |environment, _| environment.state().generation)
    }

    fn events(&self) -> Vec<(u64, EnvStatus)> {
        self.events.borrow().clone()
    }

    /// Writes the user settings file as a hand edit would, and lets the watcher load it.
    async fn edit_settings(&self, text: &str, cx: &mut TestAppContext) {
        self.fs
            .insert_file(paths::settings_file(), text.as_bytes().to_vec())
            .await;
        settle(cx);
    }

    /// The settings editor's Apply: loads the user file and counts an Apply.
    fn apply(&self, cx: &mut TestAppContext) {
        let fs = self.fs.clone();
        let _done = cx.update(|cx| cx.global::<SettingsStore>().apply_user_file(fs));
        settle(cx);
    }
}

/// Lets the settings watcher deliver pending events, past its debounce.
fn settle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
}

struct Setup<'a> {
    settings: Option<&'a str>,
    with_shell: bool,
    passwd_shell: Option<PathBuf>,
}

impl Default for Setup<'_> {
    fn default() -> Self {
        Self {
            settings: None,
            with_shell: true,
            passwd_shell: None,
        }
    }
}

async fn start_service(setup: Setup<'_>, cx: &mut TestAppContext) -> Harness {
    let home = tempfile::tempdir().unwrap();
    let shell = home.path().join("login-shell");
    std::fs::write(&shell, "").unwrap();
    for folder in ["extra", "extra2"] {
        std::fs::create_dir(home.path().join(folder)).unwrap();
    }

    let fs = FakeFs::new(cx.background_executor.clone());
    let settings_path = paths::settings_file().clone();
    fs.create_dir(settings_path.parent().unwrap())
        .await
        .unwrap();
    if let Some(text) = setup.settings {
        fs.insert_file(&settings_path, text.as_bytes().to_vec())
            .await;
    }
    cx.update(|cx| {
        let mut store = SettingsStore::new(cx, &settings::default_settings());
        store.watch_settings_files(fs.clone(), cx, |_, _, _| {});
        cx.set_global(store);
    });
    settle(cx);

    let mut start = env(&[("PATH", START_PATH), ("KEEP", "start")]);
    if setup.with_shell {
        start.insert("SHELL".to_string(), shell.to_string_lossy().into_owned());
    }
    let start = StartEnv::from_map(start);
    let driver = Arc::new(FakeDriver::default());
    let sink = Arc::new(RecordingEnv::new(start.0.clone()));
    let passwd_shell = setup.passwd_shell;
    let hooks = ServiceHooks {
        home_dir: home.path().to_path_buf(),
        passwd_shell: Arc::new(move || passwd_shell.clone()),
        deadline: Box::new(|_| future::pending().boxed()),
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let (environment, subscription) = cx.update(|cx| {
        init_with(start.clone(), driver.clone(), sink.clone(), hooks, cx);
        let environment = ShellEnvironment::global(cx).unwrap();
        let subscription = cx.subscribe(&environment, {
            let events = events.clone();
            move |environment, event: &ShellEnvEvent, cx| {
                let ShellEnvEvent::Changed { generation } = event;
                let state = environment.read(cx).state();
                assert_eq!(state.generation, *generation);
                events
                    .borrow_mut()
                    .push((*generation, state.status.clone()));
            }
        });
        (environment, subscription)
    });

    Harness {
        fs,
        home,
        driver,
        sink,
        start,
        environment,
        events,
        _subscription: subscription,
    }
}

fn settings_json(inherit: bool, extra_paths: &[&Path]) -> String {
    json!({
        "shell_environment": {
            "inherit": inherit,
            "extra_paths": extra_paths,
        }
    })
    .to_string()
}

fn path_value(folders: &[&Path]) -> String {
    std::env::join_paths(folders)
        .unwrap()
        .into_string()
        .unwrap()
}

#[gpui::test]
async fn first_run_goes_waiting_then_ready_and_settles(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    assert_eq!(harness.generation(cx), 1);
    assert_eq!(harness.status(cx), EnvStatus::Waiting);
    let settled = harness
        .environment
        .read_with(cx, |environment, _| environment.settled());

    cx.run_until_parked();
    assert_eq!(harness.status(cx), EnvStatus::Waiting);
    assert!(settled.clone().now_or_never().is_none());

    let capture = harness.driver.take_one();
    assert_eq!(capture.shell, harness.shell());
    assert_eq!(capture.directory, harness.home.path());
    capture
        .reply
        .send(Ok(env(&[("PATH", "/shell/bin"), ("EDITOR", "vim")])))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(harness.events(), vec![(1, EnvStatus::Ready)]);
    assert!(settled.now_or_never().is_some());
    let current = harness.sink.current();
    assert_eq!(current.get("EDITOR").map(String::as_str), Some("vim"));
    assert_eq!(
        current.get("PATH").map(String::as_str),
        Some("/shell/bin:/start/bin:/usr/bin")
    );
    harness.environment.read_with(cx, |environment, _| {
        let state = environment.state();
        assert_eq!(state.shell, Some(harness.shell()));
        assert_eq!(*state.vars, current);
        assert_eq!(
            state.path,
            ["/shell/bin", "/start/bin", "/usr/bin"].map(PathBuf::from)
        );
    });
}

#[gpui::test]
async fn off_never_calls_the_driver_and_keeps_start_path(cx: &mut TestAppContext) {
    let text = settings_json(false, &[]);
    let harness = start_service(
        Setup {
            settings: Some(&text),
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();

    assert_eq!(harness.driver.calls(), 0);
    assert_eq!(harness.status(cx), EnvStatus::Off);
    assert_eq!(harness.sink.current(), harness.start.0);
    assert_eq!(
        harness.sink.current().get("PATH").map(String::as_str),
        Some(START_PATH)
    );
    harness.environment.read_with(cx, |environment, _| {
        assert_eq!(environment.state().shell, None)
    });
}

#[gpui::test]
async fn on_then_off_restores_start_and_removes_only_captured(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    cx.run_until_parked();
    harness
        .driver
        .take_one()
        .reply
        .send(Ok(env(&[
            ("PATH", "/shell/bin"),
            ("EDITOR", "vim"),
            ("KEEP", "shell"),
        ])))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(harness.status(cx), EnvStatus::Ready);

    harness
        .edit_settings(&settings_json(false, &[]), cx)
        .await;

    assert_eq!(harness.status(cx), EnvStatus::Off);
    assert_eq!(harness.generation(cx), 2);
    assert_eq!(harness.driver.calls(), 1);
    assert_eq!(harness.sink.current(), harness.start.0);
    assert_eq!(
        harness.sink.applied().last().unwrap(),
        &vec![
            EnvChange::Remove {
                key: "EDITOR".into()
            },
            EnvChange::Set {
                key: "KEEP".into(),
                value: "start".into()
            },
            EnvChange::Set {
                key: "PATH".into(),
                value: START_PATH.into()
            },
        ]
    );
}

#[gpui::test]
async fn failure_keeps_start_plus_extras(cx: &mut TestAppContext) {
    let home_extra = tempfile::tempdir().unwrap();
    let text = settings_json(true, &[home_extra.path()]);
    let harness = start_service(
        Setup {
            settings: Some(&text),
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();
    let failure = CaptureFailure::ExitedWithoutEnvironment {
        status: Some(1),
        stderr_tail: String::new(),
    };
    harness
        .driver
        .take_one()
        .reply
        .send(Err(failure.clone()))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(harness.status(cx), EnvStatus::Failed(failure));
    let mut expected = harness.start.0.clone();
    expected.insert(
        "PATH".to_string(),
        path_value(&[
            home_extra.path(),
            Path::new("/start/bin"),
            Path::new("/usr/bin"),
        ]),
    );
    assert_eq!(harness.sink.current(), expected);
}

#[gpui::test]
async fn apply_reruns_with_unchanged_settings(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    cx.run_until_parked();
    harness
        .driver
        .take_one()
        .reply
        .send(Ok(env(&[("PATH", "/shell/bin")])))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(harness.status(cx), EnvStatus::Ready);

    harness.apply(cx);

    assert_eq!(harness.driver.calls(), 2);
    assert_eq!(harness.generation(cx), 2);
    assert_eq!(harness.status(cx), EnvStatus::Waiting);
    harness
        .driver
        .take_one()
        .reply
        .send(Ok(env(&[("PATH", "/shell/bin")])))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        harness.events(),
        vec![
            (1, EnvStatus::Ready),
            (2, EnvStatus::Waiting),
            (2, EnvStatus::Ready)
        ]
    );
}

#[gpui::test]
async fn load_changing_extra_paths_reruns_and_held_save_does_not(cx: &mut TestAppContext) {
    let off = settings_json(false, &[]);
    let harness = start_service(
        Setup {
            settings: Some(&off),
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();
    assert_eq!(harness.generation(cx), 1);

    let extra = harness.extra("extra");
    let with_extra = settings_json(false, &[&extra]);
    harness.edit_settings(&with_extra, cx).await;
    assert_eq!(harness.generation(cx), 2);
    assert_eq!(
        harness.sink.current().get("PATH"),
        Some(&path_value(&[
            &extra,
            Path::new("/start/bin"),
            Path::new("/usr/bin")
        ]))
    );

    let extra2 = harness.extra("extra2");
    let held = settings_json(false, &[&extra, &extra2]);
    let written = cx.update(|cx| {
        cx.global::<SettingsStore>().write_user_text(
            harness.fs.clone(),
            with_extra.clone(),
            held.clone(),
            WriteMode::Hold,
        )
    });
    settle(cx);
    assert_eq!(
        written.now_or_never().unwrap().unwrap().unwrap(),
        settings::WriteOutcome::Written
    );
    assert_eq!(harness.generation(cx), 2);
    assert_eq!(harness.events().len(), 3);
    cx.read(|cx| {
        assert_eq!(
            ShellEnvSettings::get_global(cx).extra_paths,
            vec![extra.clone()]
        )
    });
}

#[gpui::test]
async fn run_overtaken_by_newer_run_is_dropped(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    cx.run_until_parked();
    let first = harness.driver.take_one();
    assert!(!first.dropped.load(Ordering::SeqCst));

    harness.apply(cx);
    assert!(first.dropped.load(Ordering::SeqCst));
    assert!(
        first
            .reply
            .send(Ok(env(&[("PATH", "/first/bin")])))
            .is_err()
    );
    let second = harness.driver.take_one();
    second
        .reply
        .send(Ok(env(&[("PATH", "/second/bin")])))
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        harness.events(),
        vec![(2, EnvStatus::Waiting), (2, EnvStatus::Ready)]
    );
    assert_eq!(
        harness.sink.current().get("PATH").map(String::as_str),
        Some("/second/bin:/start/bin:/usr/bin")
    );
}

#[gpui::test]
async fn changed_carries_the_generation(cx: &mut TestAppContext) {
    let off = settings_json(false, &[]);
    let harness = start_service(
        Setup {
            settings: Some(&off),
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();
    harness.apply(cx);
    harness.apply(cx);

    assert_eq!(
        harness.events(),
        vec![
            (1, EnvStatus::Off),
            (2, EnvStatus::Waiting),
            (2, EnvStatus::Off),
            (3, EnvStatus::Waiting),
            (3, EnvStatus::Off),
        ]
    );
}

#[gpui::test]
async fn no_settings_file_uses_defaults(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            ShellEnvSettings::get_global(cx),
            &ShellEnvSettings {
                inherit: true,
                extra_paths: Vec::new(),
            }
        )
    });
    assert_eq!(harness.driver.calls(), 1);
    harness
        .driver
        .take_one()
        .reply
        .send(Ok(env(&[("PATH", "/shell/bin")])))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(harness.status(cx), EnvStatus::Ready);
    assert_eq!(
        harness.sink.current().get("PATH").map(String::as_str),
        Some("/shell/bin:/start/bin:/usr/bin")
    );
}

#[gpui::test]
async fn no_shell_fails_with_no_shell(cx: &mut TestAppContext) {
    let harness = start_service(
        Setup {
            with_shell: false,
            passwd_shell: None,
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();

    assert_eq!(harness.driver.calls(), 0);
    assert_eq!(
        harness.status(cx),
        EnvStatus::Failed(CaptureFailure::NoShell)
    );
    assert_eq!(harness.sink.current(), harness.start.0);
}

#[gpui::test]
async fn passwd_shell_is_asked_without_shell_variable(cx: &mut TestAppContext) {
    let passwd = PathBuf::from("/passwd/shell");
    let harness = start_service(
        Setup {
            with_shell: false,
            passwd_shell: Some(passwd.clone()),
            ..Setup::default()
        },
        cx,
    )
    .await;
    cx.run_until_parked();
    assert_eq!(harness.driver.take_one().shell, passwd);
}

#[gpui::test]
async fn dropped_run_drops_its_capture(cx: &mut TestAppContext) {
    let harness = start_service(Setup::default(), cx).await;
    cx.run_until_parked();
    let capture = harness.driver.take_one();

    harness
        .edit_settings(&settings_json(false, &[]), cx)
        .await;

    assert!(capture.dropped.load(Ordering::SeqCst));
    assert!(capture.reply.is_canceled());
    assert_eq!(harness.status(cx), EnvStatus::Off);
    assert_eq!(harness.sink.current(), harness.start.0);
}

#[test]
fn login_shell_prefers_an_existing_shell_variable() {
    let exists = |path: &Path| path == Path::new("/bin/real");
    let passwd = || Some(PathBuf::from("/passwd/shell"));
    let none = || None;
    assert_eq!(
        login_shell(Some("/bin/real"), &passwd, &exists),
        Some(PathBuf::from("/bin/real"))
    );
    assert_eq!(
        login_shell(Some("/bin/missing"), &passwd, &exists),
        Some(PathBuf::from("/passwd/shell"))
    );
    assert_eq!(
        login_shell(Some("/bin/missing"), &none, &exists),
        Some(PathBuf::from("/bin/missing"))
    );
    assert_eq!(login_shell(Some(""), &none, &exists), None);
    assert_eq!(login_shell(None, &none, &exists), None);
}
