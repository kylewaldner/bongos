//! Tests of the preview session: the one pane slot it owns, the transient editor over a file, and
//! that ending the session leaves the workspace as it found it.

use std::{cell::RefCell, rc::Rc};

use bongos_minibuffer::SessionHandle;
use breadcrumbs::Breadcrumbs;
use editor::Editor;
use futures::channel::oneshot;
use gpui::{
    Action as _, App, AppContext as _, BorrowAppContext as _, Context, DismissEvent, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyBinding, Pixels, Render, Size, Styled as _, Task, TestAppContext, VisualTestContext, Window,
    WindowHandle, div, px, size,
};
use language::Point;
use project::{Fs as _, Project, ProjectPath};
use settings::{MinibufferStyleContent, Settings as _, SettingsStore};
use theme::ActiveTheme as _;
use workspace::{
    AppState, DialogSize, ItemHandle, ModalPreview, ModalView, MultiWorkspace, Pane, SaveIntent,
    SplitDirection, Workspace, WorkspaceHandle as _,
    dock::{DockPosition, test::TestPanel},
    item::test::TestItem,
    pane,
};
use zed_actions::minibuffer;

use crate::NavigationSettings;
use crate::goto_file::{self, HOST};
use crate::goto_file_open::FileTarget;
use crate::preview::{
    LineOfInterest, NO_PREVIEW, Preview, PreviewFrame, PreviewMessage, PreviewSession,
    PreviewTarget,
};
use crate::switcher;
use crate::target::PaneChoice;
use crate::test_support::{WorldSnapshot, world_snapshot};

/// A workspace on `/root` holding `files`, with nothing open yet.
async fn setup(
    cx: &mut TestAppContext,
    files: &[(&str, Vec<u8>)],
) -> (Entity<Workspace>, VisualTestContext) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        NavigationSettings::register(cx);
        params
    });
    let fake = params.fs.as_fake();
    fake.create_dir("/root".as_ref())
        .await
        .expect("the root directory is created");
    for (name, content) in files {
        fake.insert_file(format!("/root/{name}"), content.clone())
            .await;
    }
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    (workspace, cx)
}

fn lines(name: &str, count: usize) -> Vec<u8> {
    (0..count)
        .map(|ix| format!("{name} line {ix}\n"))
        .collect::<String>()
        .into_bytes()
}

fn project_path(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> ProjectPath {
    cx.read(|cx| workspace.file_project_paths(cx))
        .into_iter()
        .find(|path| path.path.file_name() == Some(name))
        .expect("the file is in the worktree")
}

async fn open(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Box<dyn ItemHandle> {
    let path = project_path(workspace, name, cx);
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, None, true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    item
}

fn new_session(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<PreviewSession> {
    cx.update(|_, cx| cx.new(|cx| PreviewSession::new(workspace, cx)))
}

fn send(session: &Entity<PreviewSession>, preview: Preview, cx: &mut VisualTestContext) {
    session.update_in(cx, |session, window, cx| {
        session.update(preview, window, cx)
    });
}

/// A modal standing in for the picker, which holds the focus while it previews.
struct PickerStandIn {
    focus_handle: FocusHandle,
}

impl EventEmitter<DismissEvent> for PickerStandIn {}

impl Focusable for PickerStandIn {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for PickerStandIn {}

impl Render for PickerStandIn {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("picker").track_focus(&self.focus_handle).size_10()
    }
}

/// Opens the stand-in picker, so no pane is focused while the session previews.
fn picker_takes_focus(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| PickerStandIn {
            focus_handle: cx.focus_handle(),
        })
    });
    cx.run_until_parked();
}

