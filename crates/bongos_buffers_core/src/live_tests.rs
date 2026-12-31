//! Tests of the live buffer registry with a test buffer kind and a test view.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use anyhow::Result;
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_test_window::{FakeItem, Options, app_with_window};
use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Entity, EntityId, SharedString,
    Task, TestAppContext, Window,
};
use project::{FakeFs, Project};
use settings::SettingsStore;
use workspace::{
    Pane, SaveIntent, SplitDirection, Workspace,
    item::{ItemBufferKind, ItemHandle},
};

use crate::live::{
    self, BufferKind, CANNOT_KILL_HERE, LiveBuffers, LiveBuffersEvent, NO_SUCH_BUFFER,
    cannot_show_message, echo_id,
};

struct TestKind {
    name: &'static str,
    rule: ShowRule,
    can_show: Cell<bool>,
    views_made: Cell<usize>,
    modified: Cell<bool>,
    /// Called as each view is made, before it exists.
    on_new_view: RefCell<Option<Box<dyn Fn(&App)>>>,
    /// The callback `watch` was given.
    watcher: RefCell<Option<Rc<dyn Fn(&mut App)>>>,
}

impl TestKind {
    fn new(name: &'static str, rule: ShowRule) -> Rc<Self> {
        Rc::new(Self {
            name,
            rule,
            can_show: Cell::new(true),
            views_made: Cell::new(0),
            modified: Cell::new(false),
            on_new_view: RefCell::new(None),
            watcher: RefCell::new(None),
        })
    }
}

impl BufferKind for TestKind {
    fn kind_name(&self) -> &'static str {
        "test"
    }

    fn name(&self, _: &App) -> SharedString {
        self.name.into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("test-mode")
    }

    fn show_rule(&self) -> ShowRule {
        self.rule
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        if !self.can_show.get() {
            return None;
        }
        if let Some(on_new_view) = self.on_new_view.borrow().as_ref() {
            on_new_view(cx);
        }
        self.views_made.set(self.views_made.get() + 1);
        // A savable singleton, so that closing it while modified asks to save.
        let item = FakeItem::new("test", cx).buffer_kind(ItemBufferKind::Singleton);
        Some(Box::new(cx.new(|_| item)))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        if self.modified.get() {
            KillCheck::Modified
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn watch(&self, changed: Rc<dyn Fn(&mut App)>, _: &mut App) -> Option<gpui::Subscription> {
        *self.watcher.borrow_mut() = Some(changed);
        Some(gpui::Subscription::new(|| {}))
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// The registry and the first window, built by the shared bootstrap and not painted.
async fn init_test(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    init_test_with(cx, |_| {}).await
}

/// Like [`init_test`], running `before` after the registry is installed and before the window.
async fn init_test_with(
    cx: &mut TestAppContext,
    before: impl FnOnce(&mut App) + 'static,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let world = app_with_window(
        cx,
        Options::default()
            .multi_workspace(false)
            .paint(false)
            .before(move |cx| {
                crate::init(cx);
                before(cx);
            }),
    )
    .await;
    let window = world.cx.windows()[0];
    (window, world.workspace)
}

/// A further window, in the same app.
async fn open_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    (window.into(), workspace)
}

fn in_window<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    let result = cx
        .update_window(window, |_, window, cx| f(window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    result
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Entity<Pane> {
    workspace.read_with(cx, |workspace, _| workspace.active_pane().clone())
}

fn split(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<Pane> {
    in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            let pane = workspace.active_pane().clone();
            workspace.split_pane(pane, SplitDirection::Right, window, cx)
        })
    })
}

fn register(kind: &Rc<TestKind>, cx: &mut TestAppContext) -> BufferId {
    let kind: Rc<dyn BufferKind> = kind.clone();
    cx.update(|cx| live::register(kind, None, cx))
        .expect("registry installed")
}

fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    in_window(cx, window, |window, cx| {
        live::show(id, workspace, pane, window, cx)
    });
}

fn items(pane: &Entity<Pane>, cx: &mut TestAppContext) -> Vec<EntityId> {
    pane.read_with(cx, |pane, _| {
        pane.items().map(|item| item.item_id()).collect()
    })
}

fn held_items(id: BufferId, cx: &mut TestAppContext) -> Vec<Box<dyn ItemHandle>> {
    cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.item.boxed_clone())
            .collect()
    })
}

fn test_view(item: &dyn ItemHandle) -> Entity<FakeItem> {
    item.downcast::<FakeItem>().expect("a test view")
}

fn hide(item: &dyn ItemHandle, window: AnyWindowHandle, cx: &mut TestAppContext) {
    in_window(cx, window, |window, cx| live::hide(item, window, cx));
}

