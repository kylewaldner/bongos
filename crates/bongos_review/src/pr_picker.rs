//! The pull request picker, a wide modal over the workspace: the list of the task's pull requests
//! on the left (a filter line, rows, a footer of key hints) and a preview of the highlighted one on
//! the right. It draws a [`PrPickerModel`]; `Enter` calls [`entry::choose`].
//!
//! [`init`] installs it as the picker host.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, SharedString, WeakEntity, Window, div, prelude::*, px,
};
use settings::Settings as _;
use theme::ActiveTheme as _;
use ui::{StyledExt as _, StyledTypography as _, h_flex, v_flex};
use workspace::{ModalView, Workspace};

use crate::actions::show_toast;
use crate::entry::{
    self, PickerHost, PickerPurpose, PrDetail, PrPickerItem, PrPickerModel, set_picker_host,
};
use crate::settings::ReviewSettings;
use crate::view::ChecksTone;

/// The width of the picker.
const WIDTH: f32 = 860.;
/// The height of the picker.
const HEIGHT: f32 = 330.;

/// The modal host places its content 80 px below the top; the picker sits about 85 px below.
const TOP_NUDGE: f32 = 5.;

/// The prompt of the filter line.
pub fn prompt(purpose: PickerPurpose) -> &'static str {
    match purpose {
        PickerPurpose::Switch => "Switch PR:",
        PickerPurpose::Start => "Start review:",
    }
}

/// `task has N PRs`, right-aligned in the footer.
pub fn task_count_label(count: usize) -> String {
    format!("task has {count} PR{}", if count == 1 { "" } else { "s" })
}

/// The picker modal.
pub struct PrPicker {
    model: PrPickerModel,
    purpose: PickerPurpose,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
}

impl ModalView for PrPicker {
    /// The picker dims the window only slightly: it is a list, not a dialog.
    fn scrim(&self) -> Option<gpui::Hsla> {
        Some(gpui::black().opacity(0.133))
    }
}

impl EventEmitter<DismissEvent> for PrPicker {}