fn snapshot(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> WorldSnapshot {
    cx.update(|_, cx| world_snapshot(workspace, cx))
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    cx.read(|cx| workspace.read(cx).active_pane().clone())
}

fn slot(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<gpui::AnyView> {
    cx.read(|cx| pane.read(cx).preview().cloned())
}

fn slot_id(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<EntityId> {
    slot(pane, cx).map(|view| view.entity_id())
}

fn slot_message(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<String> {
    let message = slot(pane, cx)?.downcast::<PreviewMessage>().ok()?;
    Some(cx.read(|cx| message.read(cx).text().to_string()))
}

fn slot_frame(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<Entity<PreviewFrame>> {
    slot(pane, cx)?.downcast::<PreviewFrame>().ok()
}

/// The transient editor in the slot's frame.
fn slot_editor(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<Entity<Editor>> {
    let frame = slot_frame(pane, cx)?;
    Some(cx.read(|cx| frame.read(cx).editor().clone()))
}

fn path_target(path: ProjectPath, row: Option<u32>, pane: &Entity<Pane>) -> Preview {
    Preview::Highlight(PreviewTarget::Path {
        path,
        row,
        ranges: Vec::new(),
        pane: pane.clone(),
    })
}

#[gpui::test]
async fn an_inactive_item_previews_in_its_pane_and_confirm_or_cancel_clear_the_slot_first(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(
        cx,
        &[("one.txt", lines("one", 40)), ("two.txt", lines("two", 40))],
    )
    .await;
    let cx = &mut cx;
    let one = open(&workspace, "one.txt", cx).await;
    open(&workspace, "two.txt", cx).await;
    let pane = active_pane(&workspace, cx);
    picker_takes_focus(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);

    let highlight_one = |cx: &mut VisualTestContext| {
        send(
            &session,
            Preview::Highlight(PreviewTarget::Item {
                pane: pane.clone(),
                item: one.boxed_clone(),
            }),
            cx,
        );
        cx.run_until_parked();
    };

    highlight_one(cx);
    assert_eq!(slot_id(&pane, cx), Some(one.item_id()));
    assert_eq!(snapshot(&workspace, cx).without_previews(), before);
    send(&session, Preview::Confirmed, cx);
    assert_eq!(slot_id(&pane, cx), None, "confirm clears the slot first");

    highlight_one(cx);
    assert_eq!(slot_id(&pane, cx), Some(one.item_id()));
    send(&session, Preview::Cancelled, cx);
    assert_eq!(slot_id(&pane, cx), None, "cancel clears the slot first");
    cx.run_until_parked();
    assert_eq!(snapshot(&workspace, cx), before);

    // The active item needs no slot.
    let two = cx.read(|cx| pane.read(cx).active_item().expect("two is active"));
    send(
        &session,
        Preview::Highlight(PreviewTarget::Item {
            pane: pane.clone(),
            item: two,
        }),
        cx,
    );
    assert_eq!(slot_id(&pane, cx), None);
}

#[gpui::test]
async fn an_item_in_a_closed_dock_previews_in_the_active_center_pane_and_the_dock_stays_closed(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(cx, &[("one.txt", lines("one", 40))]).await;
    let cx = &mut cx;
    open(&workspace, "one.txt", cx).await;
    let center = active_pane(&workspace, cx);
    let docked = cx.update(|_, cx| cx.new(TestItem::new));
    let dock_pane = workspace.update_in(cx, |workspace, window, cx| {
        let dock_pane = cx.new(|cx| {
            Pane::new(
                workspace.weak_handle(),
                workspace.project().clone(),
                Default::default(),
                None,
                gpui::NoAction.boxed_clone(),
                false,
                window,
                cx,
            )
        });
        dock_pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(docked.clone()), false, false, None, window, cx);
        });
        let panel = cx.new(|cx| {
            let mut panel = TestPanel::new(DockPosition::Bottom, 100, cx);
            panel.pane = Some(dock_pane.clone());
            panel
        });
        workspace.add_panel(panel, window, cx);
        dock_pane
    });
    cx.run_until_parked();
    let dock_is_open = |cx: &mut VisualTestContext| {
        cx.read(|cx| workspace.read(cx).bottom_dock().read(cx).is_open())
    };
    assert!(!dock_is_open(cx));
    picker_takes_focus(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);

    send(
        &session,
        Preview::Highlight(PreviewTarget::Item {
            pane: dock_pane.clone(),
            item: Box::new(docked.clone()),
        }),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(slot_id(&center, cx), Some(docked.entity_id()));
    assert_eq!(slot_id(&dock_pane, cx), None);
    assert!(!dock_is_open(cx), "no dock opens");

    send(&session, Preview::Cancelled, cx);
    cx.run_until_parked();
    assert_eq!(snapshot(&workspace, cx), before);
    assert!(!dock_is_open(cx));
}

#[gpui::test]
async fn a_path_previews_in_a_transient_editor_that_is_not_an_item_nor_in_recent_history(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(
        cx,
        &[("one.txt", lines("one", 40)), ("two.txt", lines("two", 40))],
    )
    .await;
    let cx = &mut cx;
    open(&workspace, "one.txt", cx).await;
    let pane = active_pane(&workspace, cx);
    picker_takes_focus(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);

    send(
        &session,
        path_target(project_path(&workspace, "two.txt", cx), Some(3), &pane),
        cx,
    );
    cx.run_until_parked();

    let editor = slot_editor(&pane, cx).expect("the slot shows an editor");
    assert_eq!(
        cx.read(|cx| session.read(cx).path_editor()),
        Some(editor.clone())
    );
    cx.read(|cx| {
        let editor = editor.read(cx);
        assert!(editor.read_only(cx));
        assert!(editor.text(cx).starts_with("two line 0\n"));
    });
    let item_ids = cx.read(|cx| {
        workspace
            .read(cx)
            .item_panes(cx)
            .iter()
            .flat_map(|pane| {
                pane.read(cx)
                    .items()
                    .map(|item| item.item_id())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    });
    assert!(
        !item_ids.contains(&editor.entity_id()),
        "not a workspace item"
    );
    let during = snapshot(&workspace, cx);
    assert_eq!(
        during.recent_navigation_history,
        before.recent_navigation_history
    );
    assert_eq!(during.without_previews(), before);

    send(&session, Preview::Cancelled, cx);
    cx.run_until_parked();
    assert_eq!(snapshot(&workspace, cx), before);
}

#[gpui::test]
async fn a_row_is_centered_with_ranges_painted_and_another_row_reuses_the_editor(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(cx, &[("long.txt", lines("long", 200))]).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    let path = project_path(&workspace, "long.txt", cx);
    let session = new_session(&workspace, cx);

    let centered_row = |editor: &Entity<Editor>, cx: &mut VisualTestContext| {
        editor.update_in(cx, |editor, _, cx| {
            let visible = editor
                .visible_line_count()
                .expect("the editor was laid out");
            editor.scroll_position(cx).y + visible / 2.
        })
    };

    send(
        &session,
        Preview::Highlight(PreviewTarget::Path {
            path: path.clone(),
            row: Some(100),
            ranges: vec![Point::new(100, 5)..Point::new(100, 9)],
            pane: pane.clone(),
        }),
        cx,
    );
    cx.run_until_parked();
    let editor = slot_editor(&pane, cx).expect("the slot shows an editor");
    let center = centered_row(&editor, cx);
    assert!(
        (center - 100.).abs() <= 1.5,
        "row 100 is centered, center is {center}"
    );
    let highlights = editor.update_in(cx, |editor, window, cx| {
        editor
            .all_text_background_highlights(window, cx)
            .into_iter()
            .map(|(range, _)| {
                (
                    (range.start.row().0, range.start.column()),
                    (range.end.row().0, range.end.column()),
                )
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(highlights, [((100, 5), (100, 9))]);

    send(&session, path_target(path, Some(150), &pane), cx);
    cx.run_until_parked();
    let reused = slot_editor(&pane, cx).expect("the slot shows an editor");
    assert_eq!(
        reused.entity_id(),
        editor.entity_id(),
        "the editor is reused"
    );
    let center = centered_row(&reused, cx);
    assert!(
        (center - 150.).abs() <= 1.5,
        "row 150 is centered, center is {center}"
    );
}

#[gpui::test]
async fn a_file_above_the_size_limit_shows_the_skipped_line(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx, &[("big.txt", vec![b'a'; 3_400_000])]).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    let session = new_session(&workspace, cx);

    send(
        &session,
        path_target(project_path(&workspace, "big.txt", cx), None, &pane),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(
        slot_message(&pane, cx).as_deref(),
        Some("Preview skipped: 3.4 MB")
    );
    assert_eq!(cx.read(|cx| session.read(cx).path_editor()), None);
}

#[gpui::test]
async fn the_previewed_pane_closing_drops_the_slot_without_panic(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx, &[("one.txt", lines("one", 40))]).await;
    let cx = &mut cx;
    let left = active_pane(&workspace, cx);
    let right = workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(left.clone(), SplitDirection::Right, window, cx)
    });
    cx.run_until_parked();
    let path = project_path(&workspace, "one.txt", cx);
    let session = new_session(&workspace, cx);

    send(&session, path_target(path.clone(), Some(5), &right), cx);
    cx.run_until_parked();
    assert!(slot_editor(&right, cx).is_some());
    assert_eq!(
        cx.read(|cx| session.read(cx).slot_pane()),
        Some(right.clone())
    );

    right.update(cx, |_, cx| {
        cx.emit(pane::Event::Remove {
            focus_on_pane: None,
        })
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workspace.read(cx).center_panes()),
        vec![left.clone()]
    );
    assert_eq!(cx.read(|cx| session.read(cx).slot_pane()), None);
    assert_eq!(slot_id(&right, cx), None);
    drop(right);
    cx.run_until_parked();

    send(&session, Preview::Cancelled, cx);
    send(&session, path_target(path, Some(5), &left), cx);
    cx.run_until_parked();
    assert!(slot_editor(&left, cx).is_some(), "the session goes on");
}

#[gpui::test]
async fn a_load_for_an_older_highlight_that_finishes_last_is_dropped(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(
        cx,
        &[("one.txt", lines("one", 40)), ("two.txt", lines("two", 40))],
    )
    .await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    let one = project_path(&workspace, "one.txt", cx);
    let two = project_path(&workspace, "two.txt", cx);
    let session = new_session(&workspace, cx);

    let (release_one, gate) = oneshot::channel::<()>();
    let gate = Rc::new(RefCell::new(Some(gate)));
    let gated_path = one.clone();
    session.update(cx, |session, _| {
        session.set_load_buffer(Rc::new(move |project, path, cx| {
            let open = project.update(cx, |project, cx| project.open_buffer(path.clone(), cx));
            let gate = (path == gated_path)
                .then(|| gate.borrow_mut().take())
                .flatten();
            cx.spawn(async move |_| {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
                open.await
            })
        }));
    });

    send(&session, path_target(one, Some(1), &pane), cx);
    cx.run_until_parked();
    assert_eq!(slot_id(&pane, cx), None, "the load of one is held");

    send(&session, path_target(two, Some(1), &pane), cx);
    cx.run_until_parked();
    let editor = slot_editor(&pane, cx).expect("two is shown");
    assert!(cx.read(|cx| editor.read(cx).text(cx).starts_with("two")));

    release_one.send(()).ok();
    cx.run_until_parked();
    let shown = slot_editor(&pane, cx).expect("an editor is shown");
    assert_eq!(
        shown.entity_id(),
        editor.entity_id(),
        "the late load of one is dropped"
    );
    assert!(cx.read(|cx| shown.read(cx).text(cx).starts_with("two")));
}

#[gpui::test]
async fn a_failing_open_shows_no_preview_and_changes_nothing_else(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx, &[("one.txt", lines("one", 40))]).await;
    let cx = &mut cx;
    open(&workspace, "one.txt", cx).await;
    let pane = active_pane(&workspace, cx);
    picker_takes_focus(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);
    session.update(cx, |session, _| {
        session.set_load_buffer(Rc::new(|_, _, _| {
            Task::ready(Err(anyhow::anyhow!("the file cannot be read")))
        }));
    });

    send(
        &session,
        path_target(project_path(&workspace, "one.txt", cx), Some(2), &pane),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(slot_message(&pane, cx).as_deref(), Some(NO_PREVIEW));
    assert_eq!(snapshot(&workspace, cx).without_previews(), before);

    send(&session, Preview::Cancelled, cx);
    cx.run_until_parked();
    assert_eq!(snapshot(&workspace, cx), before);
}

// The preview in a minibuffer dialog (the `modal` style).

/// The name of the stand-in large dialog, routed to the minibuffer with go to file.
const DIALOG_STAND_IN: &str = "preview_dialog_stand_in";

/// A workspace on `/root` holding `files`, 1280x800, with go to file and the stand-in dialog
/// routed to the minibuffer in `style`.
async fn dialog_setup(
    cx: &mut TestAppContext,
    files: &[(&str, Vec<u8>)],
    style: MinibufferStyleContent,
) -> (Entity<Workspace>, VisualTestContext) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![
                    HOST.to_string(),
                    DIALOG_STAND_IN.to_string(),
                    switcher::HOST.to_string(),
                ]);
                minibuffer.style = Some(style);
            });
        });
    });
    let fake = params.fs.as_fake();
    fake.create_dir("/root".as_ref())
        .await
        .expect("the root directory is created");
    for (name, content) in files {
        fake.insert_file(format!("/root/{name}"), content.clone())
            .await;
    }
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    resize(&mut cx, size(px(1280.), px(800.)));
    (workspace, cx)
}

