//! Tests of narrowing the list by name (`/`) and of the prompts that choose a mode or a project
//! to filter by (`f m`, `f p`): they open in the minibuffer's strip by default and take their
//! keys as text.

use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use bongos_buffer_list_model::Line;
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::BufferId;
use bongos_minibuffer::{ReadKeyView, SessionView};
use gpui::{AnyWindowHandle, BorrowAppContext as _, Entity, TestAppContext};
use project::{FakeFs, Fs as _, Project};
use settings::{KeymapFile, SettingsStore};
use workspace::{MinibufferHost, Workspace, routes_to_minibuffer};

use crate::marks_tests::{
    TestKind, dispatch, init_test, list_window, mark_count, model, register, state,
};
use crate::*;

fn bind_keys(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let bindings =
            KeymapFile::load_asset_allow_partial_failure("keymaps/specific-overrides.json", cx)
                .expect("the overrides keymap loads");
        cx.bind_keys(bindings);
    });
}

/// Shows prompts in the strip, leaving `minibuffer.enabled_for` at its default.
fn use_the_strip(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().style =
                    Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        for host in [FILTER_HOST, CHOOSE_HOST] {
            assert!(
                routes_to_minibuffer(host, cx),
                "{host} is routed by default"
            );
        }
    });
}

fn type_keys(window: AnyWindowHandle, keys: &str, cx: &mut TestAppContext) {
    cx.simulate_keystrokes(window, keys);
    cx.run_until_parked();
}

fn rows(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> BTreeSet<BufferId> {
    cx.update(|cx| {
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

fn name_filter(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| view.read(cx).model().read(cx).state().name_filter.clone())
}

fn open_prompt(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Entity<SessionView> {
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
        .expect("the prompt is open")
}

fn prompt_open(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<SessionView>(cx).is_some()
    })
}

fn host_of(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<MinibufferHost> {
    let view = open_prompt(workspace, cx);
    cx.update(|cx| view.read(cx).host())
}

#[gpui::test]
async fn typing_narrows_the_rows_after_each_key(cx: &mut TestAppContext) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    let server = register(&state("server"), cx);
    let service = register(&state("service"), cx);
    let other = register(&state("other"), cx);
    let (window, workspace, view) = list_window(cx).await;
    let all = rows(&view, cx);
    assert!(all.contains(&other));

    dispatch(Narrow, window, cx);
    assert_eq!(host_of(&workspace, cx), Some(MinibufferHost::Strip));
    assert_eq!(rows(&view, cx), all);

    let mut typed = String::new();
    for key in ["s", "e", "r", "v"] {
        type_keys(window, key, cx);
        typed.push_str(key);
        assert_eq!(name_filter(&view, cx), typed);
        let shown = rows(&view, cx);
        assert!(
            shown.contains(&server) && shown.contains(&service),
            "{typed}"
        );
        assert!(!shown.contains(&other), "{typed}");
    }
    assert_eq!(rows(&view, cx), BTreeSet::from([server, service]));
    // Still typing: nothing was confirmed.
    assert!(prompt_open(&workspace, cx));
}

#[gpui::test]
async fn enter_keeps_the_narrowed_list(cx: &mut TestAppContext) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    let server = register(&state("server"), cx);
    let service = register(&state("service"), cx);
    register(&state("other"), cx);
    let (window, workspace, view) = list_window(cx).await;

    dispatch(Narrow, window, cx);
    type_keys(window, "s e r v enter", cx);
    assert!(!prompt_open(&workspace, cx));
    assert_eq!(name_filter(&view, cx), "serv");
    assert_eq!(rows(&view, cx), BTreeSet::from([server, service]));
}

#[gpui::test]
async fn ctrl_g_puts_back_the_filter_the_prompt_opened_with(cx: &mut TestAppContext) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    let server = register(&state("server"), cx);
    let service = register(&state("service"), cx);
    register(&state("other"), cx);
    let (window, workspace, view) = list_window(cx).await;
    let all = rows(&view, cx);

    dispatch(Narrow, window, cx);
    type_keys(window, "o t h", cx);
    assert_eq!(name_filter(&view, cx), "oth");
    assert_ne!(rows(&view, cx), all);
    type_keys(window, "ctrl-g", cx);
    assert!(!prompt_open(&workspace, cx));
    assert_eq!(name_filter(&view, cx), "");
    assert_eq!(rows(&view, cx), all);

    // A kept filter is what the next prompt opens with and what its cancel restores.
    dispatch(Narrow, window, cx);
    type_keys(window, "s e r v enter", cx);
    assert_eq!(rows(&view, cx), BTreeSet::from([server, service]));
    dispatch(Narrow, window, cx);
    type_keys(window, "x", cx);
    assert_eq!(name_filter(&view, cx), "servx");
    type_keys(window, "ctrl-g", cx);
    assert_eq!(name_filter(&view, cx), "serv");
    assert_eq!(rows(&view, cx), BTreeSet::from([server, service]));
}

