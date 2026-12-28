//! The description of the Review tab's right column: the pull request's markdown body, its
//! author, labels, reviewers and linked issues, and the stack list ("2 of 3") whose rows switch the
//! tab to another pull request of the stack. [`Description::from_data`] is a pure function of the
//! pull request's copy, tested without a window.

use bongos_review_model::{PrKey, PullRequest, StackEntry};
use gpui::{App, ClickEvent, Context, Window, div, prelude::*, px};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use theme::ActiveTheme as _;
use ui::{Label, LabelCommon as _, LabelSize, h_flex, v_flex};

use crate::view::ReviewView;

/// One row of the stack list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackRow {
    /// 1 for the bottom of the stack.
    pub position: usize,
    pub key: PrKey,
    pub title: String,
    /// The pull request shown in the tab.
    pub is_current: bool,
}

/// The fields of the description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub author: String,
    pub labels: Vec<String>,
    pub reviewers: Vec<String>,
    pub linked_issues: Vec<u64>,
    /// The stack from its bottom to its top, including the pull request itself; empty when the pull
    /// request is not stacked.
    pub stack: Vec<StackRow>,
}

impl Description {
    pub fn from_data(pr: &PullRequest, stack: &[StackEntry]) -> Self {
        Self {
            author: pr.author.clone(),
            labels: pr.labels.clone(),
            reviewers: pr.reviewers.clone(),
            linked_issues: pr.linked_issues.clone(),
            stack: stack_rows(pr, stack),
        }
    }

    /// "2 of 3", or `None` when the pull request is not stacked.
    pub fn stack_label(&self) -> Option<String> {
        let current = self.stack.iter().find(|row| row.is_current)?;
        Some(format!("{} of {}", current.position, self.stack.len()))
    }
}

/// The stack of `pr` from the bottom: the pull requests below it (each one's head is the next one's
/// base), `pr`, then the ones above it. Empty when nothing is stacked with `pr`.
pub fn stack_rows(pr: &PullRequest, stack: &[StackEntry]) -> Vec<StackRow> {
    let others: Vec<&StackEntry> = stack.iter().filter(|entry| entry.key != pr.key).collect();
    let mut below: Vec<&StackEntry> = Vec::new();
    let mut base = &pr.base_ref;
    // The stack is finite; the bound guards a cycle of branch names.
    for _ in 0..=others.len() {
        let Some(parent) = others
            .iter()
            .find(|entry| &entry.head_ref == base && !below.contains(entry))
        else {
            break;
        };
        below.push(parent);
        base = &parent.base_ref;
    }
    below.reverse();
    let mut above: Vec<&StackEntry> = Vec::new();
    let mut head = &pr.head_ref;
    for _ in 0..=others.len() {
        let Some(child) = others.iter().find(|entry| {
            &entry.base_ref == head && !above.contains(entry) && !below.contains(entry)
        }) else {
            break;
        };
        above.push(child);
        head = &child.head_ref;
    }
    if below.is_empty() && above.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<(PrKey, String, bool)> = Vec::new();
    rows.extend(
        below
            .iter()
            .map(|e| (e.key.clone(), e.title.clone(), false)),
    );
    rows.push((pr.key.clone(), pr.title.clone(), true));
    rows.extend(
        above
            .iter()
            .map(|e| (e.key.clone(), e.title.clone(), false)),
    );
    rows.into_iter()
        .enumerate()
        .map(|(index, (key, title, is_current))| StackRow {
            position: index + 1,
            key,
            title,
            is_current,
        })
        .collect()
}

/// The description part of `review: dump state`.
pub fn dump_description(description: &Description) -> String {
    let join = |items: &[String]| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    let issues: Vec<String> = description
        .linked_issues
        .iter()
        .map(|number| format!("#{number}"))
        .collect();
    let mut out = format!("description author: {}\n", description.author);
    out.push_str(&format!(
        "description labels: {}\n",
        join(&description.labels)
    ));
    out.push_str(&format!(
        "description reviewers: {}\n",
        join(&description.reviewers)
    ));
    out.push_str(&format!("description linked issues: {}\n", join(&issues)));
    match description.stack_label() {
        Some(label) => {
            out.push_str(&format!("stack: {label}\n"));
            for row in &description.stack {
                let this = if row.is_current { " (this PR)" } else { "" };
                out.push_str(&format!(
                    "stack row {}: #{} {}{this}\n",
                    row.position,
                    row.key.number(),
                    row.title
                ));
            }
        }
        None => out.push_str("stack: none\n"),
    }
    out
}

