use std::cell::Cell;
use std::rc::Rc;

use gpui::{AppContext as _, TestAppContext, px, size};
use settings::SettingsStore;
use workspace::{
    CloseActiveItem, SaveIntent,
    item::{Item as _, SaveOptions},
};

use crate::{FakeItem, Options, SaveOutcome, app_with_window, open, paint};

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

/// Saves `item` in the window and waits for the outcome.
async fn save(world: &mut crate::World, item: &gpui::Entity<FakeItem>) -> anyhow::Result<()> {
    let project = world
        .workspace
        .read_with(&world.cx, |workspace, _| workspace.project().clone());
    let task = item.update_in(&mut world.cx, |item, window, cx| {
        item.save(SaveOptions::default(), project, window, cx)
    });
    task.await
}

#[gpui::test]
async fn test_window_a_fake_item_keeps_its_dirty_state_in_a_shared_cell(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let cell = Rc::new(Cell::new(true));
    let item = world
        .cx
        .update(|_, cx| FakeItem::new("fake", cx).dirty_cell(cell.clone()));
    let saved = item.saved();
    let item = world.cx.new(|_| item);
    assert!(item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    cell.set(false);
    assert!(!item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    cell.set(true);
    save(&mut world, &item).await.unwrap();
    assert!(!cell.get(), "a successful save clears the cell");
    assert_eq!(saved.get(), 1);
}

#[gpui::test]
async fn test_window_a_fake_item_can_save_and_stay_dirty(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let item = world.cx.update(|_, cx| {
        FakeItem::new("fake", cx)
            .dirty(true)
            .on_save(SaveOutcome::LeavesDirty)
    });
    let item = world.cx.new(|_| item);
    save(&mut world, &item).await.unwrap();
    assert!(item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
}

#[gpui::test]
async fn test_window_a_fake_item_decides_each_save_when_it_runs(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let calls = Rc::new(Cell::new(0));
    let counter = calls.clone();
    let item = world.cx.update(|_, cx| {
        FakeItem::new("fake", cx)
            .dirty(true)
            .on_save_with(move |_| {
                counter.set(counter.get() + 1);
                match counter.get() {
                    1 => SaveOutcome::Fails("no space".to_string()),
                    2 => SaveOutcome::LeavesDirty,
                    _ => SaveOutcome::Saved,
                }
            })
    });
    let item = world.cx.new(|_| item);
    let error = save(&mut world, &item).await.unwrap_err();
    assert_eq!(error.to_string(), "no space");
    assert!(item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    save(&mut world, &item).await.unwrap();
    assert!(item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    save(&mut world, &item).await.unwrap();
    assert!(!item.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    assert_eq!(calls.get(), 3);
}

#[gpui::test]
async fn test_window_a_fake_item_runs_a_custom_save(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let shared = Rc::new(Cell::new(true));
    let fails = Rc::new(Cell::new(true));
    let item = world.cx.update(|_, cx| {
        let (clean, fails) = (shared.clone(), fails.clone());
        FakeItem::new("fake", cx)
            .dirty_cell(shared.clone())
            .save_with(move |cx| {
                if fails.get() {
                    return gpui::Task::ready(Err(anyhow::anyhow!("the disk is full")));
                }
                let clean = clean.clone();
                cx.spawn(async move |_, _| {
                    clean.set(false);
                    Ok(())
                })
            })
    });
    let saved = item.saved();
    let entity = world.cx.new(|_| item);
    assert!(entity.read_with(&world.cx, |item, cx| item.is_dirty(cx)));

    let error = save(&mut world, &entity).await.unwrap_err();
    assert_eq!(error.to_string(), "the disk is full");
    assert!(entity.read_with(&world.cx, |item, cx| item.is_dirty(cx)));

    fails.set(false);
    save(&mut world, &entity).await.unwrap();
    assert!(!entity.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
    assert_eq!(saved.get(), 2);
}

#[gpui::test]
async fn test_window_a_fake_item_keeps_its_point_and_can_be_made_dirty(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let item = world.cx.update(|_, cx| FakeItem::new("fake", cx));
    let entity = world.cx.new(|_| item);
    assert_eq!(entity.read_with(&world.cx, |item, _| item.point()), 0);
    entity.update(&mut world.cx, |item, _| {
        item.set_point(7);
        item.set_dirty(true);
    });
    assert_eq!(entity.read_with(&world.cx, |item, _| item.point()), 7);
    assert!(entity.read_with(&world.cx, |item, cx| item.is_dirty(cx)));
}

#[gpui::test]
async fn test_window_a_fake_item_reports_the_modes_it_is_given(cx: &mut TestAppContext) {
    let mut world = app_with_window(cx, Options::default()).await;
    let item = world.cx.update(|_, cx| FakeItem::new("fake", cx));
    let plain = world.cx.new(|_| item);
    world.cx.read(|cx| {
        assert!(plain.read(cx).major_mode(cx).is_none());
        assert!(plain.read(cx).minor_modes(cx).is_empty());
    });
    let item = world
        .cx
        .update(|_, cx| FakeItem::new("fake", cx).modes("rust-mode", &["auto-save", "flycheck"]));
    let moded = world.cx.new(|_| item);
    world.cx.read(|cx| {
        let item = moded.read(cx);
        assert_eq!(
            item.major_mode(cx).expect("a major mode").as_str(),
            "rust-mode"
        );
        let minors: Vec<_> = item.minor_modes(cx).iter().map(|m| m.to_string()).collect();
        assert_eq!(minors, ["auto-save", "flycheck"]);
    });
}