fn resize(cx: &mut VisualTestContext, viewport: Size<Pixels>) {
    cx.simulate_resize(viewport);
    cx.run_until_parked();
}

/// A large dialog standing in for a picker whose preview session the test drives.
struct DialogStandIn {
    focus_handle: FocusHandle,
}

impl EventEmitter<DismissEvent> for DialogStandIn {}

impl Focusable for DialogStandIn {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for DialogStandIn {
    fn minibuffer_name(&self) -> Option<&'static str> {
        Some(DIALOG_STAND_IN)
    }

    fn dialog_has_preview(&self) -> bool {
        true
    }
}

impl Render for DialogStandIn {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("dialog").track_focus(&self.focus_handle).size_10()
    }
}

fn open_dialog_stand_in(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |_, cx| DialogStandIn {
            focus_handle: cx.focus_handle(),
        })
    });
    cx.run_until_parked();
    assert_eq!(
        dialog_size(workspace, cx),
        Some(DialogSize::Large),
        "the stand-in opens as a large dialog"
    );
}

fn dialog_size(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<DialogSize> {
    cx.read(|cx| {
        workspace
            .read(cx)
            .modal_layer()
            .read(cx)
            .dialog_shape()
            .map(|shape| shape.size)
    })
}

/// What the dialog's preview column holds.
fn column(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<ModalPreview> {
    cx.read(|cx| {
        workspace
            .read(cx)
            .modal_layer()
            .read(cx)
            .dialog_preview()
            .cloned()
    })
}

fn column_header(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    column(workspace, cx).map(|preview| preview.header.to_string())
}

fn column_editor(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<Editor>> {
    column(workspace, cx)?.view.downcast::<Editor>().ok()
}

fn column_message(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    let message = column(workspace, cx)?
        .view
        .downcast::<PreviewMessage>()
        .ok()?;
    Some(cx.read(|cx| message.read(cx).text().to_string()))
}

/// Whether the dialog draws its preview column (it does only in a large enough window).
fn column_drawn(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("modal-dialog-preview").is_some()
}

/// The panes whose preview slot holds a view.
fn panes_with_a_slot(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<EntityId> {
    cx.read(|cx| {
        workspace
            .read(cx)
            .item_panes(cx)
            .iter()
            .filter(|pane| pane.read(cx).preview().is_some())
            .map(|pane| pane.entity_id())
            .collect()
    })
}

fn open_goto_file(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> SessionHandle {
    let handle =
        cx.update(|window, cx| goto_file::start(workspace, PaneChoice::Default, window, cx));
    cx.run_until_parked();
    handle.expect("go to file opens")
}

fn type_input(handle: &SessionHandle, text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| handle.set_input(text, window, cx));
    cx.run_until_parked();
}

/// Moves the selection down one row; `menu::SelectNext` is the picker's own key in every host
/// (built by name, so this crate needs no dependency on `menu`).
fn select_next(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let action = cx
            .build_action("menu::SelectNext", None)
            .expect("menu::SelectNext is registered");
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
}

fn selected_path(handle: &SessionHandle, cx: &mut VisualTestContext) -> Option<String> {
    let value = cx.read(|cx| handle.selected(cx))?;
    match value.downcast_ref::<FileTarget>()? {
        FileTarget::Project(path) => Some(path.path.as_unix_str().to_string()),
        FileTarget::Abs(path) => Some(path.display().to_string()),
    }
}

fn editor_text(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
    cx.read(|cx| editor.read(cx).text(cx))
}

fn cursor_row(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> u32 {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head().row
    })
}

/// The snapshot a picker must leave as it found it; a pane that takes the focus back when the
/// picker closes stamps its active item again, so the stamps are dropped.
fn stable_snapshot(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> WorldSnapshot {
    without_stamps(snapshot(workspace, cx))
}

fn without_stamps(mut snapshot: WorldSnapshot) -> WorldSnapshot {
    for pane in &mut snapshot.panes {
        for (_, stamp) in &mut pane.activation_history {
            *stamp = 0;
        }
    }
    snapshot
}

fn kotlin_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("Alpha.kt", lines("alpha", 30)),
        ("Beta.kt", lines("beta", 30)),
        ("Gamma.kt", lines("gamma", 30)),
    ]
}

#[gpui::test]
async fn in_modal_style_the_selected_file_shows_in_the_dialog_column_and_no_pane_gets_a_slot(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;

    let handle = open_goto_file(&workspace, cx);
    assert_eq!(dialog_size(&workspace, cx), Some(DialogSize::Large));
    type_input(&handle, "Beta", cx);
    assert_eq!(selected_path(&handle, cx).as_deref(), Some("Beta.kt"));

    assert_eq!(column_header(&workspace, cx).as_deref(), Some("Beta.kt"));
    let editor = column_editor(&workspace, cx).expect("the column shows an editor");
    assert!(editor_text(&editor, cx).starts_with("beta line 0\n"));
    assert!(cx.read(|cx| editor.read(cx).read_only(cx)));
    let marked = cx.read(|cx| {
        editor
            .read(cx)
            .highlighted_rows::<LineOfInterest>(cx)
            .map(|(_, color)| color)
            .collect::<Vec<_>>()
    });
    let active_line = cx.read(|cx| cx.theme().colors().editor_active_line_background);
    assert_eq!(marked, [active_line], "the line of interest is filled");
    assert!(column_drawn(cx));
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());
}

#[gpui::test]
async fn in_modal_style_moving_the_selection_updates_the_dialog_column(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;

    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "kt", cx);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let selected = selected_path(&handle, cx).expect("a row is selected");
        assert_eq!(column_header(&workspace, cx), Some(selected.clone()));
        let editor = column_editor(&workspace, cx).expect("the column shows an editor");
        let name = selected.trim_end_matches(".kt").to_lowercase();
        assert!(editor_text(&editor, cx).starts_with(&format!("{name} line 0\n")));
        seen.push(selected);
        select_next(cx);
    }
    seen.sort();
    assert_eq!(seen, ["Alpha.kt", "Beta.kt", "Gamma.kt"]);
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());
}

