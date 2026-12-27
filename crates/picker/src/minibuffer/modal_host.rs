//! The body of a picker in a centered dialog of the minibuffer. The workspace draws the frame
//! (dim layer, box, title, preview column); this draws what goes inside the box from the same
//! [`MinibufferParts`] as the strip, so rows, count, row cap, hints and highlights are one
//! implementation: the input row (prompt, input, count on the right), a divider, the list or the
//! M-o menu or "no match", a divider and the key footer with the status pushed right. A prompt
//! with nothing to list (a string prompt) is the input row alone.

use gpui::{AnyElement, Pixels, prelude::*, px};
use ui::{Label, LabelSize, prelude::*, rems_from_px};

use crate::{Picker, PickerDelegate, minibuffer::MinibufferParts};

/// The height of the input row.
const DIALOG_INPUT_HEIGHT: Pixels = px(44.);

/// The size of the count, the hints and the status, in pixels.
const DIALOG_SMALL_TEXT: f32 = 12.;

impl<D: PickerDelegate> Picker<D> {
    pub(crate) fn render_dialog_body(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = cx.theme().colors().border_variant;
        let small = LabelSize::Custom(rems_from_px(DIALOG_SMALL_TEXT));
        let hints = self.minibuffer_hint_entries(window, cx);
        let MinibufferParts {
            count,
            prompt,
            editor,
            status,
            list,
            detail,
            ..
        } = self.minibuffer_parts(window, cx);
        let status = status.or_else(|| self.delegate.minibuffer_dialog_note(cx));

        let input_row = h_flex()
            .id("minibuffer-dialog-input")
            .debug_selector(|| "minibuffer-dialog-input".into())
            .w_full()
            .h(DIALOG_INPUT_HEIGHT)
            .flex_none()
            .px_4()
            .gap(px(10.))
            .items_center()
            .child(Label::new(prompt).color(Color::Accent).single_line())
            .child(div().flex_1().min_w_0().child(editor))
            .children(count.map(|count| {
                div()
                    .debug_selector(|| "minibuffer-dialog-count".into())
                    .flex_none()
                    .child(
                        Label::new(count)
                            .buffer_font(cx)
                            .size(small)
                            .color(Color::Muted)
                            .single_line(),
                    )
            }));

        let controls = self
            .delegate
            .minibuffer_dialog_controls(window, cx)
            .map(|controls| {
                div()
                    .debug_selector(|| "minibuffer-dialog-controls".into())
                    .w_full()
                    .flex_none()
                    .border_t_1()
                    .border_color(border)
                    .child(controls)
            });

        let list = list.map(|list| {
            v_flex()
                .id("minibuffer-dialog-list")
                .debug_selector(|| "minibuffer-dialog-list".into())
                .w_full()
                .min_h_0()
                .p(px(6.))
                .border_t_1()
                .border_color(border)
                .child(list)
                .children(detail)
        });

        let footer = (!hints.is_empty() || status.is_some()).then(|| {
            h_flex()
                .debug_selector(|| "minibuffer-dialog-footer".into())
                .w_full()
                .flex_none()
                .px_4()
                .py(px(7.))
                .gap(px(14.))
                .border_t_1()
                .border_color(border)
                .children(hints.into_iter().map(|(keys, label)| {
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(
                            Label::new(keys)
                                .buffer_font(cx)
                                .size(small)
                                .color(Color::Muted)
                                .single_line(),
                        )
                        .child(
                            Label::new(label)
                                .size(small)
                                .color(Color::Placeholder)
                                .single_line(),
                        )
                }))
                .child(div().flex_1())
                .children(status.map(|status| {
                    Label::new(status)
                        .size(small)
                        .color(Color::Muted)
                        .single_line()
                }))
        });

        self.with_minibuffer_actions(v_flex(), cx)
            .w_full()
            .child(input_row)
            .children(controls)
            .children(list)
            .children(footer)
            .into_any_element()
    }
}
