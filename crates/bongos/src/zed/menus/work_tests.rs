//! The Work menu: its entries in order, that each one has a handler and none is removed, and that
//! its Inbox entry opens the inbox.

use std::sync::Arc;
use std::time::Duration;

use bongos_inbox::{Inbox, InboxDirs, InboxEvent, InboxState, InboxView};
use futures::{FutureExt as _, StreamExt as _, channel::mpsc, select_biased};
use gpui::{BorrowAppContext as _, Entity, Menu, MenuItem, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::MultiWorkspace;

use super::MenuPlatform;
use super::build;
use super::checks::{available_action_names, removed, unhandled};
use crate::zed::tests::init_test;

const WORK: [&str; 12] = [
    "Work=work::Show",
    "New Task=task::New",
    "Start Work=task::Start",
    "Task Details=task::ShowDetails",
    "Projects=project::List",
    "Open Project…=project::Open",
    "-",
    "Lanes=lanes::Show",
    "Start Lanes=lanes::Start",
    "Stop Lanes=lanes::Stop",
    "-",
    "Inbox=inbox::Open",
];

fn work_menu(cx: &mut TestAppContext) -> Menu {
    cx.update(|cx| build(MenuPlatform::Linux, cx))
        .into_iter()
        .find(|menu| menu.name == "Work")
        .expect("the bar has a Work menu")
}

/// Starts the app state, the handlers of the whole app and an enabled inbox in a temporary folder.
async fn start(cx: &mut TestAppContext) -> (Arc<workspace::AppState>, Entity<InboxState>, TempDir) {
    let app_state = init_test(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.inbox.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("inbox");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::zed::init(cx);
        bongos_emacs::init(cx);
        bongos_project_view::init(cx);
        let fs: Arc<dyn fs::Fs> = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_inbox::init(InboxDirs::at(root), fs, cx);
    });
    let inbox = cx.update(|cx| Inbox::global(cx).unwrap());
    wait_for_items(cx, &inbox, 0).await;
    (app_state, inbox, temp)
}

/// Waits, on the inbox's events, until its snapshot has `count` items.
async fn wait_for_items(cx: &mut TestAppContext, inbox: &Entity<InboxState>, count: usize) {
    let (sender, mut receiver) = mpsc::unbounded::<()>();
    let _subscriptions = cx.update(|cx| {
        let on_event = sender.clone();
        [
            cx.subscribe(inbox, move |_, _: &InboxEvent, _| {
                on_event.unbounded_send(()).ok();
            }),
            cx.observe(inbox, move |_, _| {
                sender.unbounded_send(()).ok();
            }),
        ]
    });
    let mut guard = cx.executor().timer(Duration::from_secs(30)).fuse();
    loop {
        let len = inbox.read_with(cx, |inbox, _| {
            inbox.snapshot().map(|snapshot| snapshot.len())
        });
        if len == Some(count) {
            return;
        }
        select_biased! {
            _ = receiver.next() => {}
            _ = guard => panic!("timed out waiting for {count} items"),
        }
    }
}

#[gpui::test]
fn the_work_menu_is_in_order(cx: &mut TestAppContext) {
    let menu = work_menu(cx);
    let lines: Vec<String> = menu
        .items
        .iter()
        .map(|item| match item {
            MenuItem::Action { name, action, .. } => format!("{name}={}", action.name()),
            MenuItem::Separator => "-".to_string(),
            MenuItem::Submenu(_) | MenuItem::SystemMenu(_) => panic!("unexpected menu entry"),
        })
        .collect();
    assert_eq!(lines, WORK);
}

#[gpui::test]
async fn every_entry_of_the_work_menu_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let (app_state, _inbox, _temp) = start(cx).await;
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let vcx = &mut VisualTestContext::from_window(*window, cx);
    let available = vcx.update(|window, cx| {
        window.draw(cx).clear();
        available_action_names(window, cx)
    });
    let menus = vec![work_menu(cx)];
    assert_eq!(unhandled(&menus, &available), Vec::<String>::new());
    assert_eq!(removed(&menus), Vec::<String>::new());
}

#[gpui::test]
async fn the_inbox_entry_opens_the_inbox(cx: &mut TestAppContext) {
    let (app_state, _inbox, _temp) = start(cx).await;
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let inbox_action = work_menu_action("Inbox", work_menu(cx));
    let vcx = &mut VisualTestContext::from_window(*window, cx);
    let open_views = |vcx: &mut VisualTestContext| {
        workspace.read_with(vcx, |workspace, cx| {
            workspace.items_of_type::<InboxView>(cx).count()
        })
    };
    assert_eq!(open_views(vcx), 0);
    vcx.update(|window, cx| {
        window.draw(cx).clear();
        window.dispatch_action(inbox_action, cx)
    });
    vcx.run_until_parked();
    assert_eq!(open_views(vcx), 1);
}

/// The action of the entry labeled `label`, as the menu would dispatch it.
fn work_menu_action(label: &str, menu: Menu) -> Box<dyn gpui::Action> {
    menu.items
        .into_iter()
        .find_map(|item| match item {
            MenuItem::Action { name, action, .. } if name == label => Some(action),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the Work menu has no {label} entry"))
}
