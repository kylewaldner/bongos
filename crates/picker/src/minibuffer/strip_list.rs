//! The list of the strip: the candidates, the actions menu or "no match", drawn upward in a
//! deferred box above the input line, with the delegate's detail under it.

use std::{cell::Cell, rc::Rc};

use gpui::{AnyElement, Bounds, Pixels, canvas, deferred, prelude::*, uniform_list};
use ui::{ListItem, ListItemSpacing, prelude::*};

use crate::{
    ElementContainer, Picker, PickerDelegate, STRIP_LIST_PADDING, strip_list_shadow,
};

/// The box above the input line holding the list and the detail, or `None` without a list.
/// Records where it is drawn in `list_bounds`, so that a click in it does not count as outside
/// the session; clears it without a list. The box ends at the top of the status bar, which sits
/// between it and the input line of `input_height`.
pub(super) fn strip_list(
    list: Option<AnyElement>,
    detail: Option<AnyElement>,
    list_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    input_height: Pixels,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let colors = cx.theme().colors();
    // The strip's `border_t_1` is a 1 px border above its input row, which is `STRIP_HEIGHT - 1 px`
    // tall, so the strip is `input_height + 1 px` tall (`input_height` is that row's height) and
    // the status bar's bottom edge is the border's top edge.
    let bottom = input_height + px(1.) + workspace::strip_list_lift(window, cx);
    match list {
        Some(list) => Some(
            deferred(
                v_flex()
                    .id("minibuffer-list")
                    .debug_selector(|| "minibuffer-list".into())
                    .absolute()
                    .bottom(bottom)
                    .left_0()
                    .w_full()
                    .occlude()
                    .bg(colors.elevated_surface_background)
                    .border_t_1()
                    .border_color(colors.border)
                    .shadow(vec![strip_list_shadow()])
                    .p(STRIP_LIST_PADDING)
                    .child(
                        canvas(
                            move |bounds, _window, _cx| list_bounds.set(Some(bounds)),
                            |_bounds, _state, _window, _cx| {},
                        )
                        .size_full()
                        .absolute()
                        .top_0()
                        .left_0(),
                    )
                    .child(list)
                    .children(detail),
            )
            .into_any_element(),
        ),
        None => {
            list_bounds.set(None);
            None
        }
    }
}

impl<D: PickerDelegate> Picker<D> {
    /// The list area: the actions menu while it is open, else the candidates, capped at
    /// `max_rows`, else "no match".
    pub(super) fn render_minibuffer_list(
        &self,
        max_rows: usize,
        line_height: Pixels,
        row_gap: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(menu) = &self.minibuffer.menu {
            let hover_background = cx.theme().colors().ghost_element_hover;
            return Some(
                v_flex()
                    .id("minibuffer-menu")
                    .debug_selector(|| "minibuffer-menu".into())
                    .max_h(line_height * max_rows as f32)
                    .overflow_y_scroll()
                    .children(menu.iter().enumerate().map(|(ix, entry)| {
                        h_flex()
                            .id(("minibuffer-menu-entry", ix))
                            .h(line_height)
                            .px_2()
                            .gap_2()
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover_background))
                            .child(Label::new(format!("[{}]", entry.key)).color(Color::Accent))
                            .child(Label::new(entry.label.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_minibuffer_menu_entry(ix, window, cx)
                            }))
                    }))
                    .into_any_element(),
            );
        }
        if self.delegate.match_count() == 0 {
            return self.delegate.no_matches_text(window, cx).map(|_| {
                v_flex()
                    .py_1()
                    .child(
                        ListItem::new("minibuffer-no-match")
                            .inset(true)
                            .spacing(ListItemSpacing::Sparse)
                            .disabled(true)
                            .child(Label::new("no match").color(Color::Muted)),
                    )
                    .into_any_element()
            });
        }
        // Rows are as tall as the delegate draws them; until one has been measured, a row is a
        // line plus the padding of a default list item.
        let row_height = self
            .item_bounds
            .borrow()
            .values()
            .map(|bounds| bounds.size.height)
            .fold(None, |tallest: Option<Pixels>, height| {
                Some(tallest.map_or(height, |tallest| tallest.max(height)))
            })
            .unwrap_or(line_height + px(8.))
            + row_gap;
        Some(
            v_flex()
                .id("element-container")
                .relative()
                .min_h_0()
                .max_h(row_height * max_rows as f32)
                .overflow_hidden()
                .child(self.render_minibuffer_candidates(row_gap, cx))
                .into_any_element(),
        )
    }

    fn render_minibuffer_candidates(&self, row_gap: Pixels, cx: &mut Context<Self>) -> AnyElement {
        match &self.element_container {
            ElementContainer::UniformList(scroll_handle) => uniform_list(
                "candidates",
                self.delegate.match_count(),
                cx.processor(
                    move |picker, visible_range: std::ops::Range<usize>, window, cx| {
                        visible_range
                            .map(|ix| {
                                div()
                                    .pb(row_gap)
                                    .child(picker.render_element(window, cx, ix))
                            })
                            .collect()
                    },
                ),
            )
            .with_sizing_behavior(gpui::ListSizingBehavior::Infer)
            .flex_grow_1()
            .track_scroll(scroll_handle)
            .into_any_element(),
            ElementContainer::List(state) => gpui::list(
                state.clone(),
                cx.processor(|this, ix, window, cx| {
                    div()
                        .pb(row_gap)
                        .child(this.render_element(window, cx, ix))
                        .into_any_element()
                }),
            )
            .with_sizing_behavior(gpui::ListSizingBehavior::Infer)
            .flex_grow_1()
            .into_any_element(),
        }
    }
}
