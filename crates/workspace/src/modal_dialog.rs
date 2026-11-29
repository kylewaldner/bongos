//! The frame of a minibuffer dialog: the dim layer over the window, the box centered near the
//! top with its optional title, the modal view and the preview column.

use gpui::{
    AnyView, App, BoxShadow, FocusHandle, MouseButton, MouseDownEvent, Pixels, Rgba, Size, Window,
    relative, size,
};
use ui::prelude::*;

use crate::{DialogShape, DialogSize};

/// Distance from the window top to the dialog.
pub const DIALOG_TOP: Pixels = px(84.);
/// Width of a dialog with room for a preview.
pub const DIALOG_WIDTH_LARGE: Pixels = px(900.);
/// Width of a dialog with a list of candidates alone.
pub const DIALOG_WIDTH_COMPACT: Pixels = px(560.);
/// Space kept between the dialog and each side of the window.
pub const DIALOG_WINDOW_MARGIN: Pixels = px(16.);
/// Space kept between the dialog and the bottom edge of what is left for it.
pub const DIALOG_BOTTOM_MARGIN: Pixels = px(16.);
/// The smallest window in which a large dialog shows its preview column; in a smaller one the
/// dialog uses the compact width and drops the column.
pub const PREVIEW_MIN_WINDOW: Size<Pixels> = size(px(640.), px(480.));
/// The corner radius of the dialog (the row radius plus 6).
pub const DIALOG_RADIUS: Pixels = px(12.);
/// The dim layer behind a large dialog (`#00000066`).
pub const DIM_LARGE: Rgba = black(0x66);
/// The dim layer behind a compact dialog (`#00000022`).
pub const DIM_COMPACT: Rgba = black(0x22);
/// The share of the dialog's width the modal view takes while the preview column shows.
pub const LIST_SHARE: f32 = 0.56;
/// The size of the title text.
pub const TITLE_TEXT_SIZE: Pixels = px(13.);
/// The height of the status bar at the default UI density: 4 px of padding on each side
/// (`DynamicSpacing::Base04`) around its row of 22 px buttons, as measured in the running app. A
/// fixed number, so it does not follow UI density: a denser or looser bar only changes the
/// 16 px of margin the dialog keeps above it.
pub const STATUS_BAR_HEIGHT: Pixels = px(30.);

const fn black(alpha: u8) -> Rgba {
    Rgba {
        r: 0.,
        g: 0.,
        b: 0.,
        a: alpha as f32 / 255.,
    }
}

/// The dim layer behind a dialog of `size`.
pub(crate) fn dim_color(size: DialogSize) -> Rgba {
    match size {
        DialogSize::Large => DIM_LARGE,
        DialogSize::Compact => DIM_COMPACT,
    }
}

/// The shadow under a dialog (`0 18px 48px #00000080`).
pub fn dialog_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(18.), black(0x80).into()).blur_radius(px(48.))]
}

/// What a dialog offers in its preview column; see [`crate::Workspace::offer_modal_preview`].
#[derive(Clone)]
pub struct ModalPreview {
    /// The line above the preview, such as the path of the previewed file.
    pub header: SharedString,
    /// The preview itself.
    pub view: AnyView,
}

/// Where a dialog goes in a window of a given size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DialogLayout {
    /// The width of the dialog box.
    pub width: Pixels,
    /// The largest height of the dialog box.
    pub max_height: Pixels,
    /// Whether the preview column is drawn.
    pub show_preview: bool,
}

impl DialogLayout {
    /// The layout of a dialog of `size` in a window of `viewport`.
    pub fn new(size: DialogSize, viewport: Size<Pixels>) -> Self {
        let show_preview = size == DialogSize::Large
            && viewport.width >= PREVIEW_MIN_WINDOW.width
            && viewport.height >= PREVIEW_MIN_WINDOW.height;
        let width = if show_preview {
            DIALOG_WIDTH_LARGE
        } else {
            DIALOG_WIDTH_COMPACT
        };
        Self {
            width: width.min(viewport.width - DIALOG_WINDOW_MARGIN * 2.),
            max_height: (viewport.height - DIALOG_TOP - STATUS_BAR_HEIGHT - DIALOG_BOTTOM_MARGIN)
                .max(px(0.)),
            show_preview,
        }
    }
}

/// Draws a dialog: a dim layer over the whole window whose left click calls `on_dim_click`, and
/// inside it the box holding `modal` and, when it fits, the preview column. The window size is
/// read here, so a resize lays it out again at once.
pub(crate) fn render_dialog(
    shape: &DialogShape,
    modal: AnyView,
    focus_handle: &FocusHandle,
    preview: Option<&ModalPreview>,
    window: &Window,
    on_dim_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let layout = DialogLayout::new(shape.size, window.viewport_size());
    let dim = dim_color(shape.size);

    let preview_column = layout.show_preview.then(|| {
        v_flex()
            .debug_selector(|| "modal-dialog-preview".into())
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(colors.border_variant)
            .bg(colors.editor_background)
            .when_some(preview, |this, preview| {
                this.child(
                    div()
                        .px(px(14.))
                        .py_2()
                        .text_color(colors.text_muted)
                        .border_b_1()
                        .border_color(colors.border_variant)
                        .child(preview.header.clone()),
                )
                .child(div().flex_1().min_h_0().child(preview.view.clone()))
            })
    });

    div()
        .debug_selector(|| "modal-dialog-dim".into())
        .key_context("Modal")
        .absolute()
        .size_full()
        .inset_0()
        .occlude()
        .bg(dim)
        .on_mouse_down(MouseButton::Left, on_dim_click)
        .child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .items_center()
                .pt(DIALOG_TOP)
                .child(
                    v_flex()
                        .debug_selector(|| "modal-dialog".into())
                        .key_context("Minibuffer")
                        .track_focus(focus_handle)
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .w(layout.width)
                        .max_h(layout.max_height)
                        .overflow_hidden()
                        .bg(colors.elevated_surface_background)
                        .border_1()
                        .border_color(colors.border)
                        .rounded(DIALOG_RADIUS)
                        .shadow(dialog_shadow())
                        .when_some(shape.title.clone(), |this, title| {
                            this.child(
                                div()
                                    .debug_selector(|| "modal-dialog-title".into())
                                    .px_4()
                                    .pt(px(10.))
                                    .text_size(TITLE_TEXT_SIZE)
                                    .text_color(colors.text_muted)
                                    .child(title),
                            )
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_h_0()
                                .items_stretch()
                                .child(
                                    div()
                                        .debug_selector(|| "modal-dialog-body".into())
                                        .min_w_0()
                                        .min_h_0()
                                        .when(preview_column.is_some(), |this| {
                                            this.flex_none().w(relative(LIST_SHARE))
                                        })
                                        .when(preview_column.is_none(), |this| this.flex_1())
                                        .child(modal),
                                )
                                .children(preview_column),
                        ),
                ),
        )
        .into_any_element()
}
