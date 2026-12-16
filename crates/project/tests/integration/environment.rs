//! The directory environments of a project and the global shell environment.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bongos_shell_env::{EnvStatus, ShellEnvState, ShellEnvironment};
use collections::HashMap;
use futures::FutureExt as _;
use gpui::{AppContext as _, Entity, TestAppContext, WeakEntity};
use project::{EnvironmentProbes, ProjectEnvironment};
use remote::RemoteClient;
use settings::SettingsStore;
use task::Shell;

use super::init_test;

type Env = HashMap<String, String>;

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn path_of(folders: &[&str]) -> String {
    std::env::join_paths(folders)
        .unwrap()
        .into_string()
        .unwrap()
}

/// The fake shell and direnv: counts the runs and answers with fixed values.
struct Fakes {
    captures: Arc<AtomicUsize>,
    direnv_inputs: Arc<parking_lot::Mutex<Vec<Env>>>,
}

fn probes(
    captured: anyhow::Result<Env>,
    direnv: HashMap<String, Option<String>>,
) -> (EnvironmentProbes, Fakes) {
    let captures = Arc::new(AtomicUsize::new(0));
    let direnv_inputs = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let captured = Arc::new(captured.map_err(|error| error.to_string()));
    let probes = EnvironmentProbes {
        capture: Arc::new({
            let captures = captures.clone();
            move |_, _| {
                captures.fetch_add(1, Ordering::SeqCst);
                let captured = captured.clone();
                async move { (*captured).clone().map_err(anyhow::Error::msg) }.boxed()
            }
        }),
        direnv: Arc::new({
            let direnv_inputs = direnv_inputs.clone();
            move |env, _| {
                direnv_inputs.lock().push(env);
                let direnv = direnv.clone();
                async move { Ok(direnv) }.boxed()
            }
        }),
    };
    (
        probes,
        Fakes {
            captures,
            direnv_inputs,
        },
    )
}

fn state(generation: u64, status: EnvStatus, path: &[&str], vars: Env) -> ShellEnvState {
    ShellEnvState {
        generation,
        status,
        shell: None,
        path: path.iter().map(PathBuf::from).collect(),
        vars: Arc::new(vars),
    }
}

/// Settings with `extras` as the extra folders and `load_direnv` as given.
fn set_settings(extras: &[&str], load_direnv: &str, cx: &mut TestAppContext) {
    let json = serde_json::json!({
        "shell_environment": { "extra_paths": extras },
        "load_direnv": load_direnv,
    })
    .to_string();
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.set_user_settings(&json, cx).unwrap();
    });
}

/// A local project environment that runs `probes`. Create it after the global, which it
/// subscribes to.
fn local_environment(
    probes: EnvironmentProbes,
    cx: &mut TestAppContext,
) -> Entity<ProjectEnvironment> {
    cx.new(|cx| {
        let mut environment =
            ProjectEnvironment::new(None, WeakEntity::new_invalid(), None, false, cx);
        environment.set_probes_for_test(probes);
        environment
    })
}

fn directory_environment(
    environment: &Entity<ProjectEnvironment>,
    dir: &Path,
    cx: &mut TestAppContext,
) -> futures::future::Shared<gpui::Task<Option<Env>>> {
    let dir: Arc<Path> = dir.into();
    environment.update(cx, |environment, cx| {
        environment.local_directory_environment(&Shell::System, dir, cx)
    })
}

#[gpui::test]
async fn test_directory_environment_waits_for_shell_environment(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&[], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let global = cx.update(|cx| {
        ShellEnvironment::for_test(state(1, EnvStatus::Waiting, &[], Env::default()), cx)
    });
    let (probes, fakes) = probes(
        Ok(env(&[("PATH", "/usr/bin"), ("FROM", "shell")])),
        HashMap::default(),
    );
    let environment = local_environment(probes, cx);

    let first = directory_environment(&environment, dir.path(), cx);
    cx.run_until_parked();
    let second = directory_environment(&environment, dir.path(), cx);
    cx.run_until_parked();
    assert_eq!(first.clone().now_or_never(), None, "resolved while waiting");
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        0,
        "captured before the base"
    );

    global.update(cx, |global, cx| {
        global.set_state(
            state(1, EnvStatus::Ready, &["/usr/bin"], Env::default()),
            cx,
        )
    });
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first.get("FROM").map(String::as_str), Some("shell"));
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        1,
        "one capture for both callers"
    );
}

