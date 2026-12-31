//! The submit dialog of a pull request: the modal over the Review tab, its entry points and its
//! buttons. The state it shows and edits is a [`SubmitForm`] in [`crate::submit`].

use std::sync::Arc;

use bongos_review_model::Verdict;
use gpui::{
    App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use theme::ActiveTheme as _;
use ui::{StyledExt as _, StyledTypography as _, h_flex, v_flex};
use workspace::{ModalView, Workspace};

use crate::submit::{
    RowBadge, SubmitForm, SubmitInput, UnpostedRow, summary_path, verdict_label,
};
use crate::view::ReviewView;

/// The submit dialog, a modal over the Review tab. Its state is a [`SubmitForm`].
pub struct SubmitDialog {
    form: Entity<SubmitForm>,
    _observe: Subscription,
}

impl ModalView for SubmitDialog {
    fn scrim(&self) -> Option<gpui::Hsla> {
        Some(gpui::black().opacity(DIALOG_SCRIM_OPACITY))
    }
}

/// How dark the scrim behind the submit and start dialogs is: a translucent black, so the window
/// dims in light and dark themes alike.
pub(crate) const DIALOG_SCRIM_OPACITY: f32 = 0.4;

impl EventEmitter<DismissEvent> for SubmitDialog {}

impl Focusable for SubmitDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.form.read(cx).summary_editor().focus_handle(cx)
    }
}

impl SubmitDialog {
    pub fn new(form: Entity<SubmitForm>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&form, |_, _, cx| cx.notify());
        Self {
            form,
            _observe: observe,
        }
    }

    pub fn form(&self) -> &Entity<SubmitForm> {
        &self.form
    }

    /// Runs `f` on the form once the current update is over, since a question replaces the dialog.
    fn later(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SubmitForm, &mut Window, &mut Context<SubmitForm>) + 'static,
    ) {
        let form = self.form.clone();
        window.defer(cx, move |window, cx| {
            form.update(cx, |form, cx| f(form, window, cx));
        });
    }

    fn submit(&mut self, _: &crate::review::Submit, window: &mut Window, cx: &mut Context<Self>) {
        self.later(window, cx, |form, window, cx| {
            form.submit(window, cx).detach()
        });
        cx.stop_propagation();
    }

    fn save(&mut self, _: &crate::review::SaveDraftBody, _: &mut Window, cx: &mut Context<Self>) {
        self.form
            .update(cx, |form, cx| form.save_draft(cx).detach());
        cx.stop_propagation();
    }

    fn cycle(&mut self, _: &crate::review::CycleVerdict, _: &mut Window, cx: &mut Context<Self>) {
        self.form.update(cx, |form, cx| form.cycle_verdict(cx));
        cx.stop_propagation();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

/// A dialog button as the design draws it: a `border` outline on `surface.background`; the
/// primary one has the `border.focused` outline on `ghost_element.selected`.
pub(crate) fn outline_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    cx: &gpui::App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(colors.text)
        .map(|button| {
            if primary {
                button
                    .bg(colors.ghost_element_selected)
                    .border_color(colors.border_focused)
            } else {
                let hover = colors.border_focused;
                button
                    .bg(colors.surface_background)
                    .border_color(colors.border)
                    .hover(move |button| button.border_color(hover))
            }
        })
        .child(label.into())
}

/// A small pill with `label`, in `color` over its faint fill.
fn pill(label: &'static str, color: gpui::Hsla) -> impl IntoElement {
    div()
        .px_1p5()
        .rounded_md()
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.16))
        .child(label)
}

