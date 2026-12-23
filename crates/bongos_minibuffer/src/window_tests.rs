//! Tests of prompts across windows in the `modal` style: one prompt per window, each window's
//! dialog and dim in its own workspace's modal layer, keys only for the focused window, a second
//! prompt replacing the first, and a closed window leaving nothing behind.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, BorrowAppContext as _, Bounds, Entity, FocusHandle,
    Focusable as _, KeyBinding, Pixels, Size, TestAppContext, VisualTestContext, WeakEntity,
    WindowHandle, px, size,
};
use project::Project;
use settings::{MinibufferStyleContent, SettingsStore};
use ui::prelude::*;
use workspace::item::test::TestItem;
use workspace::{
    AppState, MinibufferHost, MinibufferMessageOutcome, ModalLayer, ModalPreview, MultiWorkspace,
    SplitDirection, Workspace,
};
use zed_actions::minibuffer;

use crate::{
    Candidate, MESSAGES, Minibuffer, Session, SessionHandle, SessionView, Source,
    minibuffer_for_window, open,
};

const HOST: &str = "test_host";

/// The size of the first window of every test.
const FIRST: Size<Pixels> = size(px(1200.), px(800.));
/// The size of the second window, different so that each dialog is laid out for its own window.
const SECOND: Size<Pixels> = size(px(800.), px(600.));

type Log = Rc<RefCell<Vec<String>>>;

/// Routes `HOST` and the messages to the minibuffer in the `modal` style and binds the keys the
/// default keymap binds in a prompt.
fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.to_string(), MESSAGES.to_string()]);
                minibuffer.style = Some(MinibufferStyleContent::Modal);
            });
        });
        cx.bind_keys([KeyBinding::new(
            "escape",
            minibuffer::Cancel,
            Some("Minibuffer > Editor"),
        )]);
    });
    app_state
}

/// One window of one workspace, drawn at `viewport`, with focus on the workspace.
struct TestWindow {
    handle: AnyWindowHandle,
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

async fn add_window(
    cx: &mut TestAppContext,
    app_state: &Arc<AppState>,
    viewport: Size<Pixels>,
) -> TestWindow {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(viewport);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    TestWindow {
        handle: window.into(),
        workspace,
        cx,
    }
}

impl TestWindow {
    /// Makes this the active window, as a click on it would.
    fn activate(&mut self) {
        self.cx.update(|window, _| window.activate_window());
        self.cx.run_until_parked();
    }

    fn open(&mut self, session: Session) -> SessionHandle {
        let handle = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                open(workspace, session, window, cx)
            });
        self.cx.run_until_parked();
        handle
    }

    fn layer(&mut self) -> Entity<ModalLayer> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.modal_layer().clone())
    }

    fn host(&mut self) -> Option<MinibufferHost> {
        let layer = self.layer();
        layer.read_with(&self.cx, |layer, _| layer.minibuffer_modal())
    }

    fn view(&mut self) -> Option<Entity<SessionView>> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
    }

    fn strip(&mut self) -> Entity<Minibuffer> {
        let handle = self.handle;
        self.cx
            .update(|_, cx| minibuffer_for_window(handle, cx))
            .expect("the window has a strip")
    }

    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.cx.debug_bounds(selector)
    }

    fn focused(&mut self, handle: &FocusHandle) -> bool {
        self.cx
            .update(|window, cx| handle.contains_focused(window, cx))
    }

    fn dialog_focused(&mut self) -> bool {
        let view = self.view().expect("a session is open");
        let handle = view.read_with(&self.cx, |view, cx| view.focus_handle(cx));
        self.focused(&handle)
    }
}

fn session(log: &Log, prompt: &str) -> Session {
    let confirmed = log.clone();
    let cancelled = log.clone();
    Session::completing_read(HOST, prompt.to_string())
        .source(Source::Fixed(vec![
            Candidate::text("one"),
            Candidate::text("two"),
        ]))
        .on_confirm(move |_, _, _| confirmed.borrow_mut().push("confirmed".into()))
        .on_cancel(move |_, _| cancelled.borrow_mut().push("cancelled".into()))
}

fn input(handle: &SessionHandle, cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| handle.input(cx))
}

/// Stands in for the view a preview session offers to the dialog's preview column.
struct PreviewStandIn;

impl Render for PreviewStandIn {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().debug_selector(|| "preview-stand-in".to_string())
    }
}

/// Two windows, each with a large dialog open, the second window active.
struct TwoDialogs {
    first: TestWindow,
    second: TestWindow,
    first_log: Log,
    first_handle: SessionHandle,
}

async fn two_dialogs(cx: &mut TestAppContext) -> TwoDialogs {
    let app_state = init(cx);
    let mut first = add_window(cx, &app_state, FIRST).await;
    let mut second = add_window(cx, &app_state, SECOND).await;
    let first_log = Log::default();
    first.activate();
    let first_handle = first.open(session(&first_log, "First: "));
    second.activate();
    second.open(session(&Log::default(), "Second: ").on_preview(|_, _, _| {}));
    assert_eq!(first.host(), Some(MinibufferHost::Dialog));
    assert_eq!(second.host(), Some(MinibufferHost::Dialog));
    TwoDialogs {
        first,
        second,
        first_log,
        first_handle,
    }
}