#[gpui::test]
async fn list_keys_typed_in_the_prompt_are_text(cx: &mut TestAppContext) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    register(&state("first"), cx);
    register(&state("second"), cx);
    let (window, workspace, view) = list_window(cx).await;
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");

    dispatch(Narrow, window, cx);
    type_keys(window, "d x q s u", cx);
    assert_eq!(name_filter(&view, cx), "dxqsu");
    assert_eq!(mark_count(&view, cx), 0);
    assert!(!model(&view, cx).read_with(cx, |model, _| model.is_running()));
    // Neither killed nor buried: the prompt is still open over the live list.
    assert!(prompt_open(&workspace, cx));
    assert_eq!(cx.update(|cx| list_buffer_id(cx)), Some(list));
    let active = cx.update(|cx| {
        let item = workspace.read(cx).active_pane().read(cx).active_item()?;
        buffer_list_view_of(item.as_ref(), cx)
    });
    assert!(active.is_some(), "the list is still the pane's buffer");
    cx.update(|cx| assert!(live::row(list, cx).is_some()));
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<ReadKeyView>(cx).is_none()
    }));
}

#[gpui::test]
async fn the_mode_prompt_opens_in_the_strip_and_enter_filters_by_mode(cx: &mut TestAppContext) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    let tested = register(&state("tested"), cx);
    let (window, workspace, view) = list_window(cx).await;
    let all = rows(&view, cx);
    assert!(all.len() > 1);

    type_keys(window, "f m", cx);
    assert_eq!(host_of(&workspace, cx), Some(MinibufferHost::Strip));
    type_keys(window, "t e s t - m enter", cx);
    assert!(!prompt_open(&workspace, cx));
    assert_eq!(rows(&view, cx), BTreeSet::from([tested]));

    // C-g leaves the filter as it was.
    type_keys(window, "f m", cx);
    type_keys(window, "ctrl-g", cx);
    assert!(!prompt_open(&workspace, cx));
    assert_eq!(rows(&view, cx), BTreeSet::from([tested]));
}

#[gpui::test]
async fn the_project_prompt_opens_in_the_strip_and_enter_filters_by_project(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    bind_keys(cx);
    use_the_strip(cx);
    let fs = FakeFs::new(cx.executor());
    fs.create_dir(Path::new("/second"))
        .await
        .expect("the directory is created");
    let project = Project::test(fs, [Path::new("/second")], cx).await;
    register(&state("loose"), cx);
    let homed = {
        let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state("homed")));
        let weak = project.downgrade();
        cx.update(|cx| live::register(kind, Some(weak), cx))
            .expect("the registry is installed")
    };
    let (window, workspace, view) = list_window(cx).await;

    type_keys(window, "f p", cx);
    assert_eq!(host_of(&workspace, cx), Some(MinibufferHost::Strip));
    type_keys(window, "s e c enter", cx);
    assert!(!prompt_open(&workspace, cx));
    assert_eq!(rows(&view, cx), BTreeSet::from([homed]));
}
