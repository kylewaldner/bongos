//! Tests of `buffer list: open from switcher`, which turns the buffer switcher into the full
//! buffer list, keeping what was typed as the name filter.

use std::collections::BTreeSet;

use bongos_buffer_list_model::Line;
use bongos_buffers_core::live;
use bongos_buffers_model::BufferId;
use bongos_navigation::{actions::SwitchBuffer, switcher::close_taking_input};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext, WindowHandle,
};
use project::{FakeFs, Project};
use settings::SettingsStore;
use workspace::{MultiWorkspace, Workspace};

use crate::marks_tests::{init_test, register, state};
use crate::*;

async fn open_window(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![bongos_navigation::switcher::HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn open_switcher_with(text: &str, cx: &mut VisualTestContext) {
    cx.dispatch_action(SwitchBuffer);
    cx.run_until_parked();
    if !text.is_empty() {
        let keys: Vec<String> = text.chars().map(String::from).collect();
        cx.simulate_keystrokes(&keys.join(" "));
        cx.run_until_parked();
    }
}

fn dispatch_open_from_switcher(cx: &mut VisualTestContext) {
    cx.dispatch_action(OpenFromSwitcher);
    cx.run_until_parked();
}

fn list_view(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<BufferListView> {
    cx.read(|cx| {
        let item = workspace
            .read(cx)
            .active_pane()
            .read(cx)
            .active_item()
            .expect("an active item");
        buffer_list_view_of(item.as_ref(), cx).expect("the list is shown")
    })
}

fn rows(view: &Entity<BufferListView>, cx: &mut VisualTestContext) -> BTreeSet<BufferId> {
    cx.read(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Row { row, .. } => Some(row.id),
                Line::Group { .. } => None,
            })
            .collect()
    })
}

fn name_filter(view: &Entity<BufferListView>, cx: &mut VisualTestContext) -> String {
    cx.read(|cx| view.read(cx).model().read(cx).state().name_filter.clone())
}

fn switcher_is_open(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| close_taking_input(workspace, window, cx).is_some())
}

#[gpui::test]
async fn typed_text_becomes_the_name_filter(cx: &mut TestAppContext) {
    init_test(cx);
    let config = register(&state("config.toml"), cx);
    let conf_d = register(&state("conf.d"), cx);
    let other = register(&state("other.txt"), cx);
    let (workspace, mut cx) = open_window(cx).await;
    let cx = &mut cx;

    open_switcher_with("conf", cx);
    dispatch_open_from_switcher(cx);

    assert!(!switcher_is_open(&workspace, cx));
    let view = list_view(&workspace, cx);
    assert_eq!(name_filter(&view, cx), "conf");
    let shown = rows(&view, cx);
    assert_eq!(shown, BTreeSet::from([config, conf_d]));
    assert!(!shown.contains(&other));
}

#[gpui::test]
async fn empty_input_opens_the_list_unfiltered(cx: &mut TestAppContext) {
    init_test(cx);
    let one = register(&state("config.toml"), cx);
    let two = register(&state("other.txt"), cx);
    let (workspace, mut cx) = open_window(cx).await;
    let cx = &mut cx;

    open_switcher_with("", cx);
    dispatch_open_from_switcher(cx);

    assert!(!switcher_is_open(&workspace, cx));
    let view = list_view(&workspace, cx);
    assert_eq!(name_filter(&view, cx), "");
    let shown = rows(&view, cx);
    assert!(shown.contains(&one) && shown.contains(&two));
}

#[gpui::test]
async fn without_a_switcher_it_just_opens_the_list(cx: &mut TestAppContext) {
    init_test(cx);
    let one = register(&state("config.toml"), cx);
    let (workspace, mut cx) = open_window(cx).await;
    let cx = &mut cx;

    dispatch_open_from_switcher(cx);

    let view = list_view(&workspace, cx);
    assert_eq!(name_filter(&view, cx), "");
    assert!(rows(&view, cx).contains(&one));
    let id = cx.read(|cx| list_buffer_id(cx)).expect("the list exists");
    assert!(cx.read(|cx| live::row(id, cx)).is_some());
}