#[gpui::test]
async fn minibuffer_two_windows_each_have_their_own_dialog_and_keys(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let mut first = add_window(cx, &app_state, FIRST).await;
    let mut second = add_window(cx, &app_state, SECOND).await;
    let (first_log, second_log) = (Log::default(), Log::default());
    first.activate();
    let first_handle = first.open(session(&first_log, "First: "));
    second.activate();
    let second_handle = second.open(session(&second_log, "Second: "));

    // Two layers, each hosting its own dialog.
    let (first_layer, second_layer) = (first.layer(), second.layer());
    assert_ne!(first_layer.entity_id(), second_layer.entity_id());
    assert_ne!(
        first.view().unwrap().entity_id(),
        second.view().unwrap().entity_id()
    );
    assert_ne!(first.strip().entity_id(), second.strip().entity_id());

    // Each window draws its own dim over its whole viewport and its own compact dialog centered
    // in it.
    for (window, viewport) in [(&mut first, FIRST), (&mut second, SECOND)] {
        let dim = window.bounds("modal-dialog-dim").expect("the dim is drawn");
        assert_eq!(dim.size, viewport);
        let dialog = window.bounds("modal-dialog").expect("the dialog is drawn");
        assert_eq!(dialog.size.width, px(560.));
        let center = viewport.width / 2.;
        assert!((dialog.center().x - center).abs() <= px(1.), "{dialog:?}");
        assert!(window.dialog_focused());
    }

    // Keys typed in one window reach its dialog alone.
    second.cx.simulate_input("tw");
    assert_eq!(input(&second_handle, &mut second.cx).as_deref(), Some("tw"));
    assert_eq!(input(&first_handle, &mut first.cx).as_deref(), Some(""));
    first.activate();
    first.cx.simulate_input("o");
    assert_eq!(input(&first_handle, &mut first.cx).as_deref(), Some("o"));
    assert_eq!(input(&second_handle, &mut second.cx).as_deref(), Some("tw"));

    // Esc in the first window closes its dialog and leaves the other one open.
    first.cx.simulate_keystrokes("escape");
    assert_eq!(*first_log.borrow(), ["cancelled"]);
    assert!(second_log.borrow().is_empty());
    assert_eq!(first.host(), None);
    assert!(first.bounds("modal-dialog-dim").is_none());
    assert_eq!(second.host(), Some(MinibufferHost::Dialog));
    second.cx.run_until_parked();
    assert!(second.bounds("modal-dialog-dim").is_some());
    assert!(second_handle.is_open());
}

#[gpui::test]
async fn minibuffer_dialog_over_a_terminal_takes_the_keys_and_esc_returns(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let mut window = add_window(cx, &app_state, FIRST).await;
    // An item in a split pane stands in for the terminal pane.
    let panel = window
        .workspace
        .update_in(&mut window.cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            let new_pane = workspace.split_pane(pane, SplitDirection::Right, window, cx);
            let panel = cx.new(TestItem::new);
            new_pane.update(cx, |pane, cx| {
                pane.add_item(Box::new(panel.clone()), true, true, None, window, cx)
            });
            window.focus(&panel.focus_handle(cx), cx);
            panel
        });
    window.cx.run_until_parked();
    let terminal = panel.read_with(&window.cx, |panel, cx| panel.focus_handle(cx));
    assert!(window.focused(&terminal));

    let log = Log::default();
    let handle = window.open(session(&log, "Pick: "));
    assert_eq!(window.host(), Some(MinibufferHost::Dialog));
    assert!(window.dialog_focused());
    assert!(!window.focused(&terminal));

    window.cx.simulate_input("tw");
    assert_eq!(input(&handle, &mut window.cx).as_deref(), Some("tw"));
    assert!(window.dialog_focused(), "typing kept focus in the dialog");

    window.cx.simulate_keystrokes("escape");
    assert_eq!(*log.borrow(), ["cancelled"]);
    assert_eq!(window.host(), None);
    assert!(window.focused(&terminal), "focus is back in the terminal");
}

#[gpui::test]
async fn minibuffer_second_prompt_replaces_the_first_and_cancels_it_once(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let mut window = add_window(cx, &app_state, FIRST).await;
    let (first_log, second_log) = (Log::default(), Log::default());
    let first = window.open(session(&first_log, "First: "));
    let first_view = window.view().unwrap().downgrade();

    let second = window.open(session(&second_log, "Second: "));
    window.cx.run_until_parked();
    assert_eq!(*first_log.borrow(), ["cancelled"]);
    assert!(second_log.borrow().is_empty());
    assert!(!first.is_open());
    assert!(second.is_open());
    assert_eq!(window.host(), Some(MinibufferHost::Dialog));
    assert_ne!(
        window.view().map(|view| view.downgrade()),
        Some(first_view.clone())
    );
    assert!(first_view.upgrade().is_none(), "the first view is gone");
    assert!(window.dialog_focused());

    // Closing the first again (its handle) and the second leaves the first at one cancel.
    window.cx.update(|window, cx| first.close(window, cx));
    window.cx.simulate_keystrokes("escape");
    assert_eq!(*first_log.borrow(), ["cancelled"]);
    assert_eq!(*second_log.borrow(), ["cancelled"]);
    assert_eq!(window.host(), None);
}