fn names_and_shown(cx: &mut TestAppContext) -> Vec<(String, usize)> {
    cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .map(|row| (row.name.to_string(), row.shown_in.len()))
            .collect()
    })
}

fn record_events(
    cx: &mut TestAppContext,
) -> (Rc<RefCell<Vec<LiveBuffersEvent>>>, gpui::Subscription) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let subscription = cx.update({
        let events = events.clone();
        |cx| live::subscribe(cx, move |event, _| events.borrow_mut().push(*event))
    });
    (events, subscription.expect("registry installed"))
}

fn count_fallbacks(cx: &mut TestAppContext) -> Rc<RefCell<Vec<EntityId>>> {
    let calls = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let calls = calls.clone();
        |cx| {
            live::set_empty_window_fallback(
                move |workspace, _, _| calls.borrow_mut().push(workspace.entity_id()),
                cx,
            )
        }
    });
    calls
}

fn has_echo(workspace: &Entity<Workspace>, message: &str, cx: &mut TestAppContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace.notification_ids().contains(&echo_id(message))
    })
}

#[gpui::test]
async fn register_then_hide_keeps_the_model_and_the_held_view(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let kind = TestKind::new("a", ShowRule::Twice);
    let id = register(&kind, cx);
    show(id, &workspace, &pane, window, cx);
    let held = held_items(id, cx);
    assert_eq!(held.len(), 1);
    assert_eq!(items(&pane, cx), vec![held[0].item_id()]);
    let weak = test_view(held[0].as_ref()).downgrade();
    let item = held[0].boxed_clone();
    drop(held);

    hide(item.as_ref(), window, cx);
    drop(item);
    assert!(items(&pane, cx).is_empty());
    assert_eq!(names_and_shown(cx), vec![("a".to_string(), 0)]);
    assert_eq!(held_items(id, cx).len(), 1);
    assert!(weak.upgrade().is_some());
}

#[gpui::test]
async fn show_in_the_same_window_reuses_the_held_view_with_its_point(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let kind = TestKind::new("a", ShowRule::Twice);
    let id = register(&kind, cx);
    show(id, &workspace, &pane, window, cx);
    let item = held_items(id, cx).remove(0);
    test_view(item.as_ref()).update(cx, |view, _| view.set_point(7));
    hide(item.as_ref(), window, cx);
    assert!(items(&pane, cx).is_empty());

    show(id, &workspace, &pane, window, cx);
    assert_eq!(items(&pane, cx), vec![item.item_id()]);
    assert_eq!(
        test_view(item.as_ref()).read_with(cx, |view, _| view.point()),
        7
    );
    assert_eq!(kind.views_made.get(), 1);

    // Showing it where it already is only activates it.
    show(id, &workspace, &pane, window, cx);
    assert_eq!(items(&pane, cx), vec![item.item_id()]);
    assert_eq!(kind.views_made.get(), 1);
}

#[gpui::test]
async fn list_gives_hidden_and_shown_most_recent_first(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let a = register(&TestKind::new("a", ShowRule::Twice), cx);
    let b = register(&TestKind::new("b", ShowRule::Twice), cx);
    let _c = register(&TestKind::new("c", ShowRule::Twice), cx);
    assert_eq!(
        names_and_shown(cx),
        vec![("c".into(), 0), ("b".into(), 0), ("a".into(), 0)]
    );

    show(a, &workspace, &pane, window, cx);
    show(b, &workspace, &pane, window, cx);
    assert_eq!(
        names_and_shown(cx),
        vec![("b".into(), 1), ("a".into(), 1), ("c".into(), 0)]
    );

    // Activating a tab makes its buffer the most recent.
    let a_item = held_items(a, cx).remove(0);
    in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| {
            let index = pane.index_for_item(a_item.as_ref()).expect("a is shown");
            pane.activate_item(index, true, true, window, cx);
        })
    });
    assert_eq!(
        names_and_shown(cx),
        vec![("a".into(), 1), ("b".into(), 1), ("c".into(), 0)]
    );

    let b_item = held_items(b, cx).remove(0);
    hide(b_item.as_ref(), window, cx);
    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(
        rows.iter()
            .map(|row| row.name.to_string())
            .collect::<Vec<_>>(),
        vec!["a", "b", "c"]
    );
    assert_eq!(rows[0].shown_in, vec![window]);
    assert!(rows[1].shown_in.is_empty());
    assert_eq!(rows[0].kind, "test");
    assert_eq!(rows[0].mode.as_str(), "test-mode");
    assert!(!rows[0].dirty);
    assert!(!rows[0].live);
}