impl ReviewView {
    /// The markdown entity of the body, rebuilt when the body changed.
    pub(crate) fn sync_description_markdown(&mut self, cx: &mut Context<Self>) {
        let body = self
            .session
            .read(cx)
            .data()
            .map(|data| data.pr.body.clone());
        let Some(body) = body else {
            self.description_markdown = None;
            return;
        };
        let unchanged = self
            .description_markdown
            .as_ref()
            .is_some_and(|markdown| markdown.read(cx).source() == body.as_str());
        if !unchanged {
            self.description_markdown =
                Some(cx.new(|cx| Markdown::new(body.into(), None, None, cx)));
        }
    }

    pub(crate) fn render_description(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let colors = cx.theme().colors().clone();
        let data = self.session.read(cx).data();
        let open = self.description_open;
        let description = data
            .as_ref()
            .map(|data| Description::from_data(&data.pr, &data.stack));

        let header = h_flex()
            .id("review-description-header")
            .justify_between()
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_description(cx)))
            .child(div().font_weight(gpui::FontWeight::BOLD).child(if open {
                "\u{25be} Description"
            } else {
                "\u{25b8} Description"
            }))
            .children(
                description
                    .as_ref()
                    .and_then(|description| description.stack_label())
                    .map(|label| {
                        div()
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child(format!("{label} in stack"))
                    }),
            );
        let mut column = v_flex()
            .key_context("ReviewDescription")
            .p_3()
            .gap_2()
            .child(header);
        let (Some(description), true) = (description, open) else {
            return column;
        };

        let author = data
            .as_ref()
            .map(|data| data.pr.author.clone())
            .unwrap_or_default();
        column = column.child(
            h_flex()
                .gap_1()
                .child(div().font_weight(gpui::FontWeight::BOLD).child(author))
                .child(div().text_color(colors.text_muted).child("opened this")),
        );
        if let Some(markdown) = &self.description_markdown {
            let style = description_style(window, cx);
            column = column.child(MarkdownElement::new(markdown.clone(), style));
        }
        if !description.labels.is_empty() {
            let mut labels = h_flex().gap_1().flex_wrap();
            for label in &description.labels {
                labels = labels.child(
                    div()
                        .px(px(6.))
                        .rounded(px(9.))
                        .bg(colors.element_background)
                        .border_1()
                        .border_color(colors.border_variant)
                        .text_xs()
                        .child(label.clone()),
                );
            }
            column = column.child(labels);
        }
        let mut meta = Vec::new();
        if !description.reviewers.is_empty() {
            meta.push(format!("Reviewers: {}", description.reviewers.join(", ")));
        }
        if !description.linked_issues.is_empty() {
            let issues: Vec<String> = description
                .linked_issues
                .iter()
                .map(|number| format!("#{number}"))
                .collect();
            meta.push(format!("fixes {}", issues.join(", ")));
        }
        if !meta.is_empty() {
            column = column.child(
                Label::new(meta.join(" \u{b7} "))
                    .size(LabelSize::Small)
                    .color(ui::Color::Muted),
            );
        }
        if !description.stack.is_empty() {
            let mut stack = v_flex().gap_0p5();
            for row in &description.stack {
                let key = row.key.clone();
                let this = if row.is_current { " this PR" } else { "" };
                let text = format!("{} \u{b7} #{}{this}", row.position, row.key.number());
                let text = if row.is_current {
                    text
                } else {
                    format!("{text} {}", row.title)
                };
                stack = stack.child(
                    div()
                        .id(("stack-row", row.position))
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .when(row.is_current, |row| row.bg(colors.ghost_element_selected))
                        .hover(|row| row.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Err(error) = this.switch_pr(key.clone(), cx) {
                                log::warn!("could not switch pull request: {error}");
                            }
                        }))
                        .child(text),
                );
            }
            column = column.child(stack);
        }
        column
    }
}

/// The style of a pull request description: the editor's font sizes, as in the rest of the
/// review view.
pub(crate) fn description_style(window: &Window, cx: &App) -> MarkdownStyle {
    MarkdownStyle::themed(MarkdownFont::Editor, window, cx)
}