/// Closes the second window of `dialogs` with its dialog open, a preview offered and a message
/// held, and returns weak handles to everything the window owned.
fn close_second_with_a_message_held(
    dialogs: &mut TwoDialogs,
) -> (
    WeakEntity<ModalLayer>,
    WeakEntity<SessionView>,
    WeakEntity<PreviewStandIn>,
    WeakEntity<Minibuffer>,
) {
    let second = &mut dialogs.second;
    let preview = second.cx.new(|_| PreviewStandIn);
    let offered = second.workspace.update(&mut second.cx, |workspace, cx| {
        workspace.offer_modal_preview(
            Some(ModalPreview {
                header: "preview".into(),
                view: preview.clone().into(),
            }),
            cx,
        )
    });
    assert!(offered, "a large dialog keeps the preview");
    second
        .cx
        .update(|window, cx| crate::message(window, cx, "held"));
    second.cx.run_until_parked();
    let strip = second.strip();
    strip.read_with(&second.cx, |strip, _| {
        assert_eq!(
            strip.echo_line().map(|line| line.text.as_ref()),
            Some("held")
        );
        assert!(!strip.echo_visible(), "the dialog holds the message");
    });

    let weak = (
        second.layer().downgrade(),
        second.view().unwrap().downgrade(),
        preview.downgrade(),
        strip.downgrade(),
    );
    drop((preview, strip));
    second.cx.update(|window, _| window.remove_window());
    second.cx.run_until_parked();
    weak
}

#[gpui::test]
async fn minibuffer_closing_a_window_with_a_dialog_leaves_nothing_behind(cx: &mut TestAppContext) {
    let mut dialogs = two_dialogs(cx).await;
    let closed = dialogs.second.handle;
    let (layer, view, preview, strip) = close_second_with_a_message_held(&mut dialogs);
    // The test's own handles to the closed window's workspace go too.
    let TwoDialogs { first, second, .. } = dialogs;
    let workspace = second.workspace.downgrade();
    drop(second);
    first.cx.run_until_parked();

    assert!(cx.update(|cx| minibuffer_for_window(closed, cx)).is_none());
    assert!(workspace.upgrade().is_none(), "the workspace is gone");
    assert!(layer.upgrade().is_none(), "the modal layer is gone");
    assert!(view.upgrade().is_none(), "the session view is gone");
    assert!(preview.upgrade().is_none(), "the preview is gone");
    assert!(strip.upgrade().is_none(), "the strip is gone");
    assert!(
        cx.update(|cx| minibuffer_for_window(first.handle, cx))
            .is_some()
    );
}

#[gpui::test]
async fn minibuffer_dialog_still_works_after_the_other_window_closed(cx: &mut TestAppContext) {
    let mut dialogs = two_dialogs(cx).await;
    close_second_with_a_message_held(&mut dialogs);
    let TwoDialogs {
        mut first,
        first_log,
        first_handle,
        ..
    } = dialogs;

    // The platform activates the window that is left.
    first.activate();
    assert_eq!(first.host(), Some(MinibufferHost::Dialog));
    first.cx.run_until_parked();
    assert!(first.bounds("modal-dialog-dim").is_some());
    let dialog = first.bounds("modal-dialog").expect("the dialog is drawn");
    assert_eq!(dialog.size.width, px(560.));
    assert!(first.dialog_focused());

    first.cx.simulate_input("tw");
    assert_eq!(input(&first_handle, &mut first.cx).as_deref(), Some("tw"));
    assert!(first_log.borrow().is_empty());
    first.cx.simulate_keystrokes("escape");
    assert_eq!(*first_log.borrow(), ["cancelled"]);
    assert_eq!(first.host(), None);
    assert!(first.bounds("modal-dialog-dim").is_none());
}

#[gpui::test]
async fn minibuffer_message_for_a_closed_window_goes_to_the_log(cx: &mut TestAppContext) {
    let mut dialogs = two_dialogs(cx).await;
    let closed = dialogs.second.handle;
    close_second_with_a_message_held(&mut dialogs);
    let mut first = dialogs.first;

    // The closed window is still the one the platform calls active.
    assert_eq!(cx.update(|cx| cx.active_window()), Some(closed));
    let outcome = cx.update(|cx| crate::no_active_minibuffer(cx));
    assert_eq!(outcome, MinibufferMessageOutcome::Logged);

    // The window that is left heard nothing of it, nor of the held message.
    let strip = first.strip();
    strip.read_with(&first.cx, |strip, _| {
        assert!(strip.messages().is_empty(), "{:?}", strip.messages());
        assert!(strip.echo_line().is_none());
    });
    assert_eq!(first.host(), Some(MinibufferHost::Dialog));
}