#[gpui::test]
async fn moves_buffer_shown_in_a_second_pane_leaves_the_first(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let fallbacks = count_fallbacks(cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);

    show(id, &workspace, &first, window, cx);
    let item = held_items(id, cx).remove(0);
    test_view(item.as_ref()).update(cx, |view, _| view.set_point(3));
    show(id, &workspace, &second, window, cx);

    assert!(items(&first, cx).is_empty());
    assert_eq!(items(&second, cx), vec![item.item_id()]);
    assert_eq!(kind.views_made.get(), 1);
    assert_eq!(
        test_view(item.as_ref()).read_with(cx, |view, _| view.point()),
        3
    );
    assert_eq!(*fallbacks.borrow(), vec![workspace.entity_id()]);
    assert_eq!(names_and_shown(cx), vec![("term".into(), 1)]);
}

#[gpui::test]
async fn twice_buffer_gets_a_second_view(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let fallbacks = count_fallbacks(cx);
    let kind = TestKind::new("file", ShowRule::Twice);
    let id = register(&kind, cx);

    show(id, &workspace, &first, window, cx);
    let first_item = held_items(id, cx).remove(0);
    test_view(first_item.as_ref()).update(cx, |view, _| view.set_point(5));
    show(id, &workspace, &second, window, cx);

    assert_eq!(kind.views_made.get(), 2);
    assert_eq!(items(&first, cx), vec![first_item.item_id()]);
    let second_items = items(&second, cx);
    assert_eq!(second_items.len(), 1);
    assert_ne!(second_items[0], first_item.item_id());
    // One held view per window: the newest.
    let held = held_items(id, cx);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].item_id(), second_items[0]);
    assert_eq!(
        test_view(held[0].as_ref()).read_with(cx, |view, _| view.point()),
        0
    );
    assert_eq!(
        test_view(first_item.as_ref()).read_with(cx, |view, _| view.point()),
        5
    );
    // Both views belong to the buffer.
    cx.update(|cx| {
        assert_eq!(live::id_for_item(first_item.as_ref(), cx), Some(id));
        assert_eq!(live::id_for_item(held[0].as_ref(), cx), Some(id));
    });
    assert_eq!(names_and_shown(cx), vec![("file".into(), 1)]);
    assert!(fallbacks.borrow().is_empty());
}

#[gpui::test]
async fn closing_an_os_window_keeps_the_model(cx: &mut TestAppContext) {
    let (window_1, workspace_1) = init_test(cx).await;
    let (window_2, workspace_2) = open_window(cx).await;
    let pane_1 = active_pane(&workspace_1, cx);
    let pane_2 = active_pane(&workspace_2, cx);
    let kind = TestKind::new("file", ShowRule::Twice);
    let id = register(&kind, cx);
    show(id, &workspace_1, &pane_1, window_1, cx);
    show(id, &workspace_2, &pane_2, window_2, cx);
    assert_eq!(held_items(id, cx).len(), 2);
    kind.modified.set(true);
    let (events, _subscription) = record_events(cx);

    cx.update_window(window_2, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();

    // Only the closed window's held view is dropped.
    let held_windows = cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.window)
            .collect::<Vec<_>>()
    });
    assert_eq!(held_windows, vec![window_1]);
    let held = held_items(id, cx);
    assert_eq!(items(&pane_1, cx), vec![held[0].item_id()]);
    assert_eq!(names_and_shown(cx), vec![("file".into(), 1)]);
    assert_eq!(*events.borrow(), vec![LiveBuffersEvent::Changed(id)]);
    // The model and its unsaved state survive.
    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].dirty);
    let kept_kind = cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .kind(id)
            .expect("the entry stays")
    });
    let expected: Rc<dyn BufferKind> = kind.clone();
    assert!(Rc::ptr_eq(&kept_kind, &expected));

    // The buffer can be shown again from its model.
    let (window_3, workspace_3) = open_window(cx).await;
    let pane_3 = active_pane(&workspace_3, cx);
    show(id, &workspace_3, &pane_3, window_3, cx);
    assert_eq!(items(&pane_3, cx).len(), 1);
    assert_eq!(kind.views_made.get(), 3);
}

#[gpui::test]
async fn a_removed_buffers_enabled_key_in_user_settings_is_ignored(cx: &mut TestAppContext) {
    let parse_error = Rc::new(RefCell::new(Some("not parsed".to_string())));
    let (window, workspace) = init_test_with(cx, {
        let parse_error = parse_error.clone();
        move |cx| {
            let parsed = cx.update_global::<SettingsStore, _>(|store, cx| {
                store.set_user_settings(r#"{"buffers": {"enabled": false}}"#, cx)
            });
            *parse_error.borrow_mut() = parsed.parse_error();
        }
    })
    .await;
    assert_eq!(*parse_error.borrow(), None);
    let pane = active_pane(&workspace, cx);
    let id = register(&TestKind::new("file", ShowRule::Twice), cx);
    show(id, &workspace, &pane, window, cx);
    let item = held_items(id, cx).remove(0);
    test_view(item.as_ref()).update(cx, |view, _| view.set_dirty(true));

    // The buffer list stays on: closing only hides the buffer, with no prompt.
    assert!(cx.update(|cx| workspace::buffers::should_hide(item.as_ref(), cx)));
    let close = in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(item.item_id(), SaveIntent::Close, window, cx)
        })
    });
    assert!(!cx.has_pending_prompt());
    close.await.unwrap();
    assert!(items(&pane, cx).is_empty());
    assert_eq!(held_items(id, cx)[0].item_id(), item.item_id());
}

