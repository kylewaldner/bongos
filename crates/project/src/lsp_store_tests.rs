use super::{report_shell_env_wait, shell_env_wait};
use bongos_shell_env::{EnvStatus, ShellEnvState, ShellEnvironment};
use gpui::TestAppContext;
use language::BinaryStatus;
use std::sync::{Arc, Mutex};

fn state(status: EnvStatus) -> ShellEnvState {
    ShellEnvState {
        generation: 1,
        status,
        shell: None,
        path: Vec::new(),
        vars: Default::default(),
    }
}

/// Starts a server's wait and returns the statuses it reports and the task running it.
fn start(cx: &mut TestAppContext) -> (Arc<Mutex<Vec<BinaryStatus>>>, gpui::Task<()>) {
    let statuses = Arc::new(Mutex::new(Vec::new()));
    let wait = cx.update(|cx| shell_env_wait(cx));
    let task = cx.executor().spawn({
        let statuses = statuses.clone();
        async move {
            report_shell_env_wait(wait, |status| statuses.lock().unwrap().push(status)).await;
            statuses.lock().unwrap().push(BinaryStatus::Starting);
        }
    });
    (statuses, task)
}

#[gpui::test]
async fn test_server_started_while_waiting_reports_waiting(cx: &mut TestAppContext) {
    cx.update(|cx| ShellEnvironment::for_test(state(EnvStatus::Waiting), cx));
    let (statuses, _task) = start(cx);
    cx.run_until_parked();
    assert_eq!(
        *statuses.lock().unwrap(),
        vec![BinaryStatus::WaitingForShellEnvironment]
    );
}

#[gpui::test]
async fn test_waiting_status_clears_when_environment_is_ready(cx: &mut TestAppContext) {
    let environment = cx.update(|cx| ShellEnvironment::for_test(state(EnvStatus::Waiting), cx));
    let (statuses, task) = start(cx);
    cx.run_until_parked();
    environment.update(cx, |environment, cx| {
        environment.set_state(state(EnvStatus::Ready), cx)
    });
    task.await;
    assert_eq!(
        *statuses.lock().unwrap(),
        vec![
            BinaryStatus::WaitingForShellEnvironment,
            BinaryStatus::None,
            BinaryStatus::Starting,
        ]
    );
}

#[gpui::test]
async fn test_nothing_is_reported_without_a_shell_environment(cx: &mut TestAppContext) {
    let (statuses, task) = start(cx);
    task.await;
    assert_eq!(*statuses.lock().unwrap(), vec![BinaryStatus::Starting]);
}