#[gpui::test]
async fn test_directory_environment_ready_then_waiting_never_captures(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&[], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let global = cx.update(|cx| {
        ShellEnvironment::for_test(state(1, EnvStatus::Ready, &[], Env::default()), cx)
    });
    let (probes, fakes) = probes(Ok(env(&[("PATH", "")])), HashMap::default());
    let environment = local_environment(probes, cx);

    // The wait future was already resolved when the call spawned; the task then reads Waiting.
    let call = directory_environment(&environment, dir.path(), cx);
    global.update(cx, |global, cx| {
        global.set_state(state(2, EnvStatus::Waiting, &[], Env::default()), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        0,
        "the shell ran while waiting"
    );

    global.update(cx, |global, cx| {
        global.set_state(state(3, EnvStatus::Off, &[], env(&[("BASE", "1")])), cx)
    });
    let result = call.await.unwrap();
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        0,
        "the shell ran after inheriting went off"
    );
    assert_eq!(result.get("BASE").map(String::as_str), Some("1"));
}

#[gpui::test]
async fn test_directory_environment_inherit_off_keeps_base(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&["/extra/a"], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let base_path = path_of(&["/extra/a", "/usr/bin"]);
    cx.update(|cx| {
        ShellEnvironment::for_test(
            state(
                1,
                EnvStatus::Off,
                &["/extra/a", "/usr/bin"],
                env(&[("PATH", &base_path), ("BASE", "1")]),
            ),
            cx,
        )
    });
    let (probes, fakes) = probes(Ok(env(&[("PATH", "")])), HashMap::default());
    let environment = local_environment(probes, cx);

    let result = directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        0,
        "the shell ran while off"
    );
    assert_eq!(result.get("PATH"), Some(&base_path));
    assert_eq!(result.get("BASE").map(String::as_str), Some("1"));
}

#[gpui::test]
async fn test_directory_environment_extras_lead_captured_path(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(
        &["/extra/a", "/extra/b", "/extra/missing"],
        "shell_hook",
        cx,
    );
    let dir = tempfile::tempdir().unwrap();
    // `/extra/missing` does not exist, so the merge left it off PATH.
    cx.update(|cx| {
        ShellEnvironment::for_test(
            state(
                1,
                EnvStatus::Ready,
                &["/extra/a", "/extra/b", "/usr/bin"],
                Env::default(),
            ),
            cx,
        )
    });
    // A profile that rebuilt PATH and moved the extras to its end.
    let captured = path_of(&["/usr/bin", "/extra/b", "/project/bin", "/extra/a"]);
    let (probes, fakes) = probes(Ok(env(&[("PATH", &captured)])), HashMap::default());
    let environment = local_environment(probes, cx);

    let result = directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    assert_eq!(fakes.captures.load(Ordering::SeqCst), 1);
    assert_eq!(
        result.get("PATH"),
        Some(&path_of(&[
            "/extra/a",
            "/extra/b",
            "/usr/bin",
            "/project/bin"
        ]))
    );
}

#[gpui::test]
async fn test_directory_environment_direnv_direct_wins(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&["/extra/a"], "direct", cx);
    let dir = tempfile::tempdir().unwrap();
    let base_path = path_of(&["/extra/a", "/usr/bin"]);
    cx.update(|cx| {
        ShellEnvironment::for_test(
            state(
                1,
                EnvStatus::Off,
                &["/extra/a", "/usr/bin"],
                env(&[("PATH", &base_path), ("FOO", "base"), ("GONE", "x")]),
            ),
            cx,
        )
    });
    let direnv = [
        ("FOO".to_string(), Some("direnv".to_string())),
        ("GONE".to_string(), None),
        (
            "PATH".to_string(),
            Some(path_of(&["/direnv/bin", "/usr/bin"])),
        ),
    ]
    .into_iter()
    .collect();
    let (probes, fakes) = probes(Ok(Env::default()), direnv);
    let environment = local_environment(probes, cx);

    let result = directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    let inputs = fakes.direnv_inputs.lock().clone();
    assert_eq!(inputs.len(), 1);
    assert_eq!(
        inputs[0].get("FOO").map(String::as_str),
        Some("base"),
        "direnv starts from the base"
    );
    assert_eq!(result.get("FOO").map(String::as_str), Some("direnv"));
    assert_eq!(result.get("GONE"), None);
    assert_eq!(
        result.get("PATH"),
        Some(&path_of(&["/extra/a", "/direnv/bin", "/usr/bin"]))
    );
}