#[gpui::test]
async fn in_a_dialog_an_open_editor_item_previews_through_a_second_editor(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    let alpha = open(&workspace, "Alpha.kt", cx).await;
    let alpha_editor = cx
        .read(|cx| alpha.act_as::<Editor>(cx))
        .expect("an editor item");
    alpha_editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(7, 2)..Point::new(7, 2)])
        })
    });
    open(&workspace, "Beta.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    let other = cx.update(|_, cx| {
        cx.new(|cx| {
            let mut item = TestItem::new(cx);
            item.tab_descriptions = Some(vec!["Build output"]);
            item
        })
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(other.clone()), None, false, window, cx)
    });
    cx.run_until_parked();
    open_dialog_stand_in(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);

    send(
        &session,
        Preview::Highlight(PreviewTarget::Item {
            pane: pane.clone(),
            item: alpha.boxed_clone(),
        }),
        cx,
    );
    cx.run_until_parked();
    let preview = column_editor(&workspace, cx).expect("the column shows an editor");
    assert_ne!(
        preview.entity_id(),
        alpha.item_id(),
        "never the item's own view"
    );
    let same_buffer = cx.read(|cx| {
        preview.read(cx).buffer().read(cx).as_singleton()
            == alpha_editor.read(cx).buffer().read(cx).as_singleton()
    });
    assert!(same_buffer, "the second editor is over the item's buffer");
    assert_eq!(cursor_row(&preview, cx), 7, "at the item's cursor row");
    assert_eq!(column_header(&workspace, cx).as_deref(), Some("Alpha.kt"));
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());
    assert_eq!(snapshot(&workspace, cx), before);

    // An item that is not an editor shows its tab title.
    send(
        &session,
        Preview::Highlight(PreviewTarget::Item {
            pane: pane,
            item: Box::new(other),
        }),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(
        column_message(&workspace, cx).as_deref(),
        Some("Build output")
    );
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());
    assert_eq!(snapshot(&workspace, cx), before);
}

