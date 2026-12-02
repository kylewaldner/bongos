//! Tests of the quit notice: which scratch buffers it names, the echo in the active window and
//! the single log line written when the app quits.

use std::sync::Arc;

use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::{announce_quit, quit_notice, take_logged_notices};
use crate::registry::{Origin, ScratchBuffers};

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![bongos_minibuffer::MESSAGES.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    take_logged_notices();
    app_state
}

async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn activate(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

/// Creates the scratch buffer `name` holding `chars` characters.
fn scratch(workspace: &Entity<Workspace>, name: &str, chars: usize, cx: &mut VisualTestContext) {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        ScratchBuffers::create(workspace, name, Origin::User, window, cx)
            .expect("a local project creates")
    });
    cx.update(|_, cx| {
        let buffer = editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a singleton");
        buffer.update(cx, |buffer, cx| buffer.set_text("é".repeat(chars), cx));
    });
    cx.run_until_parked();
}

/// Quits the app the way the platform does, with no quit command.
fn shutdown(cx: &mut VisualTestContext) {
    let app: &mut TestAppContext = cx;
    app.update(|cx| cx.shutdown());
}

/// Announces from the app, outside any window update, as the quit command does.
fn announce(cx: &mut VisualTestContext) {
    let app: &mut TestAppContext = cx;
    app.update(announce_quit);
    cx.run_until_parked();
}

fn echoed(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|window, cx| {
        bongos_minibuffer::minibuffer_for_window(window.window_handle(), cx)
            .expect("the window has a strip")
            .read(cx)
            .messages()
            .into_iter()
            .map(|line| line.text.to_string())
            .collect()
    })
}

fn notice(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| quit_notice(cx))
}

#[gpui::test]
async fn nothing_echoes_under_the_threshold(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 200, &mut cx);
    scratch(&workspace, "*sql*", 10, &mut cx);

    assert_eq!(notice(&mut cx), None, "200 characters is not over 200");
    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());
    assert!(take_logged_notices().is_empty());
}

#[gpui::test]
async fn an_app_shutdown_logs_the_notice_once(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 300, &mut cx);
    scratch(&workspace, "*sql*", 10, &mut cx);

    shutdown(&mut cx);
    assert_eq!(
        take_logged_notices(),
        ["Scratch buffers with text will be discarded: *scratch*"]
    );
}

#[gpui::test]
async fn the_notice_names_buffers_in_creation_order_and_echoes_once_without_logging(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx);
    let (first, mut first_cx) = open_window(&app_state, cx).await;
    let (second, mut second_cx) = open_window(&app_state, cx).await;
    scratch(&second, "*sql*", 201, &mut second_cx);
    scratch(&first, "*scratch*", 300, &mut first_cx);
    scratch(&first, "*notes*", 3, &mut first_cx);
    activate(&mut first_cx);
    let active = first_cx.update(|window, cx| (cx.active_window(), window.window_handle()));
    assert_eq!(active.0, Some(active.1), "the first window is active");

    let expected = "Scratch buffers with text will be discarded: *sql*, *scratch*";
    assert_eq!(notice(&mut first_cx).as_deref(), Some(expected));
    announce(&mut first_cx);
    assert_eq!(echoed(&mut first_cx), [expected]);
    assert!(
        echoed(&mut second_cx).is_empty(),
        "only the active window echoes"
    );
    assert!(take_logged_notices().is_empty(), "the echo is not logged");
}

#[gpui::test]
async fn without_an_active_window_the_notice_is_only_logged(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    scratch(&workspace, "*scratch*", 300, &mut cx);
    cx.deactivate_window();

    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());
    assert!(take_logged_notices().is_empty());

    shutdown(&mut cx);
    assert_eq!(
        take_logged_notices(),
        ["Scratch buffers with text will be discarded: *scratch*"]
    );
}

#[gpui::test]
async fn no_scratch_buffers_and_scratch_buffers_off_give_no_notice(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    activate(&mut cx);
    assert_eq!(notice(&mut cx), None);

    scratch(&workspace, "*scratch*", 300, &mut cx);
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    assert_eq!(notice(&mut cx), None);
    announce(&mut cx);
    assert!(echoed(&mut cx).is_empty());

    shutdown(&mut cx);
    assert!(take_logged_notices().is_empty());
}