#[gpui::test]
async fn with_the_default_settings_closing_a_tab_hides_the_buffer(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let id = register(&TestKind::new("file", ShowRule::Twice), cx);
    show(id, &workspace, &pane, window, cx);
    let item = held_items(id, cx).remove(0);
    test_view(item.as_ref()).update(cx, |view, _| view.set_dirty(true));

    let close = in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(item.item_id(), SaveIntent::Close, window, cx)
        })
    });
    assert!(!cx.has_pending_prompt(), "no save prompt");
    close.await.unwrap();
    assert!(items(&pane, cx).is_empty());
    assert_eq!(held_items(id, cx)[0].item_id(), item.item_id());
    assert_eq!(names_and_shown(cx), vec![("file".to_string(), 0)]);
}

#[gpui::test]
async fn events_fire_once_per_change(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let (events, _subscription) = record_events(cx);
    let take =
        |events: &Rc<RefCell<Vec<LiveBuffersEvent>>>| std::mem::take(&mut *events.borrow_mut());

    let id = register(&TestKind::new("term", ShowRule::Moves), cx);
    cx.run_until_parked();
    assert_eq!(take(&events), vec![LiveBuffersEvent::Added(id)]);

    show(id, &workspace, &first, window, cx);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(id)]);

    show(id, &workspace, &second, window, cx);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(id)]);

    let item = held_items(id, cx).remove(0);
    hide(item.as_ref(), window, cx);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(id)]);

    // Hiding a hidden view changes nothing.
    hide(item.as_ref(), window, cx);
    assert_eq!(take(&events), vec![]);

    assert!(cx.update(|cx| live::remove(id, cx)));
    cx.run_until_parked();
    assert_eq!(take(&events), vec![LiveBuffersEvent::Removed(id)]);
    assert!(!cx.update(|cx| live::remove(id, cx)));
    cx.run_until_parked();
    assert_eq!(take(&events), vec![]);
}

#[gpui::test]
async fn empty_registry_lists_nothing(cx: &mut TestAppContext) {
    init_test(cx).await;
    assert!(cx.update(|cx| live::list(cx)).is_empty());
}

#[gpui::test]
async fn showing_an_unknown_id_echoes_and_changes_nothing(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let (events, _subscription) = record_events(cx);
    show(BufferId::new(99), &workspace, &pane, window, cx);
    assert!(items(&pane, cx).is_empty());
    assert!(cx.update(|cx| live::list(cx)).is_empty());
    assert!(events.borrow().is_empty());
    assert!(has_echo(&workspace, NO_SUCH_BUFFER, cx));
}

#[gpui::test]
async fn a_kind_that_cannot_make_a_view_leaves_the_entry_unchanged(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let kind = TestKind::new("chat", ShowRule::Twice);
    kind.can_show.set(false);
    let id = register(&kind, cx);
    let (events, _subscription) = record_events(cx);
    show(id, &workspace, &pane, window, cx);
    assert!(items(&pane, cx).is_empty());
    assert!(held_items(id, cx).is_empty());
    assert_eq!(names_and_shown(cx), vec![("chat".into(), 0)]);
    assert!(events.borrow().is_empty());
    assert!(has_echo(&workspace, &cannot_show_message("chat"), cx));
}

#[gpui::test]
async fn two_shows_of_a_moves_buffer_in_one_turn_end_with_one_view(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);
    in_window(cx, window, |window, cx| {
        live::show(id, &workspace, &first, window, cx);
        live::show(id, &workspace, &second, window, cx);
    });
    assert_eq!(kind.views_made.get(), 1);
    assert!(items(&first, cx).is_empty());
    assert_eq!(items(&second, cx).len(), 1);
    assert_eq!(held_items(id, cx).len(), 1);
}