impl gpui::Render for SubmitDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let form = self.form.read(cx);
        let verdict = form.verdict();
        let rows = form.rows(cx);
        let data = form.session().read(cx).data();
        let number = form.key().number();
        let short_head: String = form.head().chars().take(7).collect();
        let subtitle = match &data {
            Some(data) => format!(
                "review: submit · against {} · head {short_head}",
                data.pr.base_ref.as_str()
            ),
            None => "review: submit · the pull request is not loaded yet".to_string(),
        };
        let verdict_color = |verdict: Verdict| match verdict {
            Verdict::Comment => colors.text,
            Verdict::Approve => status.success,
            Verdict::RequestChanges => status.error,
        };
        let focused = form.summary_editor().focus_handle(cx).is_focused(window);

        let mut segments = h_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .overflow_hidden();
        for (index, choice) in [Verdict::Comment, Verdict::Approve, Verdict::RequestChanges]
            .into_iter()
            .enumerate()
        {
            let selected = choice == verdict;
            segments = segments.child(
                div()
                    .id(("submit-verdict", index))
                    .flex_1()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(index > 0, |part| {
                        part.border_l_1().border_color(colors.border)
                    })
                    .when(selected, |part| part.bg(colors.ghost_element_selected))
                    .hover(|part| part.bg(colors.ghost_element_hover))
                    .cursor_pointer()
                    .text_color(if selected {
                        verdict_color(choice)
                    } else {
                        colors.text_muted
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.form
                            .update(cx, |form, cx| form.set_verdict(choice, cx));
                    }))
                    .child(verdict_label(choice)),
            );
        }

        let summary = div()
            .h(px(84.))
            .p_2()
            .rounded_md()
            .bg(colors.surface_background)
            .border_1()
            .border_color(if focused {
                colors.border_focused
            } else {
                colors.border_variant
            })
            .child(form.summary_editor().clone());

        let folded: Vec<&UnpostedRow> = rows.iter().filter(|row| row.folded()).collect();
        let mut top = v_flex()
            .px_4()
            .pt_3()
            .pb_3()
            .gap_2()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(format!("Submit review on #{number}")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child("Verdict"),
            )
            .child(segments)
            .child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child("Summary (optional)"),
            )
            .child(summary);
        if !folded.is_empty() {
            let lead = if folded.len() == 1 {
                "Added to the body, because its line is no longer in the diff:"
            } else {
                "Added to the body, because their lines are no longer in the diff:"
            };
            let mut block = v_flex()
                .p_2()
                .gap_0p5()
                .rounded_md()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .text_sm()
                .text_color(colors.text_muted)
                .child(lead);
            for row in folded {
                let place = row
                    .place
                    .split(" · ")
                    .next()
                    .unwrap_or_default()
                    .to_string();
                block = block.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(div().font_buffer(cx).child(place))
                        .child(format!("“{}”", row.text)),
                );
            }
            top = top.child(block);
        }

        let mut list = v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                div().text_sm().text_color(colors.text_muted).child(format!(
                    "Unposted notes {}, post any as a thread now (each posts right away, nothing is batched)",
                    rows.iter().filter(|row| row.badge != RowBadge::Posted).count()
                )),
            );
        for row in &rows {
            let index = row.index;
            let badge_color = match row.badge {
                RowBadge::Posted => status.success,
                _ => colors.text_muted,
            };
            let mut line = h_flex()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .font_buffer(cx)
                                .text_xs()
                                .text_color(colors.text_muted)
                                .child(row.place.clone()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(row.text.clone()),
                        ),
                )
                .child(pill(row.badge.label(), badge_color));
            if row.postable() {
                line = line.child(
                    outline_button(("submit-post", index), "Post", false, cx)
                        .flex_none()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.later(window, cx, move |form, window, cx| {
                                form.post_row(index, window, cx).detach()
                            });
                        })),
                );
            }
            list = list.child(line);
        }
        if let Some(error) = form.error() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(status.error)
                    .child(error.to_string()),
            );
        } else if let Some(message) = form.message() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child(message.to_string()),
            );
        }

        let primary_color = verdict_color(verdict);
        let footer = h_flex()
            .justify_between()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                outline_button("submit-save-draft", "Save draft body", false, cx).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.form
                            .update(cx, |form, cx| form.save_draft(cx).detach());
                    }),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(colors.text_placeholder)
                            .child(div().font_buffer(cx).child("C-c C-v"))
                            .child("verdict ·")
                            .child(div().font_buffer(cx).child("C-c C-c"))
                            .child("submit ·")
                            .child(div().font_buffer(cx).child("C-g"))
                            .child("close"),
                    )
                    .child(
                        div()
                            .id("submit-review")
                            .debug_selector(|| "review-submit-primary".to_string())
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(colors.ghost_element_selected)
                            .border_1()
                            .border_color(colors.border_focused)
                            .text_color(primary_color)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.later(window, cx, |form, window, cx| {
                                    form.submit(window, cx).detach()
                                });
                            }))
                            .child(SharedString::from(verdict_label(verdict))),
                    ),
            );

        v_flex()
            .key_context("ReviewSubmitDialog")
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::cycle))
            .on_action(cx.listener(Self::cancel))
            .w(px(600.))
            .elevation_3(cx)
            .rounded_xl()
            .overflow_hidden()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .text_color(colors.text)
            .child(top)
            .child(list)
            .child(footer)
    }
}

/// Shows the dialog of `form`, in place of any other modal.
pub fn show(
    workspace: &mut Workspace,
    form: Entity<SubmitForm>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, move |_, cx| SubmitDialog::new(form, cx));
}

/// `review: submit` on the active Review tab `view`: opens the submit dialog.
pub fn open(
    workspace: &mut Workspace,
    view: &Entity<ReviewView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let input = {
        let view = view.read(cx);
        let key = view.session.read(cx).key().clone();
        SubmitInput {
            workspace: cx.weak_entity(),
            task_id: view.task_id().to_string(),
            session: view.session.clone(),
            notes: view.notes().cloned(),
            summary_path: view.task_dir.as_ref().map(|dir| summary_path(dir, &key)),
            clock: view.clock(),
            writes: Arc::new(bongos_workflow::task_link::StoreWrites),
        }
    };
    let form = cx.new(|cx| SubmitForm::new(input, window, cx));
    show(workspace, form, window, cx);
}

/// `review: save draft body`: saves the summary of the open submit dialog; nothing happens
/// without one.
pub fn save_draft_body(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    if let Some(dialog) = workspace.active_modal::<SubmitDialog>(cx) {
        let form = dialog.read(cx).form.clone();
        form.update(cx, |form, cx| form.save_draft(cx).detach());
    }
}

/// `review: cycle verdict`: picks the next verdict of the open submit dialog; nothing happens
/// without one.
pub fn cycle_verdict(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    if let Some(dialog) = workspace.active_modal::<SubmitDialog>(cx) {
        let form = dialog.read(cx).form.clone();
        form.update(cx, |form, cx| form.cycle_verdict(cx));
    }
}