#[gpui::test]
async fn in_modal_style_escape_leaves_the_workspace_as_it_was(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let beta = open(&workspace, "Beta.kt", cx).await;
    let beta_editor = cx
        .read(|cx| beta.act_as::<Editor>(cx))
        .expect("an editor item");
    beta_editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(12, 0)..Point::new(12, 0)])
        })
    });
    cx.run_until_parked();
    let before = snapshot(&workspace, cx);

    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "kt", cx);
    select_next(cx);
    select_next(cx);
    assert!(column_editor(&workspace, cx).is_some());
    assert_eq!(snapshot(&workspace, cx), before);

    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert_eq!(dialog_size(&workspace, cx), None, "the dialog is closed");
    assert!(column(&workspace, cx).is_none());
    assert_eq!(stable_snapshot(&workspace, cx), without_stamps(before));
}

#[gpui::test]
async fn in_a_dialog_a_failed_load_shows_no_preview_in_the_column(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    open_dialog_stand_in(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = new_session(&workspace, cx);
    session.update(cx, |session, _| {
        session.set_load_buffer(Rc::new(|_, _, _| {
            Task::ready(Err(anyhow::anyhow!("the file cannot be read")))
        }));
    });

    send(
        &session,
        path_target(project_path(&workspace, "Gamma.kt", cx), Some(2), &pane),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(column_message(&workspace, cx).as_deref(), Some(NO_PREVIEW));
    assert_eq!(column_header(&workspace, cx).as_deref(), Some("Gamma.kt"));
    assert_eq!(cx.read(|cx| session.read(cx).path_editor()), None);
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());
    assert_eq!(snapshot(&workspace, cx), before);

    // No candidate empties the column.
    send(&session, Preview::NoCandidate, cx);
    cx.run_until_parked();
    assert!(column(&workspace, cx).is_none());
    assert_eq!(snapshot(&workspace, cx), before);
}

#[gpui::test]
async fn in_minibuffer_style_the_preview_uses_the_pane_slot_as_before(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    let before = stable_snapshot(&workspace, cx);

    let handle = open_goto_file(&workspace, cx);
    assert_eq!(dialog_size(&workspace, cx), None, "the strip hosts it");
    type_input(&handle, "Beta", cx);
    let editor = slot_editor(&pane, cx).expect("the pane slot shows an editor");
    assert!(editor_text(&editor, cx).starts_with("beta line 0\n"));
    assert!(column(&workspace, cx).is_none());
    assert_eq!(
        cx.read(|cx| editor
            .read(cx)
            .highlighted_rows::<LineOfInterest>(cx)
            .count()),
        0,
        "the strip's preview keeps the plain editor"
    );

    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert_eq!(slot_id(&pane, cx), None);
    assert_eq!(stable_snapshot(&workspace, cx), before);
}

#[gpui::test]
async fn below_640_px_the_column_hides_and_growing_back_shows_the_current_selection(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Modal).await;
    let cx = &mut cx;

    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "kt", cx);
    let first = selected_path(&handle, cx).expect("a row is selected");
    assert_eq!(column_header(&workspace, cx), Some(first.clone()));
    assert!(column_drawn(cx));

    resize(cx, size(px(600.), px(800.)));
    assert!(!column_drawn(cx), "the column hides in a narrow window");
    select_next(cx);
    let second = selected_path(&handle, cx).expect("a row is selected");
    assert_ne!(second, first);
    assert_eq!(panes_with_a_slot(&workspace, cx), Vec::<EntityId>::new());

    resize(cx, size(px(1280.), px(800.)));
    assert!(column_drawn(cx), "the column shows again");
    assert_eq!(column_header(&workspace, cx), Some(second.clone()));
    let editor = column_editor(&workspace, cx).expect("the column shows an editor");
    let name = second.trim_end_matches(".kt").to_lowercase();
    assert!(editor_text(&editor, cx).starts_with(&format!("{name} line 0\n")));
}

