//! The input line of the strip: `[count] [prompt] [editor]`, one line tall.

use gpui::{AnyElement, Pixels, Stateful, prelude::*};
use ui::{Label, prelude::*};

/// The input line drawn from the count, prompt and editor of the minibuffer parts. The editor
/// comes last and takes the rest of the line.
pub(super) fn strip_input(
    count: Option<SharedString>,
    prompt: SharedString,
    editor: AnyElement,
    line_height: Pixels,
) -> Stateful<Div> {
    let count = count.map(|text| Label::new(text).color(Color::Muted));
    h_flex()
        .id("minibuffer-input")
        .debug_selector(|| "minibuffer-input".into())
        .w_full()
        .h(line_height)
        .px_2()
        .gap_2()
        .items_center()
        .children(count)
        .child(
            Label::new(prompt)
                .color(Color::Accent)
                .single_line()
                .into_any_element(),
        )
        .child(div().flex_1().min_w_0().child(editor))
}
