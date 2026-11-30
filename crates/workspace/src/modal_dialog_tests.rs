//! Tests of the dialog frame the modal layer draws for a prompt the minibuffer hosts in a dialog.

use super::*;
use crate::{
    item::test::TestItem,
    modal_dialog::{
        DIALOG_TOP, DIALOG_WIDTH_COMPACT, DIALOG_WIDTH_LARGE, DIM_COMPACT, DIM_LARGE, LIST_SHARE,
        STATUS_BAR_HEIGHT, dim_color,
    },
    tests::init_test,
};
use fs::FakeFs;
use gpui::{
    Bounds, DismissEvent, Empty, FocusHandle, Focusable, Modifiers, Render, TestAppContext,
    VisualTestContext, WindowHandle, point, size,
};
use project::Project;

const NAME: &str = "dialog-test";

struct TestDialog {
    focus: FocusHandle,
    large: bool,
    height: Pixels,
}

impl EventEmitter<DismissEvent> for TestDialog {}

impl Focusable for TestDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TestDialog {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .w_full()
            .h(self.height)
            .child("body")
    }
}

impl ModalView for TestDialog {
    fn minibuffer_name(&self) -> Option<&'static str> {
        Some(NAME)
    }

    fn dialog_has_preview(&self) -> bool {
        self.large
    }

    fn dialog_title(&self) -> Option<SharedString> {
        self.large.then(|| "Go to file".into())
    }
}

struct Setup {
    workspace: Entity<Workspace>,
    item: Entity<TestItem>,
    cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext, viewport: Size<Pixels>) -> Setup {
    init_test(cx);
    cx.update(|cx| {
        let routing = cx.default_global::<MinibufferRouting>();
        routing.set_routes(vec![NAME.into()]);
        routing.set_style(MinibufferStyle::Modal);
    });
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let window: WindowHandle<crate::MultiWorkspace> =
        cx.add_window(|window, cx| crate::MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let item = cx.new(|cx| {
        let mut item = TestItem::new(cx);
        item.state = "cursor at 3".into();
        item
    });
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
    });
    item.update_in(&mut cx, |item, window, cx| {
        window.focus(&item.focus_handle(cx), cx);
    });
    resize(&mut cx, viewport);
    Setup {
        workspace,
        item,
        cx,
    }
}

fn resize(cx: &mut VisualTestContext, viewport: Size<Pixels>) {
    cx.simulate_resize(viewport);
    cx.run_until_parked();
}

fn open(setup: &mut Setup, large: bool, height: Pixels) {
    setup
        .workspace
        .update_in(&mut setup.cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |_, cx| TestDialog {
                focus: cx.focus_handle(),
                large,
                height,
            });
        });
    setup.cx.run_until_parked();
}

fn close(setup: &mut Setup) {
    setup
        .workspace
        .update_in(&mut setup.cx, |workspace, window, cx| {
            assert!(workspace.hide_modal(window, cx));
        });
    setup.cx.run_until_parked();
}

fn bounds(setup: &mut Setup, selector: &'static str) -> Option<Bounds<Pixels>> {
    setup.cx.debug_bounds(selector)
}

fn near(actual: Pixels, expected: f32) -> bool {
    (f32::from(actual) - expected).abs() <= 2.
}

fn is_open(setup: &mut Setup) -> bool {
    setup.workspace.read_with(&setup.cx, |workspace, cx| {
        workspace.modal_layer().read(cx).has_active_modal()
    })
}

#[gpui::test]
async fn compact_dialog_is_560_wide_centered_and_84_down(cx: &mut TestAppContext) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, false, px(100.));

    let dialog = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(dialog.size.width, DIALOG_WIDTH_COMPACT);
    assert_eq!(dialog.origin.x, px((1280. - 560.) / 2.));
    assert_eq!(dialog.origin.y, DIALOG_TOP);
    assert!(bounds(&mut setup, "modal-dialog-title").is_none());
    assert!(bounds(&mut setup, "modal-dialog-preview").is_none());
    let dim = bounds(&mut setup, "modal-dialog-dim").expect("the dim layer is drawn");
    assert_eq!(
        dim,
        Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)))
    );
}