// The header of a transient editor in a pane slot (the strip host).

/// The path of the item the header of the slot shows the breadcrumbs of, which is always the
/// framed editor.
fn header_path(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<String> {
    let frame = slot_frame(pane, cx)?;
    cx.read(|cx| {
        let frame = frame.read(cx);
        let item = frame.breadcrumbs().read(cx).active_item()?;
        assert_eq!(
            item.item_id(),
            frame.editor().entity_id(),
            "the breadcrumbs follow the framed editor"
        );
        item.project_path(cx)
            .map(|path| path.path.as_unix_str().to_string())
    })
}

/// The strip's own keys, as the default keymap binds them.
fn bind_strip_keys(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let context = Some("Minibuffer > Editor");
        cx.bind_keys([
            KeyBinding::new("ctrl-g", minibuffer::Cancel, context),
            KeyBinding::new("escape", minibuffer::Cancel, context),
            KeyBinding::new("enter", minibuffer::Confirm, context),
        ]);
    });
}

fn header_drawn(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("preview-header").is_some()
}

fn badge_drawn(cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds("badge-preview").is_some()
}

fn has_badge(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> bool {
    slot_frame(pane, cx).is_some_and(|frame| cx.read(|cx| frame.read(cx).has_badge()))
}

#[gpui::test]
async fn go_to_file_shows_the_header_with_the_breadcrumb_and_the_preview_badge(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let pane = active_pane(&workspace, cx);

    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "Beta", cx);
    assert_eq!(header_path(&pane, cx).as_deref(), Some("Beta.kt"));
    let editor = slot_editor(&pane, cx).expect("the slot frames an editor");
    assert!(editor_text(&editor, cx).starts_with("beta line 0\n"));
    assert!(has_badge(&pane, cx));
    assert!(header_drawn(cx), "the header is drawn");
    assert!(badge_drawn(cx), "the preview badge is drawn");
}