impl Focusable for PrPicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PrPicker {
    pub fn new(
        model: PrPickerModel,
        purpose: PickerPurpose,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            model,
            purpose,
            workspace,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn model(&self) -> &PrPickerModel {
        &self.model
    }

    pub fn purpose(&self) -> PickerPurpose {
        self.purpose
    }

    /// Replaces the filter text.
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.model.set_query(query);
        cx.notify();
    }

    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.model.move_selection(delta);
        cx.notify();
    }

    /// Closes the picker and opens the selected pull request. Nothing happens with no row.
    pub fn confirm_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.model.confirm() else {
            return;
        };
        let task_id = self.model.task_id().to_string();
        let purpose = self.purpose;
        cx.emit(DismissEvent);
        self.workspace
            .update(cx, |workspace, cx| {
                if let Err(message) = entry::choose(workspace, &task_id, purpose, key, window, cx) {
                    show_toast(workspace, message, cx);
                }
            })
            .ok();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_selection(window, cx);
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_selection(-1, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.control && !modifiers.alt && !modifiers.platform {
            match keystroke.key.as_str() {
                "g" => cx.emit(DismissEvent),
                "n" => self.move_selection(1, cx),
                "p" => self.move_selection(-1, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        if modifiers.alt || modifiers.platform || modifiers.control {
            return;
        }
        match keystroke.key.as_str() {
            "escape" => cx.emit(DismissEvent),
            "enter" => self.confirm_selection(window, cx),
            "down" => self.move_selection(1, cx),
            "up" => self.move_selection(-1, cx),
            "backspace" => {
                let mut query = self.model.query().to_string();
                query.pop();
                self.set_query(&query, cx);
            }
            _ => {
                let Some(text) = keystroke
                    .key_char
                    .as_deref()
                    .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
                else {
                    return;
                };
                let query = format!("{}{text}", self.model.query());
                self.set_query(&query, cx);
            }
        }
        cx.stop_propagation();
    }
}

/// A badge: the color at 16 % over the surface behind its text, radius 9.
fn badge(text: impl Into<SharedString>, color: gpui::Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .px_1p5()
        .rounded(px(9.))
        .bg(color.opacity(0.16))
        .text_xs()
        .text_color(color)
        .child(text.into())
}

impl PrPicker {
    fn render_row(
        &self,
        index: usize,
        item: &PrPickerItem,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let selected = index == self.model.selected_index();
        let mut title = h_flex()
            .w_full()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .font_buffer(cx)
                    .text_color(colors.text_muted)
                    .child(format!("#{}", item.number)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(colors.text)
                    .child(item.title.clone()),
            );
        if let Some(marker) = item.marker() {
            title = title.child(
                div()
                    .flex_none()
                    .text_color(colors.text_placeholder)
                    .child(format!(" {marker}")),
            );
        }
        let mut right = h_flex().flex_none().gap_1p5().items_center();
        if item.draft {
            right = right.child(badge("draft", colors.text_placeholder));
        }
        if let Some(tone) = item.checks {
            let color = match tone {
                ChecksTone::Success => status.success,
                ChecksTone::Error => status.error,
                ChecksTone::Muted => colors.text_muted,
            };
            right = right.child(badge(item.checks_label.clone(), color));
        }
        if !item.age.is_empty() {
            right = right.child(
                div()
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(item.age.clone()),
            );
        }
        h_flex()
            .id(("pr-picker-row", index))
            .min_h(px(40.))
            .px_2()
            .gap_2()
            .items_center()
            .rounded(px(6.))
            .when(selected, |row| row.bg(colors.ghost_element_selected))
            .hover(|row| row.bg(colors.ghost_element_hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.model.select(index);
                this.confirm_selection(window, cx);
            }))
            .child(
                v_flex().flex_1().min_w_0().child(title).child(
                    div()
                        .font_buffer(cx)
                        .text_xs()
                        .text_color(colors.text_muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(item.head_branch.clone()),
                ),
            )
            .child(right)
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let Some(preview) = self.model.preview() else {
            return div()
                .p_3()
                .text_color(colors.text_placeholder)
                .child("No pull request")
                .into_any_element();
        };
        let item = preview.item;
        let mut body = v_flex().p_3().gap_1().child(
            div()
                .font_weight(FontWeight::BOLD)
                .text_color(colors.text)
                .child(format!("#{} {}", item.number, item.title)),
        );
        let Some(detail) = &item.detail else {
            return body
                .child(
                    div()
                        .text_sm()
                        .text_color(colors.text_muted)
                        .child("Not fetched yet"),
                )
                .into_any_element();
        };
        body = body
            .child(
                h_flex()
                    .gap_1()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child(format!(
                        "{} \u{b7} {} file{}",
                        detail.author,
                        detail.files,
                        if detail.files == 1 { "" } else { "s" }
                    ))
                    .child(
                        div()
                            .text_color(status.success)
                            .child(format!("+{}", detail.added)),
                    )
                    .child(
                        div()
                            .text_color(status.error)
                            .child(format!("-{}", detail.removed)),
                    )
                    .when(!item.age.is_empty(), |line| {
                        line.child(format!("\u{b7} {}", item.age))
                    }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child(base_line(detail)),
            );
        let mut stack = v_flex().mt_2().gap_0p5().text_sm();
        match (item.stack_position, detail.stack.is_empty()) {
            (Some((position, total)), false) => {
                stack = stack.child(
                    div()
                        .text_color(colors.text_muted)
                        .child(format!("Stack {position} of {total}")),
                );
                for (index, (number, title)) in detail.stack.iter().enumerate() {
                    let current = *number == item.number;
                    stack = stack.child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(if current {
                                colors.text
                            } else {
                                colors.text_muted
                            })
                            .when(current, |row| row.font_weight(FontWeight::BOLD))
                            .child(format!("{}. #{number} {title}", index + 1)),
                    );
                }
            }
            _ => {
                stack = stack.child(div().text_color(colors.text_muted).child("not stacked"));
            }
        }
        body.child(stack).into_any_element()
    }
}

/// `against <base> (stacked on #412)`.
fn base_line(detail: &PrDetail) -> String {
    match detail.stacked_on {
        Some(parent) => format!("against {} (stacked on #{parent})", detail.base),
        None => format!("against {}", detail.base),
    }
}

impl gpui::Render for PrPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let visible: Vec<PrPickerItem> = self.model.visible().into_iter().cloned().collect();
        let mut list = v_flex()
            .id("pr-picker-list")
            .flex_1()
            .min_h_0()
            .p_1()
            .overflow_y_scroll();
        for (index, item) in visible.iter().enumerate() {
            list = list.child(self.render_row(index, item, cx));
        }
        if visible.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_color(colors.text_placeholder)
                    .child("No matching pull request"),
            );
        }
        let input = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .text_color(colors.text_accent)
                    .child(prompt(self.purpose)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .child(
                        div()
                            .text_color(colors.text)
                            .child(self.model.query().to_string()),
                    )
                    .child(div().w(px(1.)).h(px(16.)).bg(colors.text)),
            )
            .child(
                div()
                    .font_buffer(cx)
                    .text_color(colors.text_muted)
                    .child(self.model.position_label()),
            );
        let hint = |key: &'static str, words: &'static str| {
            h_flex()
                .gap_1()
                .child(
                    div()
                        .font_buffer(cx)
                        .text_color(colors.text_muted)
                        .child(key),
                )
                .child(div().text_color(colors.text_placeholder).child(words))
        };
        let footer = h_flex()
            .px_3()
            .py_1p5()
            .gap_3()
            .text_xs()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(hint("Enter", "open"))
            .child(hint("M-o", "actions"))
            .child(hint("C-c r t", "cumulative diff"))
            .when_some(self.model.footer(), |footer, text| {
                footer.child(
                    div()
                        .text_color(colors.text_accent)
                        .child(format!("({text} on)")),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_color(colors.text_placeholder)
                    .child(task_count_label(self.model.items().len())),
            );
        let preview = self.render_preview(cx);
        h_flex()
            .key_context("ReviewPrPicker")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_key_down(cx.listener(Self::on_key))
            .mt(px(TOP_NUDGE))
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .elevation_3(cx)
            .rounded_xl()
            .overflow_hidden()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .text_color(colors.text)
            .child(
                v_flex()
                    .w(gpui::relative(0.54))
                    .h_full()
                    .child(input)
                    .child(list)
                    .child(footer),
            )
            .child(
                div()
                    .w(gpui::relative(0.46))
                    .h_full()
                    .overflow_hidden()
                    .bg(colors.panel_background)
                    .border_l_1()
                    .border_color(colors.border_variant)
                    .child(preview),
            )
    }
}

/// Shows the picker over the workspace.
pub fn show(
    model: PrPickerModel,
    purpose: PickerPurpose,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !ReviewSettings::get_global(cx).enabled {
        return;
    }
    let weak = cx.entity().downgrade();
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, move |_, cx| {
        PrPicker::new(model, purpose, weak, cx)
    });
}

/// Installs the picker as the host of `review: start` and `review: switch pr`.
pub fn init(cx: &mut App) {
    let host: PickerHost = Rc::new(show);
    set_picker_host(Some(host), cx);
}
