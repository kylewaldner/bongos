use std::path::PathBuf;

use bongos_shell_env::{EnvStatus, ShellEnvSettings, ShellEnvState, ShellEnvironment};
use editor::Editor;
use gpui::{Entity, Focusable as _, TestAppContext, WindowHandle};
use project::Project;
use util::shell_env::CaptureFailure;
use workspace::notifications::{NotificationId, dismiss_app_notification};
use workspace::{AppState, MultiWorkspace};
use zed_actions::shell_environment::Show;

use crate::notice::{ShellEnvFailed, message};
use crate::report;

fn state(generation: u64, status: EnvStatus) -> ShellEnvState {
    ShellEnvState {
        generation,
        status,
        shell: Some(PathBuf::from("/bin/zsh")),
        path: vec![PathBuf::from("/opt/tools"), PathBuf::from("/usr/bin")],
        vars: Default::default(),
    }
}

fn failed(generation: u64) -> ShellEnvState {
    state(generation, EnvStatus::Failed(CaptureFailure::NoShell))
}

fn settings(inherit: bool, extra: &[&str]) -> ShellEnvSettings {
    ShellEnvSettings {
        inherit,
        extra_paths: extra.iter().map(PathBuf::from).collect(),
    }
}

fn init_app(cx: &mut TestAppContext) -> std::sync::Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    })
}

async fn add_window(
    app_state: &std::sync::Arc<AppState>,
    cx: &mut TestAppContext,
) -> WindowHandle<MultiWorkspace> {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    // A notice another test left in the process-wide store is not part of this one.
    cx.update(|cx| dismiss_app_notification(&NotificationId::unique::<ShellEnvFailed>(), cx));
    cx.run_until_parked();
    window
}

fn notices(window: &WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> usize {
    window
        .read_with(cx, |multi, cx| {
            multi
                .workspace()
                .read(cx)
                .notification_ids()
                .iter()
                .filter(|id| **id == NotificationId::unique::<ShellEnvFailed>())
                .count()
        })
        .unwrap()
}

fn set(environment: &Entity<ShellEnvironment>, state: ShellEnvState, cx: &mut TestAppContext) {
    environment.update(cx, |environment, cx| environment.set_state(state, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn shell_env_ui_failed_shows_one_notice_per_window(cx: &mut TestAppContext) {
    let app_state = init_app(cx);
    let first = add_window(&app_state, cx).await;
    let second = add_window(&app_state, cx).await;
    let environment = cx.update(|cx| ShellEnvironment::for_test(state(1, EnvStatus::Ready), cx));
    cx.run_until_parked();
    assert_eq!(notices(&first, cx) + notices(&second, cx), 0);

    set(&environment, failed(2), cx);

    assert_eq!(notices(&first, cx), 1);
    assert_eq!(notices(&second, cx), 1);
    assert_eq!(
        message(&failed(2)).as_deref(),
        Some(
            "Could not read the environment from /bin/zsh: no login shell was found. bongos is using the environment it was started with."
        )
    );
}

#[gpui::test]
async fn shell_env_ui_a_second_change_of_one_generation_shows_no_second_notice(
    cx: &mut TestAppContext,
) {
    let app_state = init_app(cx);
    let window = add_window(&app_state, cx).await;
    let environment = cx.update(|cx| ShellEnvironment::for_test(state(1, EnvStatus::Ready), cx));
    set(&environment, failed(2), cx);
    assert_eq!(notices(&window, cx), 1);

    window
        .update(cx, |multi, _, cx| {
            multi.workspace().update(cx, |workspace, cx| {
                workspace.dismiss_notification(&NotificationId::unique::<ShellEnvFailed>(), cx)
            })
        })
        .unwrap();
    set(&environment, failed(2), cx);
    assert_eq!(notices(&window, cx), 0);

    set(&environment, failed(3), cx);
    assert_eq!(notices(&window, cx), 1);
}

#[gpui::test]
async fn shell_env_ui_ready_dismisses_the_notice(cx: &mut TestAppContext) {
    let app_state = init_app(cx);
    let window = add_window(&app_state, cx).await;
    let environment = cx.update(|cx| ShellEnvironment::for_test(state(1, EnvStatus::Ready), cx));
    set(&environment, failed(2), cx);
    assert_eq!(notices(&window, cx), 1);

    set(&environment, state(3, EnvStatus::Ready), cx);

    assert_eq!(notices(&window, cx), 0);
}

#[test]
fn shell_env_ui_report_lists_shell_status_folders_and_path() {
    let ready = report(
        &state(1, EnvStatus::Ready),
        &settings(true, &["/opt/tools"]),
    );
    assert_eq!(
        ready,
        "Shell: /bin/zsh\nInherit: on\nStatus: ready\nExtra folders:\n  /opt/tools\nPATH:\n  /opt/tools\n  /usr/bin\n"
    );

    let mut off = state(1, EnvStatus::Off);
    off.shell = None;
    assert_eq!(
        report(&off, &settings(false, &[])),
        "Shell: none\nInherit: off\nStatus: off\nExtra folders:\nPATH:\n  /opt/tools\n  /usr/bin\n"
    );

    let failed = report(&failed(1), &settings(true, &["/opt/tools", "/nowhere"]));
    assert_eq!(
        failed,
        "Shell: /bin/zsh\nInherit: on\nStatus: failed: no login shell was found\nExtra folders:\n  /opt/tools\n  /nowhere (missing)\nPATH:\n  /opt/tools\n  /usr/bin\n"
    );
}

#[gpui::test]
async fn shell_env_ui_show_opens_a_read_only_buffer(cx: &mut TestAppContext) {
    let app_state = init_app(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx)
    });
    cx.update(|_, cx| ShellEnvironment::for_test(state(1, EnvStatus::Ready), cx));

    cx.dispatch_action(Show);
    cx.run_until_parked();
    let editor = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
        .expect("the report is the active item");
    let (text, read_only) =
        editor.read_with(cx, |editor, cx| (editor.text(cx), editor.read_only(cx)));
    assert!(read_only);
    assert!(text.contains("Status: ready"), "{text}");
}

#[gpui::test]
async fn shell_env_ui_show_again_reads_the_new_state(cx: &mut TestAppContext) {
    let app_state = init_app(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx)
    });
    let environment = cx.update(|_, cx| ShellEnvironment::for_test(state(1, EnvStatus::Ready), cx));
    cx.dispatch_action(Show);
    cx.run_until_parked();

    environment.update(cx, |environment, cx| environment.set_state(failed(2), cx));
    cx.dispatch_action(Show);
    cx.run_until_parked();

    let editor = workspace
        .read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
        .expect("the report is the active item");
    let text = editor.read_with(cx, |editor, cx| editor.text(cx));
    assert!(
        text.contains("Status: failed: no login shell was found"),
        "{text}"
    );
}

#[gpui::test]
async fn shell_env_ui_init_after_the_service_exists_announces_its_failure(
    cx: &mut TestAppContext,
) {
    // The order at startup: the service is set first, then `init` runs.
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        app_state
    });
    let window = add_window(&app_state, cx).await;
    let environment = cx.update(|cx| ShellEnvironment::for_test(failed(1), cx));
    cx.run_until_parked();
    assert_eq!(notices(&window, cx), 0);

    cx.update(crate::init);
    cx.run_until_parked();
    assert_eq!(notices(&window, cx), 1);

    set(&environment, state(2, EnvStatus::Ready), cx);
    assert_eq!(notices(&window, cx), 0);
    set(&environment, failed(3), cx);
    assert_eq!(notices(&window, cx), 1);
}