#[gpui::test]
async fn moving_the_selection_updates_the_breadcrumb_and_the_badge(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);

    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "kt", cx);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let selected = selected_path(&handle, cx).expect("a row is selected");
        assert_eq!(header_path(&pane, cx), Some(selected.clone()));
        let editor = slot_editor(&pane, cx).expect("the slot frames an editor");
        let name = selected.trim_end_matches(".kt").to_lowercase();
        assert!(editor_text(&editor, cx).starts_with(&format!("{name} line 0\n")));
        assert!(has_badge(&pane, cx));
        assert!(header_drawn(cx));
        assert!(badge_drawn(cx));
        seen.push(selected);
        select_next(cx);
    }
    seen.sort();
    assert_eq!(seen, ["Alpha.kt", "Beta.kt", "Gamma.kt"]);
}

#[gpui::test]
async fn ctrl_g_and_escape_clear_the_header_and_restore_the_previous_buffer(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let beta = open(&workspace, "Beta.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    pane.update_in(cx, |pane, window, cx| {
        let breadcrumbs = cx.new(|_| Breadcrumbs::new());
        pane.toolbar()
            .update(cx, |toolbar, cx| toolbar.add_item(breadcrumbs, window, cx));
    });
    cx.run_until_parked();
    let toolbar = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            let toolbar = pane.read(cx).toolbar().read(cx);
            let shown = toolbar
                .item_of_type::<Breadcrumbs>()
                .and_then(|breadcrumbs| {
                    breadcrumbs
                        .read(cx)
                        .active_item()
                        .map(|item| item.item_id())
                });
            (toolbar.hidden(), shown)
        })
    };
    let toolbar_before = toolbar(cx);
    assert_eq!(toolbar_before.1, Some(beta.item_id()));
    bind_strip_keys(cx);
    let before = stable_snapshot(&workspace, cx);

    for key in ["ctrl-g", "escape"] {
        let handle = open_goto_file(&workspace, cx);
        type_input(&handle, "Gamma", cx);
        assert_eq!(header_path(&pane, cx).as_deref(), Some("Gamma.kt"), "{key}");
        assert!(header_drawn(cx), "{key}");
        assert!(badge_drawn(cx), "{key}");

        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert_eq!(slot_id(&pane, cx), None, "{key} clears the slot");
        assert!(!header_drawn(cx), "{key} clears the header");
        assert!(!badge_drawn(cx), "{key} clears the badge");
        assert_eq!(stable_snapshot(&workspace, cx), before, "{key}");
        assert_eq!(toolbar(cx), toolbar_before, "{key}");
        let active = cx.read(|cx| pane.read(cx).active_item().map(|item| item.item_id()));
        assert_eq!(
            active,
            Some(beta.item_id()),
            "{key} restores the previous buffer"
        );
    }
}