#[gpui::test]
async fn kill_forwards_to_the_handler_or_echoes(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let id = register(&TestKind::new("a", ShowRule::Twice), cx);

    in_window(cx, window, |window, cx| {
        live::kill(id, &workspace, window, cx)
    })
    .await
    .unwrap();
    assert!(has_echo(&workspace, CANNOT_KILL_HERE, cx));

    let asked = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let asked = asked.clone();
        |cx| {
            live::set_kill_handler(
                move |ids, _, _, _| {
                    asked.borrow_mut().push(ids);
                    Task::ready(Ok(()))
                },
                cx,
            )
        }
    });
    let other = BufferId::new(42);
    in_window(cx, window, |window, cx| {
        live::kill_many(vec![id, other], &workspace, window, cx)
    })
    .await
    .unwrap();
    assert_eq!(*asked.borrow(), vec![vec![id, other]]);
}

struct BareKind;

impl BufferKind for BareKind {
    fn kind_name(&self) -> &'static str {
        "bare"
    }

    fn name(&self, _: &App) -> SharedString {
        "bare".into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("bare-mode")
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        None
    }
}

#[gpui::test]
async fn a_kind_with_no_overrides_is_clean_ready_processless_and_unrestored(
    cx: &mut TestAppContext,
) {
    let (window, _workspace) = init_test(cx).await;
    let kind = BareKind;
    cx.update(|cx| {
        assert_eq!(kind.kill_check(cx), KillCheck::Clean);
        assert!(!kind.has_live_process(cx));
        assert!(kind.restore_record(cx).is_none());
    });
    in_window(cx, window, |window, cx| kind.kill(window, cx))
        .await
        .unwrap();
}

#[gpui::test]
async fn a_report_kind_shows_kills_and_lists_like_a_report(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let kills = Rc::new(Cell::new(0));
    let kind = Rc::new(
        live::ReportKind::new(
            "report",
            |_| "*Report*".into(),
            ModeName::new("report-mode"),
            |_, _, cx| {
                let item = FakeItem::new("report", cx);
                Some(Box::new(cx.new(|_| item)))
            },
        )
        .on_kill({
            let kills = kills.clone();
            move |_, _| {
                kills.set(kills.get() + 1);
                Task::ready(Ok(()))
            }
        }),
    );
    assert_eq!(kind.show_rule(), ShowRule::Twice);
    let id = cx
        .update(|cx| live::register(kind.clone(), None, cx))
        .expect("registry installed");
    let pane = active_pane(&workspace, cx);
    show(id, &workspace, &pane, window, cx);
    assert_eq!(items(&pane, cx).len(), 1);

    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name.as_ref(), "*Report*");
    assert_eq!(rows[0].kind, "report");
    assert_eq!(rows[0].mode, ModeName::new("report-mode"));
    assert!(!rows[0].dirty);
    assert!(!rows[0].live);

    in_window(cx, window, |window, cx| kind.kill(window, cx))
        .await
        .unwrap();
    assert_eq!(kills.get(), 1);

    let moving = live::ReportKind::new(
        "plain",
        |_| "plain".into(),
        ModeName::new("plain-mode"),
        |_, _, _| None,
    )
    .show_rule(ShowRule::Moves);
    assert_eq!(moving.show_rule(), ShowRule::Moves);
}

#[gpui::test]
async fn twice_show_in_a_pane_with_an_older_view_activates_it(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let kind = TestKind::new("file", ShowRule::Twice);
    let id = register(&kind, cx);

    show(id, &workspace, &first, window, cx);
    let first_item = held_items(id, cx).remove(0);
    show(id, &workspace, &second, window, cx);
    let second_item = held_items(id, cx).remove(0);
    assert_ne!(first_item.item_id(), second_item.item_id());

    // Back in the first pane: its older view is activated, not a new tab.
    show(id, &workspace, &first, window, cx);
    assert_eq!(items(&first, cx), vec![first_item.item_id()]);
    assert_eq!(items(&second, cx), vec![second_item.item_id()]);
    assert_eq!(kind.views_made.get(), 2);
    let held = held_items(id, cx);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].item_id(), first_item.item_id());
    cx.update(|cx| {
        assert_eq!(live::id_for_item(second_item.as_ref(), cx), Some(id));
    });

    // And again in the second pane.
    show(id, &workspace, &second, window, cx);
    assert_eq!(items(&first, cx), vec![first_item.item_id()]);
    assert_eq!(items(&second, cx), vec![second_item.item_id()]);
    assert_eq!(kind.views_made.get(), 2);
    assert_eq!(held_items(id, cx)[0].item_id(), second_item.item_id());
}

