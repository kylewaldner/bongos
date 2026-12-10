//! The tray icon through a fake tray: published while the server and `server.tray` are on, its
//! New Window and Quit entries, and an instance that runs on where there is no tray.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Result, anyhow};
use bongos_minibuffer::ReadKeyView;
use gpui::{AnyWindowHandle, App, BorrowAppContext as _, Task, TestAppContext, WindowHandle};
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace};

use crate::quit::{self, QuitHost, RunsSettled};
use crate::session_tests::{Harness, init_harness, open_editor, open_window, set_server_enabled};
use crate::survival;
use crate::survival_tests::{close_window, empty_window_fallback, only_window, window_count, wire};
use crate::tray::{self, Activate, Published, TrayHost, TrayItem, TrayState};

/// Stands in for the desktop's tray: the menus published, the entry chooser it was handed, and
/// the items taken down.
#[derive(Default)]
struct FakeTray {
    menus: RefCell<Vec<Vec<TrayItem>>>,
    activate: RefCell<Option<Activate>>,
    /// Whether publishing fails as with no session bus.
    no_bus: Cell<bool>,
    taken_down: Arc<AtomicUsize>,
}

/// A published item; dropping it takes it down.
struct FakeItem(Arc<AtomicUsize>);

impl Drop for FakeItem {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl TrayHost for FakeTray {
    fn publish(
        &self,
        menu: &'static [TrayItem],
        activate: Activate,
        _: &mut App,
    ) -> Task<Result<Published>> {
        self.menus.borrow_mut().push(menu.to_vec());
        if self.no_bus.get() {
            return Task::ready(Err(anyhow!("no session bus")));
        }
        *self.activate.borrow_mut() = Some(activate);
        Task::ready(Ok(Box::new(FakeItem(self.taken_down.clone()))))
    }
}

impl FakeTray {
    /// Chooses `item` in the menu, through the chooser the bus calls.
    fn choose(&self, item: TrayItem, cx: &mut TestAppContext) {
        let activate = self
            .activate
            .borrow()
            .clone()
            .expect("an item was published");
        activate(item);
        cx.run_until_parked();
    }
}

/// Stands in for the app behind the quit: it brings a window up through `ensure_window`, as the
/// app does, and counts those calls.
struct FakeQuitHost {
    app_state: Arc<AppState>,
    ensures: Rc<Cell<usize>>,
}

impl QuitHost for FakeQuitHost {
    fn live_chats(&self, _: &App) -> Vec<String> {
        Vec::new()
    }

    fn live_runs(&self, _: &mut App) -> Vec<String> {
        Vec::new()
    }

    fn settle_runs(&self, _: Option<AnyWindowHandle>, _: &mut App) -> Task<RunsSettled> {
        Task::ready(RunsSettled::Proceed)
    }

    fn ensure_window(&self, cx: &mut App) -> Task<Result<()>> {
        self.ensures.set(self.ensures.get() + 1);
        let calls = Rc::new(Cell::new(0));
        let fallback = empty_window_fallback(&self.app_state, &calls);
        survival::ensure_window(self.app_state.clone(), fallback, cx)
    }

    fn quit_unasked(&self, _: &mut App) {}

    fn quit_now(&self, _: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }
}

struct Test {
    app_state: Arc<AppState>,
    harness: Harness,
    tray: Rc<FakeTray>,
    /// How many times the app's `ensure_window` ran.
    ensures: Rc<Cell<usize>>,
}

fn set_tray(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.server.get_or_insert_default().tray = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
}

/// Starts the server with the given settings, then the tray through a fake, with a quit host.
async fn init_test(
    server: bool,
    tray_setting: bool,
    no_bus: bool,
    cx: &mut TestAppContext,
) -> Test {
    let (app_state, harness) = init_harness(cx).await;
    set_tray(tray_setting, cx);
    set_server_enabled(server, cx);
    let tray = Rc::new(FakeTray::default());
    tray.no_bus.set(no_bus);
    let ensures = Rc::new(Cell::new(0));
    let host = tray.clone();
    let quit_host = Rc::new(FakeQuitHost {
        app_state: app_state.clone(),
        ensures: ensures.clone(),
    });
    cx.update(|cx| {
        quit::set_host(quit_host, cx);
        tray::init(host, cx);
    });
    cx.run_until_parked();
    Test {
        app_state,
        harness,
        tray,
        ensures,
    }
}

fn state(cx: &mut TestAppContext) -> TrayState {
    cx.update(|cx| tray::state(cx))
}

/// The quit question open in `window`, if one is.
fn open_question(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Option<String> {
    window
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .active_modal::<ReadKeyView>(cx)
                .map(|view| view.read(cx).prompt_text().to_string())
        })
        .unwrap()
}