#[gpui::test]
async fn large_dialog_is_900_wide_with_a_title_and_a_preview_column_at_44_percent(
    cx: &mut TestAppContext,
) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, true, px(250.));

    let dialog = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(dialog.size.width, DIALOG_WIDTH_LARGE);
    assert_eq!(dialog.origin.x, px((1280. - 900.) / 2.));
    assert_eq!(dialog.origin.y, DIALOG_TOP);
    let title = bounds(&mut setup, "modal-dialog-title").expect("the title is drawn");
    assert!(title.origin.y >= dialog.origin.y && title.bottom() <= dialog.bottom());
    let preview = bounds(&mut setup, "modal-dialog-preview").expect("the column is drawn");
    let body = bounds(&mut setup, "modal-dialog-body").expect("the modal view is drawn");
    assert!(
        near(preview.size.width, 900. * (1. - LIST_SHARE)),
        "preview {:?}",
        preview.size.width
    );
    assert!(near(body.size.width, 900. * LIST_SHARE));
    assert_eq!(preview.right(), dialog.right() - px(1.));
}

#[gpui::test]
async fn in_a_small_window_both_dialogs_leave_16px_each_side_and_the_large_one_drops_its_column(
    cx: &mut TestAppContext,
) {
    let mut setup = setup(cx, size(px(500.), px(400.))).await;

    open(&mut setup, false, px(100.));
    let compact = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(compact.size.width, px(500. - 32.));
    assert_eq!(compact.origin.x, px(16.));
    close(&mut setup);

    open(&mut setup, true, px(100.));
    let large = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(large.size.width, px(500. - 32.));
    assert_eq!(large.origin.x, px(16.));
    assert!(bounds(&mut setup, "modal-dialog-title").is_some());
    assert!(bounds(&mut setup, "modal-dialog-preview").is_none());
}

#[gpui::test]
async fn resizing_with_a_dialog_open_lays_it_out_again(cx: &mut TestAppContext) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, true, px(250.));
    let before = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(before.size.width, DIALOG_WIDTH_LARGE);
    assert!(bounds(&mut setup, "modal-dialog-preview").is_some());

    resize(&mut setup.cx, size(px(600.), px(800.)));
    let after = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(after.size.width, DIALOG_WIDTH_COMPACT);
    assert_eq!(after.origin.x, px(20.));
    assert!(bounds(&mut setup, "modal-dialog-preview").is_none());
    assert!(bounds(&mut setup, "modal-dialog-title").is_some());

    resize(&mut setup.cx, size(px(1280.), px(800.)));
    let back = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert_eq!(back.size.width, DIALOG_WIDTH_LARGE);
    assert!(bounds(&mut setup, "modal-dialog-preview").is_some());
}

#[gpui::test]
async fn the_dim_is_heavy_behind_a_large_dialog_and_light_behind_a_compact_one(
    cx: &mut TestAppContext,
) {
    assert_eq!(dim_color(DialogSize::Large), DIM_LARGE);
    assert_eq!(dim_color(DialogSize::Compact), DIM_COMPACT);
    for (dim, alpha) in [(DIM_LARGE, 0x66), (DIM_COMPACT, 0x22)] {
        assert_eq!((dim.r, dim.g, dim.b), (0., 0., 0.));
        assert!((dim.a - alpha as f32 / 255.).abs() < 1e-6);
    }
    assert!(DIM_LARGE.a > DIM_COMPACT.a);

    // The layer draws the dim of the dialog it hosts: the shapes it fixed when they opened.
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    for large in [true, false] {
        open(&mut setup, large, px(100.));
        let size = setup.workspace.read_with(&setup.cx, |workspace, cx| {
            workspace
                .modal_layer()
                .read(cx)
                .dialog_shape()
                .map(|s| s.size)
        });
        assert_eq!(
            size.map(dim_color),
            Some(if large { DIM_LARGE } else { DIM_COMPACT })
        );
        close(&mut setup);
    }
}