#[gpui::test]
async fn leaving_a_non_empty_pane_emits_one_changed(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let other = register(&TestKind::new("other", ShowRule::Twice), cx);
    let term = register(&TestKind::new("term", ShowRule::Moves), cx);
    show(other, &workspace, &first, window, cx);
    show(term, &workspace, &first, window, cx);
    let (events, _subscription) = record_events(cx);
    let take =
        |events: &Rc<RefCell<Vec<LiveBuffersEvent>>>| std::mem::take(&mut *events.borrow_mut());

    // The move makes `other` active in the first pane: that is no change to it.
    show(term, &workspace, &second, window, cx);
    assert_eq!(items(&first, cx).len(), 1);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(term)]);
    assert_eq!(
        names_and_shown(cx),
        vec![("term".into(), 1), ("other".into(), 1)]
    );

    // Back to the first pane, then hidden there, which again makes `other` active.
    show(term, &workspace, &first, window, cx);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(term)]);
    let item = held_items(term, cx).remove(0);
    hide(item.as_ref(), window, cx);
    assert_eq!(items(&first, cx).len(), 1);
    assert_eq!(take(&events), vec![LiveBuffersEvent::Changed(term)]);
    assert_eq!(
        names_and_shown(cx),
        vec![("term".into(), 0), ("other".into(), 1)]
    );
}

#[gpui::test]
async fn a_hide_that_empties_a_pane_calls_the_empty_window_fallback(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let fallbacks = count_fallbacks(cx);
    let id = register(&TestKind::new("term", ShowRule::Moves), cx);
    show(id, &workspace, &pane, window, cx);
    let item = held_items(id, cx).remove(0);
    hide(item.as_ref(), window, cx);
    assert!(items(&pane, cx).is_empty());
    assert_eq!(*fallbacks.borrow(), vec![workspace.entity_id()]);
}

fn cross_window_moves(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .cross_window_moves()
    })
}

fn held_windows(id: BufferId, cx: &mut TestAppContext) -> Vec<AnyWindowHandle> {
    cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.window)
            .collect()
    })
}

fn active_item(pane: &Entity<Pane>, cx: &mut TestAppContext) -> Option<EntityId> {
    pane.read_with(cx, |pane, _| pane.active_item().map(|item| item.item_id()))
}

#[gpui::test]
async fn a_moves_buffer_requested_in_another_os_window_leaves_the_first_before_its_new_view(
    cx: &mut TestAppContext,
) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let fallbacks = count_fallbacks(cx);
    let other = register(&TestKind::new("other", ShowRule::Twice), cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);
    show(other, &workspace_a, &pane_a, window_a, cx);
    let other_view = held_items(other, cx).remove(0).item_id();
    show(id, &workspace_a, &pane_a, window_a, cx);
    let old_view = test_view(held_items(id, cx).remove(0).as_ref()).downgrade();
    assert_eq!(items(&pane_a, cx).len(), 2);

    // What the window and the old view look like at the moment the new view is made.
    let seen = Rc::new(Cell::new(None));
    *kind.on_new_view.borrow_mut() = Some(Box::new({
        let seen = seen.clone();
        let pane_a = pane_a.clone();
        let old_view = old_view.entity_id();
        move |cx: &App| {
            let held_by_registry = LiveBuffers::global(cx)
                .expect("registry installed")
                .read(cx)
                .held_views(id)
                .iter()
                .any(|view| view.item.item_id() == old_view);
            let in_pane = pane_a
                .read(cx)
                .items()
                .any(|item| item.item_id() == old_view);
            seen.set(Some((
                pane_a.read(cx).items_len(),
                in_pane || held_by_registry,
            )))
        }
    }));
    show(id, &workspace_b, &pane_b, window_b, cx);

    assert_eq!(
        seen.get(),
        Some((1, false)),
        "the old view left its pane and the registry before the new one was made"
    );
    cx.run_until_parked();
    assert!(old_view.upgrade().is_none(), "nothing keeps the old view");
    assert_eq!(kind.views_made.get(), 2, "a new view from the model");
    assert_eq!(items(&pane_b, cx).len(), 1);
    assert_eq!(items(&pane_a, cx), vec![other_view]);
    assert_eq!(
        active_item(&pane_a, cx),
        Some(other_view),
        "the first window shows its most recent other buffer"
    );
    assert_eq!(
        held_windows(id, cx),
        vec![window_b],
        "a view belongs to one window"
    );
    assert_eq!(
        names_and_shown(cx),
        vec![("term".into(), 1), ("other".into(), 1)]
    );
    assert_eq!(cross_window_moves(cx), 1);
    assert!(fallbacks.borrow().is_empty());
}

#[gpui::test]
async fn an_os_window_the_move_empties_shows_its_most_recent_other_buffer(cx: &mut TestAppContext) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let fallbacks = count_fallbacks(cx);
    let _older = register(&TestKind::new("older", ShowRule::Twice), cx);
    let recent = register(&TestKind::new("recent", ShowRule::Twice), cx);
    let id = register(&TestKind::new("term", ShowRule::Moves), cx);
    show(id, &workspace_a, &pane_a, window_a, cx);

    show(id, &workspace_b, &pane_b, window_b, cx);

    let shown_a = cx.update(|cx| {
        let item = pane_a.read(cx).active_item()?;
        live::id_for_item(item.as_ref(), cx)
    });
    assert_eq!(shown_a, Some(recent));
    assert_eq!(items(&pane_a, cx).len(), 1);
    assert!(fallbacks.borrow().is_empty());
}