#[gpui::test]
async fn test_published_at_start_when_enabled(cx: &mut TestAppContext) {
    let test = init_test(true, true, false, cx).await;

    assert_eq!(state(cx), TrayState::Published);
    assert_eq!(
        *test.tray.menus.borrow(),
        vec![vec![TrayItem::NewWindow, TrayItem::Quit]],
        "published once, with New Window and Quit"
    );
    let labels = TrayItem::MENU.map(TrayItem::label);
    assert_eq!(labels, ["New Window", "Quit"]);
    assert_eq!(test.tray.taken_down.load(Ordering::SeqCst), 0);

    // Turning the server off takes the item down.
    set_server_enabled(false, cx);
    assert_eq!(state(cx), TrayState::Disabled);
    assert_eq!(test.tray.taken_down.load(Ordering::SeqCst), 1);
}

#[gpui::test]
async fn test_new_window_runs_ensure_window(cx: &mut TestAppContext) {
    let test = init_test(true, true, false, cx).await;
    let _wiring = wire(cx);
    assert_eq!(window_count(cx), 0);

    test.tray.choose(TrayItem::NewWindow, cx);
    assert_eq!(test.ensures.get(), 1);
    assert_eq!(window_count(cx), 1, "a window came up");
    let window = only_window(cx);

    // With a window open it is focused, and no other opens.
    test.tray.choose(TrayItem::NewWindow, cx);
    assert_eq!(test.ensures.get(), 2);
    assert_eq!(only_window(cx), window);
}

#[gpui::test]
async fn test_quit_dispatches_quit_and_its_prompt_shows(cx: &mut TestAppContext) {
    let test = init_test(true, true, false, cx).await;
    let _wiring = wire(cx);
    let window = open_window(&test.app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));
    cx.run_until_parked();

    // With a window open the question shows in it.
    test.tray.choose(TrayItem::Quit, cx);
    let question = open_question(window.window, cx).expect("the quit asks in the window");
    assert!(question.contains("a.txt"), "{question:?}");
    cx.update(|cx| quit::answer(bongos_server_model::QuitChoice::Cancel, cx));
    cx.run_until_parked();
    assert_eq!(open_question(window.window, cx), None);

    // At zero windows a window comes up for the question.
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);
    test.tray.choose(TrayItem::Quit, cx);
    let reopened = only_window(cx);
    let question = open_question(reopened, cx).expect("the quit asks in the window it opened");
    assert!(question.contains("a.txt"), "{question:?}");
    assert!(cx.update(|cx| quit::is_asking(cx)));
    assert_eq!(test.harness.quits.get(), 0, "nothing quit yet");
}

#[gpui::test]
async fn test_missing_bus_logs_once_and_the_app_runs_on(cx: &mut TestAppContext) {
    let test = init_test(true, true, true, cx).await;
    let _wiring = wire(cx);

    assert_eq!(state(cx), TrayState::Unavailable);
    assert_eq!(cx.update(|cx| tray::unavailable_logged(cx)), 1);

    // Wanted again, it tries again and logs nothing more.
    set_tray(false, cx);
    set_tray(true, cx);
    assert_eq!(test.tray.menus.borrow().len(), 2);
    assert_eq!(state(cx), TrayState::Unavailable);
    assert_eq!(
        cx.update(|cx| tray::unavailable_logged(cx)),
        1,
        "logged once"
    );

    // The instance runs on: it outlives its windows and still brings one up.
    assert!(cx.update(|cx| survival::keeps_running(cx)));
    let host = cx.update(|cx| quit::host(cx).expect("a quit host"));
    let opening = cx.update(|cx| host.ensure_window(cx));
    cx.run_until_parked();
    opening.await.unwrap();
    assert_eq!(window_count(cx), 1);
    assert_eq!(test.harness.quits.get(), 0);
}

#[gpui::test]
async fn test_tray_setting_off_publishes_nothing(cx: &mut TestAppContext) {
    let test = init_test(true, false, false, cx).await;
    assert_eq!(state(cx), TrayState::Disabled);
    assert!(test.tray.menus.borrow().is_empty());

    // Neither does the server off with the tray on.
    set_server_enabled(false, cx);
    set_tray(true, cx);
    assert_eq!(state(cx), TrayState::Disabled);
    assert!(test.tray.menus.borrow().is_empty());

    // Both on, it shows.
    set_server_enabled(true, cx);
    assert_eq!(state(cx), TrayState::Published);
    assert_eq!(test.tray.menus.borrow().len(), 1);
}