#[gpui::test]
async fn test_directory_environment_changed_drops_cache(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&[], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let global = cx.update(|cx| {
        ShellEnvironment::for_test(
            state(1, EnvStatus::Ready, &["/usr/bin"], Env::default()),
            cx,
        )
    });
    let (probes, fakes) = probes(Ok(env(&[("PATH", "/usr/bin")])), HashMap::default());
    let environment = local_environment(probes, cx);

    directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        1,
        "the second call was cached"
    );

    global.update(cx, |global, cx| {
        global.set_state(
            state(2, EnvStatus::Ready, &["/usr/bin"], Env::default()),
            cx,
        )
    });
    cx.run_until_parked();
    directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    assert_eq!(
        fakes.captures.load(Ordering::SeqCst),
        2,
        "Changed kept the cache"
    );
}

#[gpui::test]
async fn test_directory_environment_without_global_unchanged(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&["/extra/a"], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let captured = path_of(&["/usr/bin", "/extra/a"]);
    let (probes, fakes) = probes(Ok(env(&[("PATH", &captured)])), HashMap::default());
    let environment = local_environment(probes, cx);

    let result = directory_environment(&environment, dir.path(), cx)
        .await
        .unwrap();
    assert_eq!(fakes.captures.load(Ordering::SeqCst), 1);
    assert_eq!(
        result.get("PATH"),
        Some(&captured),
        "PATH reordered without a global"
    );
}

#[gpui::test]
async fn test_directory_environment_failed_capture_yields_none(cx: &mut TestAppContext) {
    init_test(cx);
    cx.executor().allow_parking();
    set_settings(&[], "shell_hook", cx);
    let dir = tempfile::tempdir().unwrap();
    let global = cx.update(|cx| {
        ShellEnvironment::for_test(
            state(1, EnvStatus::Ready, &["/usr/bin"], env(&[("BASE", "1")])),
            cx,
        )
    });
    let (probes, _fakes) = probes(Err(anyhow::anyhow!("shell failed")), HashMap::default());
    let environment = local_environment(probes, cx);

    assert_eq!(
        directory_environment(&environment, dir.path(), cx).await,
        None
    );
    global.read_with(cx, |global, _| {
        assert_eq!(
            global.state().vars.get("BASE").map(String::as_str),
            Some("1")
        );
    });
}

#[gpui::test]
async fn test_remote_environment_untouched(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    init_test(cx);
    server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
    set_settings(&["/extra/a"], "direct", cx);
    let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
    let ping_handler = server_cx.new(|_| ());
    server_session.add_request_handler::<rpc::proto::Ping, _, _, _>(
        ping_handler.downgrade(),
        |_, _, _| async { Ok(rpc::proto::Ack {}) },
    );
    drop(connect_guard);
    let remote_client = RemoteClient::connect_mock(opts, cx).await;

    let global = cx.update(|cx| {
        ShellEnvironment::for_test(
            state(1, EnvStatus::Waiting, &["/extra/a"], Env::default()),
            cx,
        )
    });
    let (probes, fakes) = probes(Ok(env(&[("PATH", "/usr/bin")])), HashMap::default());
    let environment = cx.new(|cx| {
        let mut environment = ProjectEnvironment::new(
            None,
            WeakEntity::new_invalid(),
            Some(remote_client.downgrade()),
            true,
            cx,
        );
        environment.set_probes_for_test(probes);
        environment
    });
    let dir: Arc<Path> = Path::new("/remote/project").into();

    let remote = environment.update(cx, |environment, cx| {
        environment.directory_environment(dir.clone(), cx)
    });
    // Answers at once while the global waits, without the extras or a local capture.
    assert_eq!(remote.now_or_never(), Some(Some(Env::default())));

    global.update(cx, |global, cx| {
        global.set_state(
            state(2, EnvStatus::Ready, &["/extra/a"], Env::default()),
            cx,
        )
    });
    cx.run_until_parked();
    let remote = environment.update(cx, |environment, cx| {
        environment.directory_environment(dir.clone(), cx)
    });
    assert_eq!(remote.now_or_never(), Some(Some(Env::default())));
    assert_eq!(fakes.captures.load(Ordering::SeqCst), 0);
}