#[gpui::test]
async fn enter_opens_the_file_with_no_header_or_badge_left(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let pane = active_pane(&workspace, cx);

    bind_strip_keys(cx);
    let handle = open_goto_file(&workspace, cx);
    type_input(&handle, "Beta", cx);
    assert!(header_drawn(cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(slot_id(&pane, cx), None);
    assert!(!header_drawn(cx));
    assert!(!badge_drawn(cx));
    let active = cx.read(|cx| {
        pane.read(cx)
            .active_item()
            .and_then(|item| item.project_path(cx))
            .map(|path| path.path.as_unix_str().to_string())
    });
    assert_eq!(active.as_deref(), Some("Beta.kt"));
}

#[gpui::test]
async fn a_recently_closed_row_in_the_switcher_previews_with_a_header_but_no_badge(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    let alpha = open(&workspace, "Alpha.kt", cx).await;
    open(&workspace, "Beta.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    pane.update_in(cx, |pane, window, cx| {
        pane.close_item_by_id(alpha.item_id(), SaveIntent::Skip, window, cx)
    })
    .await
    .expect("alpha closes");
    cx.run_until_parked();

    let handle = cx
        .update(|window, cx| switcher::start(&workspace, window, cx))
        .expect("the switcher opens");
    cx.run_until_parked();
    type_input(&handle, "Alpha", cx);
    assert_eq!(header_path(&pane, cx).as_deref(), Some("Alpha.kt"));
    assert!(!has_badge(&pane, cx));
    assert!(header_drawn(cx), "the header is drawn");
    assert!(!badge_drawn(cx), "no preview badge");

    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert_eq!(slot_id(&pane, cx), None);
    assert!(!header_drawn(cx));
}

#[gpui::test]
async fn a_failed_load_shows_no_preview_with_no_header_and_no_badge(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        dialog_setup(cx, &kotlin_files(), MinibufferStyleContent::Minibuffer).await;
    let cx = &mut cx;
    open(&workspace, "Alpha.kt", cx).await;
    let pane = active_pane(&workspace, cx);
    picker_takes_focus(&workspace, cx);
    let before = snapshot(&workspace, cx);
    let session = cx.update(|_, cx| cx.new(|cx| PreviewSession::new(&workspace, cx).with_badge()));

    // A loaded file shows the header and badge; no candidate (an empty list) clears both.
    send(
        &session,
        path_target(project_path(&workspace, "Beta.kt", cx), Some(2), &pane),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(header_path(&pane, cx).as_deref(), Some("Beta.kt"));
    assert!(header_drawn(cx));
    assert!(badge_drawn(cx));
    send(&session, Preview::NoCandidate, cx);
    cx.run_until_parked();
    assert_eq!(slot_id(&pane, cx), None);
    assert!(!header_drawn(cx), "an empty list draws no header");
    assert!(!badge_drawn(cx));

    session.update(cx, |session, _| {
        session.set_load_buffer(Rc::new(|_, _, _| {
            Task::ready(Err(anyhow::anyhow!("the file cannot be read")))
        }));
    });

    send(
        &session,
        path_target(project_path(&workspace, "Gamma.kt", cx), Some(2), &pane),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(slot_message(&pane, cx).as_deref(), Some(NO_PREVIEW));
    assert!(slot_frame(&pane, cx).is_none());
    assert!(!header_drawn(cx), "no header");
    assert!(!badge_drawn(cx), "no badge");
    assert_eq!(snapshot(&workspace, cx).without_previews(), before);

    send(&session, Preview::Cancelled, cx);
    cx.run_until_parked();
    assert_eq!(snapshot(&workspace, cx), before);
}
