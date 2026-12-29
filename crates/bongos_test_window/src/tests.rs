use std::cell::Cell;
use std::rc::Rc;

use gpui::{AppContext as _, TestAppContext, px, size};
use settings::SettingsStore;
use workspace::{CloseActiveItem, SaveIntent};

use crate::{FakeItem, Options, app_with_window, open, paint};

#[gpui::test]
async fn test_window_files_appear_in_the_project_and_open_in_an_editor(cx: &mut TestAppContext) {
    let mut world = app_with_window(
        cx,
        Options::default().files(&[("a.txt", "alpha"), ("dir/b.txt", "beta")]),
    )
    .await;
    assert_eq!(world.paths.len(), 2);
    let paths = world.paths.clone();
    let first = open(&mut world, &paths[0]);
    let second = open(&mut world, &paths[1]);
    assert_eq!(
        first.read_with(&world.cx, |editor, cx| editor.text(cx)),
        "alpha"
    );
    assert_eq!(
        second.read_with(&world.cx, |editor, cx| editor.text(cx)),
        "beta"
    );
}

#[gpui::test]
async fn test_window_a_given_size_becomes_the_window_size(cx: &mut TestAppContext) {
    let wanted = size(px(640.), px(480.));
    let mut world =
        app_with_window(cx, Options::default().size(wanted).multi_workspace(false)).await;
    let actual = world.cx.update(|window, _| window.viewport_size());
    assert_eq!(actual, wanted);
}

#[gpui::test]
async fn test_window_a_named_host_is_in_the_minibuffer_setting(cx: &mut TestAppContext) {
    let world = app_with_window(cx, Options::default().minibuffer_hosts(&["one", "two"])).await;
    let hosts = world.cx.read(|cx| {
        cx.global::<SettingsStore>()
            .raw_user_settings()
            .and_then(|user| user.content.minibuffer.as_ref())
            .and_then(|minibuffer| minibuffer.enabled_for.clone())
    });
    assert_eq!(hosts, Some(vec!["one".to_string(), "two".to_string()]));
}

#[gpui::test]
async fn test_window_before_runs_after_the_editor_is_initialized(cx: &mut TestAppContext) {
    let seen = Rc::new(Cell::new(false));
    let flag = seen.clone();
    let _world = app_with_window(
        cx,
        Options::default().before(move |cx| {
            // `editor::init` installs the breadcrumb renderer.
            flag.set(cx.has_global::<breadcrumbs::RenderBreadcrumbText>());
        }),
    )
    .await;
    assert!(seen.get());
}

#[gpui::test]
async fn test_window_a_fake_item_counts_its_close(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let item = world
        .cx
        .update(|_, cx| FakeItem::new("fake", cx).dirty(false));
    let closed = item.closed();
    let entity = world.cx.new(|_| item);
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(entity), None, true, window, cx);
        });
    paint(&mut world.cx);
    assert_eq!(closed.get(), 0);
    let pane = world
        .workspace
        .read_with(&world.cx, |workspace, _| workspace.active_pane().clone());
    let task = pane.update_in(&mut world.cx, |pane, window, cx| {
        pane.close_active_item(
            &CloseActiveItem {
                save_intent: Some(SaveIntent::Skip),
                close_pinned: false,
            },
            window,
            cx,
        )
    });
    task.await.unwrap();
    paint(&mut world.cx);
    assert_eq!(closed.get(), 1);
}

#[gpui::test]
async fn test_window_without_paint_draws_fewer_frames(cx: &mut TestAppContext) {
    let mut unpainted = app_with_window(cx, Options::default().paint(false)).await;
    let before = unpainted.cx.update(|window, _| window.draw_count());
    paint(&mut unpainted.cx);
    let after = unpainted.cx.update(|window, _| window.draw_count());
    assert!(
        after > before,
        "painting draws a frame: {before} then {after}"
    );

    let mut painted = app_with_window(cx, Options::default()).await;
    let again = painted.cx.update(|window, _| window.draw_count());
    assert!(
        again > before,
        "the default paints: {again} against {before}"
    );
}

#[gpui::test]
async fn test_window_the_root_exists_without_files(cx: &mut TestAppContext) {
    use fs::Fs as _;

    let world = app_with_window(cx, Options::default()).await;
    assert!(world.fs.is_dir(std::path::Path::new("/root")).await);
}
