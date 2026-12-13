//! The input line of the strip: `[count] [prompt] [editor] [status] [hints]`, one line tall.

use gpui::{AnyElement, App, Stateful, prelude::*};
use ui::{Label, prelude::*};

use super::{STRIP_HEIGHT, STRIP_HINT_TEXT_SIZE};

/// The padding at both ends of the input line.
const LINE_PADDING: Pixels = px(16.);
/// The gap between the items of the input line.
const LINE_GAP: Pixels = px(10.);
/// What separates one hint from the next.
const HINT_SEPARATOR: &str = " \u{b7} ";

/// The match count of the input line: the buffer font, muted, at the hint size.
pub fn strip_count(text: SharedString, cx: &App) -> Div {
    div().font_buffer(cx).child(
        Label::new(text)
            .color(Color::Muted)
            .size(LabelSize::Custom(rems_from_px(STRIP_HINT_TEXT_SIZE)))
            .single_line(),
    )
}

/// The hints of the input line as one text, each `keys label` joined with ` · `.
pub fn strip_hints_text(hints: &[SharedString]) -> SharedString {
    hints.join(HINT_SEPARATOR).into()
}

/// The input line drawn from the parts of the minibuffer. The editor takes the rest of the
/// line; the status, when there is one, and the hints sit at its right end.
pub(super) fn strip_input(
    count: Option<SharedString>,
    prompt: SharedString,
    editor: AnyElement,
    status: Option<SharedString>,
    hints: &[SharedString],
    cx: &App,
) -> Stateful<Div> {
    let count = count.map(|text| {
        strip_count(text, cx)
            .flex_none()
            .debug_selector(|| "minibuffer-count".into())
    });
    let status = status.map(|text| {
        div()
            .flex_none()
            .debug_selector(|| "minibuffer-status".into())
            .child(Label::new(text).color(Color::Muted).single_line())
    });
    let hints = (!hints.is_empty()).then(|| {
        div()
            .flex_none()
            .text_right()
            .debug_selector(|| "minibuffer-hints".into())
            .child(
                Label::new(strip_hints_text(hints))
                    .color(Color::Placeholder)
                    .size(LabelSize::Custom(rems_from_px(STRIP_HINT_TEXT_SIZE)))
                    .single_line(),
            )
    });
    h_flex()
        .id("minibuffer-input")
        .debug_selector(|| "minibuffer-input".into())
        .w_full()
        .h(STRIP_HEIGHT - px(1.))
        .px(LINE_PADDING)
        .gap(LINE_GAP)
        .items_center()
        .children(count)
        .child(
            div()
                .flex_none()
                .debug_selector(|| "minibuffer-prompt".into())
                .child(Label::new(prompt).color(Color::Accent).single_line()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .debug_selector(|| "minibuffer-editor".into())
                .child(editor),
        )
        .children(status)
        .children(hints)
}