#[gpui::test]
async fn an_os_window_the_move_empties_with_no_other_buffer_gets_the_fallback(
    cx: &mut TestAppContext,
) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let fallbacks = count_fallbacks(cx);
    let id = register(&TestKind::new("term", ShowRule::Moves), cx);
    show(id, &workspace_a, &pane_a, window_a, cx);

    show(id, &workspace_b, &pane_b, window_b, cx);

    assert!(items(&pane_a, cx).is_empty());
    assert_eq!(
        *fallbacks.borrow(),
        vec![workspace_a.entity_id()],
        "called once"
    );
}

#[gpui::test]
async fn a_twice_buffer_gets_a_view_in_each_os_window(cx: &mut TestAppContext) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let kind = TestKind::new("file", ShowRule::Twice);
    let id = register(&kind, cx);

    show(id, &workspace_a, &pane_a, window_a, cx);
    show(id, &workspace_b, &pane_b, window_b, cx);

    assert_eq!(kind.views_made.get(), 2);
    let in_a = items(&pane_a, cx);
    let in_b = items(&pane_b, cx);
    assert_eq!(in_a.len(), 1);
    assert_eq!(in_b.len(), 1);
    assert_ne!(in_a, in_b, "each window has its own view");
    assert_eq!(held_windows(id, cx), vec![window_a, window_b]);
    let shown_in = cx.update(|cx| live::list(cx)[0].shown_in.clone());
    assert_eq!(shown_in, vec![window_a, window_b]);
    assert_eq!(cross_window_moves(cx), 0);
}

#[gpui::test]
async fn both_os_windows_asking_for_one_moves_buffer_in_one_turn_the_later_wins(
    cx: &mut TestAppContext,
) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let in_a = register(&TestKind::new("in a", ShowRule::Twice), cx);
    let in_b = register(&TestKind::new("in b", ShowRule::Twice), cx);
    show(in_a, &workspace_a, &pane_a, window_a, cx);
    show(in_b, &workspace_b, &pane_b, window_b, cx);
    let view_a = held_items(in_a, cx).remove(0).item_id();
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);

    cx.update(|cx| {
        window_a
            .update(cx, |_, window, cx| {
                live::show(id, &workspace_a, &pane_a, window, cx)
            })
            .expect("the window is open");
        window_b
            .update(cx, |_, window, cx| {
                live::show(id, &workspace_b, &pane_b, window, cx)
            })
            .expect("the window is open");
    });
    cx.run_until_parked();

    let held = held_items(id, cx);
    assert_eq!(held.len(), 1, "exactly one view");
    assert_eq!(
        held_windows(id, cx),
        vec![window_b],
        "the later request wins"
    );
    assert_eq!(active_item(&pane_b, cx), Some(held[0].item_id()));
    assert_eq!(items(&pane_a, cx), vec![view_a]);
    assert_eq!(
        active_item(&pane_a, cx),
        Some(view_a),
        "the other window shows its most recent other buffer"
    );
    assert_eq!(names_and_shown(cx)[0], ("term".into(), 1));
}

#[gpui::test]
async fn with_one_os_window_no_cross_window_path_runs(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let first = active_pane(&workspace, cx);
    let second = split(&workspace, window, cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);

    show(id, &workspace, &first, window, cx);
    let item = held_items(id, cx).remove(0).item_id();
    show(id, &workspace, &second, window, cx);
    show(id, &workspace, &first, window, cx);

    assert_eq!(cross_window_moves(cx), 0);
    assert_eq!(kind.views_made.get(), 1, "the one view moves between panes");
    assert_eq!(items(&first, cx), vec![item]);
    assert_eq!(held_windows(id, cx), vec![window]);
}

#[gpui::test]
async fn a_buffer_hidden_in_one_os_window_shows_in_the_other(cx: &mut TestAppContext) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);
    show(id, &workspace_a, &pane_a, window_a, cx);
    let item = held_items(id, cx).remove(0);
    hide(item.as_ref(), window_a, cx);
    drop(item);
    assert_eq!(names_and_shown(cx), vec![("term".into(), 0)]);

    show(id, &workspace_b, &pane_b, window_b, cx);

    assert_eq!(items(&pane_b, cx).len(), 1);
    assert!(items(&pane_a, cx).is_empty());
    assert_eq!(
        held_windows(id, cx),
        vec![window_b],
        "the hidden view in A is dropped"
    );
    assert_eq!(cross_window_moves(cx), 1);
}

