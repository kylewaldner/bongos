//! A navigation picker session opens in the minibuffer strip, and quick project search opens in the
//! style it is set to.

use gpui::{
    BorrowAppContext as _, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace};

#[gpui::test]
async fn sessions_open_in_the_minibuffer_strip(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_navigation::init(cx);
        app_state
    });
    // The default `minibuffer.enabled_for` routes the pickers to the minibuffer; the strip style
    // is pinned because the default style opens pickers in a centered dialog.
    cx.update(|cx| {
        cx.default_global::<workspace::MinibufferRouting>()
            .set_style(workspace::MinibufferStyle::Minibuffer);
        for host in [
            "switch_buffer",
            "go_to_file",
            "search_buffer_lines",
            "set_style",
        ] {
            assert!(workspace::routes_to_minibuffer(host, cx), "{host}");
        }
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let in_strip = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.modal_layer().read(cx).bottom_modal().is_some()
        })
    };
    assert!(!in_strip(&mut cx));
    cx.dispatch_action(bongos_navigation::actions::SwitchBuffer);
    cx.run_until_parked();
    assert!(in_strip(&mut cx), "the switcher is in the strip");
    cx.dispatch_action(zed_actions::minibuffer::Cancel);
    cx.run_until_parked();
    assert!(!in_strip(&mut cx));
    cx.dispatch_action(bongos_navigation::actions::GoToFile);
    cx.run_until_parked();
    assert!(in_strip(&mut cx), "go to file is in the strip");
}

#[gpui::test]
async fn quick_project_search_opens_in_the_style_it_is_set_to(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_navigation::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.default_global::<workspace::MinibufferRouting>()
            .set_style(workspace::MinibufferStyle::Minibuffer);
        assert!(workspace::routes_to_minibuffer("project_search_quick", cx));
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    for (style, host) in [
        (
            settings::QuickStyleContent::Minibuffer,
            workspace::MinibufferHost::Strip,
        ),
        (
            settings::QuickStyleContent::Modal,
            workspace::MinibufferHost::Dialog,
        ),
    ] {
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.project_search.get_or_insert_default().quick_style = Some(style);
                });
            });
        });
        cx.dispatch_action(bongos_navigation::quick::actions::Quick);
        cx.run_until_parked();
        assert_eq!(
            workspace.read_with(&cx, |workspace, cx| workspace
                .modal_layer()
                .read(cx)
                .minibuffer_modal()),
            Some(host),
            "{style:?}"
        );
        assert!(
            cx.read(|cx| bongos_navigation::registry::current(cx, workspace.entity_id()).is_some())
        );
        cx.dispatch_action(zed_actions::minibuffer::Cancel);
        cx.run_until_parked();
    }
}