#[gpui::test]
async fn a_click_on_the_dim_closes_with_no_choice_and_focus_returns_with_the_cursor_unchanged(
    cx: &mut TestAppContext,
) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, true, px(250.));
    assert!(is_open(&mut setup));
    let in_dialog = setup.workspace.read_with(&setup.cx, |workspace, cx| {
        workspace.modal_layer().read(cx).modal_origin().is_some()
    });
    assert!(in_dialog, "a dialog records where focus was");

    // A click inside the dialog keeps it open.
    setup
        .cx
        .simulate_click(point(px(640.), px(150.)), Modifiers::none());
    assert!(is_open(&mut setup));

    setup
        .cx
        .simulate_click(point(px(10.), px(10.)), Modifiers::none());
    assert!(!is_open(&mut setup));
    let item = setup.item.clone();
    let focused = setup
        .cx
        .update(|window, cx| item.focus_handle(cx).is_focused(window));
    assert!(focused, "focus is back in the editor");
    item.read_with(&setup.cx, |item, _| {
        assert_eq!(item.state, "cursor at 3");
        assert_eq!(item.save_count, 0);
    });
}

#[gpui::test]
async fn a_tall_dialog_stops_above_the_status_bar(cx: &mut TestAppContext) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, false, px(5000.));

    let dialog = bounds(&mut setup, "modal-dialog").expect("the dialog is drawn");
    assert!(
        dialog.bottom() <= px(800.) - STATUS_BAR_HEIGHT,
        "bottom {:?}",
        dialog.bottom()
    );
    assert_eq!(
        dialog.size.height,
        px(800.) - DIALOG_TOP - STATUS_BAR_HEIGHT - px(16.)
    );
}

#[gpui::test]
async fn a_preview_is_refused_for_a_compact_dialog_and_kept_by_a_large_one(
    cx: &mut TestAppContext,
) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    let preview = |setup: &mut Setup| ModalPreview {
        header: "a/b.rs".into(),
        view: setup.cx.new(|_| Empty).into(),
    };
    let offer = |setup: &mut Setup, preview: Option<ModalPreview>| {
        setup.workspace.update(&mut setup.cx, |workspace, cx| {
            workspace.offer_modal_preview(preview, cx)
        })
    };

    let offered = preview(&mut setup);
    assert!(!offer(&mut setup, Some(offered)), "no modal is open");

    open(&mut setup, false, px(100.));
    let offered = preview(&mut setup);
    assert!(!offer(&mut setup, Some(offered)));
    assert!(bounds(&mut setup, "modal-dialog-preview").is_none());
    close(&mut setup);

    open(&mut setup, true, px(250.));
    let offered = preview(&mut setup);
    assert!(offer(&mut setup, Some(offered)));
    assert!(bounds(&mut setup, "modal-dialog-preview").is_some());
    assert!(offer(&mut setup, None));
}

#[gpui::test]
async fn a_dialog_stays_open_when_focus_leaves_it_and_focus_comes_back(cx: &mut TestAppContext) {
    let mut setup = setup(cx, size(px(1280.), px(800.))).await;
    open(&mut setup, true, px(250.));
    let in_modal = |setup: &mut Setup| {
        let workspace = setup.workspace.clone();
        setup
            .cx
            .update(|window, cx| workspace.read(cx).focus_in_modal(window, cx))
    };
    assert!(in_modal(&mut setup));

    let item = setup.item.clone();
    item.update_in(&mut setup.cx, |item, window, cx| {
        window.focus(&item.focus_handle(cx), cx);
    });
    setup.cx.run_until_parked();
    assert!(is_open(&mut setup), "losing focus does not close a dialog");
    assert!(!in_modal(&mut setup));

    setup
        .workspace
        .update_in(&mut setup.cx, |workspace, window, cx| {
            let layer = workspace.modal_layer().clone();
            assert!(layer.update(cx, |layer, cx| layer.focus_minibuffer_modal(window, cx)));
        });
    setup.cx.run_until_parked();
    assert!(in_modal(&mut setup));
}