#[gpui::test]
async fn a_move_whose_new_view_cannot_be_made_still_fills_the_pane_it_emptied(
    cx: &mut TestAppContext,
) {
    let (window_a, workspace_a) = init_test(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let pane_a = active_pane(&workspace_a, cx);
    let pane_b = active_pane(&workspace_b, cx);
    let fallbacks = count_fallbacks(cx);
    let kind = TestKind::new("term", ShowRule::Moves);
    let id = register(&kind, cx);
    show(id, &workspace_a, &pane_a, window_a, cx);
    kind.can_show.set(false);

    show(id, &workspace_b, &pane_b, window_b, cx);

    assert!(items(&pane_a, cx).is_empty());
    assert!(items(&pane_b, cx).is_empty());
    assert_eq!(*fallbacks.borrow(), vec![workspace_a.entity_id()]);
    assert!(has_echo(&workspace_b, &cannot_show_message("term"), cx));
}

#[gpui::test]
async fn the_quit_asks_once_about_a_modified_buffer_no_window_can_show(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let kind = TestKind::new("unshowable", ShowRule::Twice);
    kind.can_show.set(false);
    kind.modified.set(true);
    register(&kind, cx);
    let shown = TestKind::new("shown", ShowRule::Twice);
    shown.modified.set(true);
    let shown_id = register(&shown, cx);
    show(
        shown_id,
        &workspace,
        &active_pane(&workspace, cx),
        window,
        cx,
    );
    assert_eq!(
        cx.update(|cx| live::unviewable_dirty_names(cx)),
        vec![SharedString::from("unshowable")],
        "only the buffer with no view at all is listed"
    );
    let mut cx = gpui::VisualTestContext::from_window(window, cx);
    let quit = |cx: &mut gpui::VisualTestContext| {
        let task = workspace.update_in(cx, |workspace, window, cx| {
            workspace.prepare_to_close(workspace::CloseIntent::Quit, window, cx)
        });
        cx.run_until_parked();
        task
    };
    let expected = "unshowable contains unsaved edits but cannot be shown in any window, so it \
                    cannot be saved. Quit and lose them?";

    let cancelled = quit(&mut cx);
    let (message, _) = cx.pending_prompt().expect("the quit asks");
    assert_eq!(message, expected);
    cx.simulate_prompt_answer("Cancel");
    assert!(!cancelled.await.expect("the quit runs"), "cancel stops it");

    let going_on = quit(&mut cx);
    let (message, _) = cx.pending_prompt().expect("a new quit asks again");
    assert_eq!(message, expected);
    cx.simulate_prompt_answer("Quit Anyway");
    assert!(going_on.await.expect("the quit runs"));

    let again = quit(&mut cx);
    assert!(!cx.has_pending_prompt(), "the same quit asks once");
    assert!(again.await.expect("the quit runs"));
}

#[gpui::test]
async fn a_watch_callback_emits_one_updated_and_no_changed(cx: &mut TestAppContext) {
    init_test(cx).await;
    let (events, _subscription) = record_events(cx);
    let kind = TestKind::new("a", ShowRule::Twice);
    let id = register(&kind, cx);
    events.borrow_mut().clear();
    let changed = kind
        .watcher
        .borrow()
        .clone()
        .expect("register watched the kind");
    cx.update(|cx| changed(cx));
    cx.run_until_parked();
    assert_eq!(*events.borrow(), vec![LiveBuffersEvent::Updated(id)]);
}

#[gpui::test]
async fn row_equals_the_matching_list_row(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let first = register(&TestKind::new("a", ShowRule::Twice), cx);
    let second = register(&TestKind::new("b", ShowRule::Twice), cx);
    show(first, &workspace, &pane, window, cx);
    cx.update(|cx| {
        let rows = live::list(cx);
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(live::row(row.id, cx), Some(row));
        }
        assert_eq!(
            live::row(first, cx).map(|row| row.name.to_string()),
            Some("a".into())
        );
        assert_eq!(live::row(second, cx).map(|row| row.project), Some(None));
        assert_eq!(live::row(BufferId::new(999), cx), None);
    });
}

#[gpui::test]
async fn showing_a_buffer_advances_its_visited_time(cx: &mut TestAppContext) {
    let (window, workspace) = init_test(cx).await;
    let pane = active_pane(&workspace, cx);
    let id = register(&TestKind::new("a", ShowRule::Twice), cx);
    let before = cx.update(|cx| live::row(id, cx)).expect("row").visited;
    show(id, &workspace, &pane, window, cx);
    let after = cx.update(|cx| live::row(id, cx)).expect("row").visited;
    assert!(after >= before);
}
