//! Tests of `buffer list: open` and `buffer list: bury`.

use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{Activity, BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_test_window::{FakeItem, Options, app_with_window};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Entity, SharedString, Task, TestAppContext, Window,
};
use theme::LoadThemes;
use workspace::{AppState, Workspace, item::ItemHandle};

use crate::{
    BUFFER_LIST_KIND, BUFFER_LIST_MODE, BUFFER_LIST_NAME, buffer_list_view_of, bury,
    list_buffer_id, open,
};

#[derive(Default)]
pub(crate) struct PlainKind {
    pub(crate) activity: Activity,
}

impl BufferKind for PlainKind {
    fn kind_name(&self) -> &'static str {
        "plain"
    }

    fn name(&self, _: &App) -> SharedString {
        "plain".into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("fundamental-mode")
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        // A plain buffer the list is opened over.
        let item = FakeItem::new("plain", cx);
        Some(Box::new(cx.new(|_| item)))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }

    fn activity(&self, _: &App) -> Activity {
        self.activity
    }
}

fn init_buffers(cx: &mut App) {
    bongos_buffers_core::init(cx);
    crate::init(cx);
}

/// The registry and the list, with no window; tests that open their own windows start here.
pub(crate) fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        init_buffers(cx);
    });
}

/// The registry, the list and a window, built by the shared bootstrap and not painted.
async fn setup(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    let world = app_with_window(
        cx,
        Options::default()
            .multi_workspace(false)
            .paint(false)
            .before(init_buffers),
    )
    .await;
    let window = world.cx.windows()[0];
    (window, world.workspace)
}

fn show_plain(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> BufferId {
    cx.update_window(window, |_, window, cx| {
        let id = live::register(Rc::new(PlainKind::default()), None, cx)
            .expect("the registry is installed");
        let pane = workspace.read(cx).active_pane().clone();
        live::show(id, workspace, &pane, window, cx);
        id
    })
    .expect("the window is open")
}

fn open_list(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    filter: Option<&str>,
    cx: &mut TestAppContext,
) {
    let filter = filter.map(str::to_string);
    cx.update_window(window, |_, window, cx| open(workspace, filter, window, cx))
        .expect("the window is open");
    cx.run_until_parked();
}

fn list_rows(cx: &mut TestAppContext) -> Vec<BufferId> {
    cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.kind == BUFFER_LIST_KIND)
            .map(|row| row.id)
            .collect()
    })
}

fn active_buffer(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<BufferId> {
    cx.update(|cx| {
        let item = workspace.read(cx).active_pane().read(cx).active_item()?;
        live::id_for_item(item.as_ref(), cx)
    })
}

#[gpui::test]
async fn open_twice_makes_one_buffer(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    open_list(&workspace, window, None, cx);
    let first = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    open_list(&workspace, window, None, cx);
    let second = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    assert_eq!(first, second);
    assert_eq!(list_rows(cx), vec![first]);
    assert_eq!(active_buffer(&workspace, cx), Some(first));
    let row = cx.update(|cx| live::row(first, cx)).expect("a row");
    assert_eq!(row.name.as_ref(), BUFFER_LIST_NAME);
    assert_eq!(row.mode.as_str(), BUFFER_LIST_MODE);
}

#[gpui::test]
async fn open_after_a_kill_makes_a_new_buffer(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    open_list(&workspace, window, None, cx);
    let first = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    cx.update(|cx| assert!(live::remove(first, cx)));
    assert_eq!(cx.update(|cx| list_buffer_id(cx)), None);
    open_list(&workspace, window, None, cx);
    let second = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    assert_ne!(first, second);
    assert_eq!(list_rows(cx), vec![second]);
}

#[gpui::test]
async fn the_list_is_in_its_own_listing_and_in_the_buffer_candidates(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    let plain = show_plain(&workspace, window, cx);
    open_list(&workspace, window, None, cx);
    let id = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    // The switcher lists `live::list`.
    let candidates: Vec<BufferId> = cx.update(|cx| live::list(cx).iter().map(|r| r.id).collect());
    assert!(candidates.contains(&id) && candidates.contains(&plain));
    let text = cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_pane()
            .read(cx)
            .active_item()
            .expect("an active item");
        let view = buffer_list_view_of(item.as_ref(), cx).expect("the list view");
        let listing_ids: Vec<BufferId> = view
            .read(cx)
            .listing()
            .lines
            .iter()
            .filter_map(|line| match line {
                bongos_buffer_list_model::Line::Row { row, .. } => Some(row.id),
                _ => None,
            })
            .collect();
        assert!(listing_ids.contains(&id));
        assert!(listing_ids.contains(&plain));
        view.read(cx).text(cx)
    });
    assert!(text.contains(BUFFER_LIST_NAME));
}

#[gpui::test]
async fn the_filter_is_set_and_cleared(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    open_list(&workspace, window, Some("plain"), cx);
    let filter = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let item = workspace
                .read(cx)
                .active_pane()
                .read(cx)
                .active_item()
                .expect("an active item");
            let view = buffer_list_view_of(item.as_ref(), cx).expect("the list view");
            let model = view.read(cx).listing().header.clone();
            model
        })
    };
    assert!(filter(cx).contains("name \"plain\""));
    open_list(&workspace, window, None, cx);
    assert!(!filter(cx).contains("name \""));
}

#[gpui::test]
async fn bury_shows_the_previous_buffer(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    let plain = show_plain(&workspace, window, cx);
    open_list(&workspace, window, None, cx);
    let list = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    assert_eq!(active_buffer(&workspace, cx), Some(list));
    cx.update_window(window, |_, window, cx| bury(&workspace, window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    assert_eq!(active_buffer(&workspace, cx), Some(plain));
    let row = cx.update(|cx| live::row(list, cx)).expect("still live");
    assert!(row.shown_in.is_empty());
}

#[gpui::test]
async fn bury_without_a_live_previous_buffer_only_hides(cx: &mut TestAppContext) {
    let (window, workspace) = setup(cx).await;
    let plain = show_plain(&workspace, window, cx);
    open_list(&workspace, window, None, cx);
    let list = cx.update(|cx| list_buffer_id(cx)).expect("the list exists");
    cx.update(|cx| assert!(live::remove(plain, cx)));
    cx.update_window(window, |_, window, cx| bury(&workspace, window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    let row = cx.update(|cx| live::row(list, cx)).expect("still live");
    assert!(row.shown_in.is_empty());
}
