//! The threads list of the Review tab's right column: the review threads of the pull request
//! grouped by file, narrowed by one of four filters. The grouping and the filters are pure
//! functions of the threads, tested without a window; [`ThreadsList`] holds the filter and the
//! selected row. `RET` on a row makes the tab emit `ThreadChosen`.

use std::collections::BTreeMap;

use bongos_review_model::{Thread, ThreadState};
use gpui::{ClickEvent, Context, Window, div, prelude::*, px};
use theme::ActiveTheme as _;
use ui::{Label, LabelCommon as _};
use ui::{LabelSize, StyledTypography as _, h_flex, v_flex};

use crate::view::{ReviewView, ReviewViewEvent};

/// Which threads the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadFilter {
    /// Unresolved threads that still match the current code.
    #[default]
    Open,
    /// Resolved threads.
    Resolved,
    /// Threads whose code changed under them.
    Outdated,
    /// Threads the logged-in user commented on.
    Mine,
}

impl ThreadFilter {
    pub const ALL: [ThreadFilter; 4] = [Self::Open, Self::Resolved, Self::Outdated, Self::Mine];

    pub fn word(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Outdated => "outdated",
            Self::Mine => "mine",
        }
    }

    pub fn matches(self, thread: &Thread) -> bool {
        match self {
            Self::Open => thread.state == ThreadState::Open && !thread.outdated,
            Self::Resolved => thread.state == ThreadState::Resolved,
            Self::Outdated => thread.outdated,
            Self::Mine => thread.comments.iter().any(|comment| comment.by_viewer),
        }
    }
}

/// The threads of one file, in line order.
#[derive(Debug, PartialEq, Eq)]
pub struct ThreadGroup<'a> {
    pub path: &'a str,
    pub threads: Vec<&'a Thread>,
}

/// The threads that pass `filter`, grouped by file (files in path order, threads in line order).
pub fn group_threads(threads: &[Thread], filter: ThreadFilter) -> Vec<ThreadGroup<'_>> {
    let mut by_path: BTreeMap<&str, Vec<&Thread>> = BTreeMap::new();
    for thread in threads.iter().filter(|thread| filter.matches(thread)) {
        by_path
            .entry(thread.path.as_str())
            .or_default()
            .push(thread);
    }
    by_path
        .into_iter()
        .map(|(path, mut threads)| {
            threads.sort_by_key(|thread| thread_line(thread));
            ThreadGroup { path, threads }
        })
        .collect()
}

/// The threads that pass `filter` in the order the list shows them.
pub fn visible_threads(threads: &[Thread], filter: ThreadFilter) -> Vec<&Thread> {
    group_threads(threads, filter)
        .into_iter()
        .flat_map(|group| group.threads)
        .collect()
}

/// How many threads each filter of [`ThreadFilter::ALL`] shows.
pub fn filter_counts(threads: &[Thread]) -> [usize; 4] {
    ThreadFilter::ALL.map(|filter| {
        threads
            .iter()
            .filter(|thread| filter.matches(thread))
            .count()
    })
}

/// The line a thread sits on: the current one, else the one it was made on.
pub fn thread_line(thread: &Thread) -> Option<u32> {
    thread.line.or(thread.original_line)
}

/// The status word of a thread: `outdated`, `resolved` or `open`.
pub fn thread_status(thread: &Thread) -> &'static str {
    if thread.outdated {
        "outdated"
    } else if thread.state == ThreadState::Resolved {
        "resolved"
    } else {
        "open"
    }
}

/// The first line of a thread's first comment.
pub fn thread_summary(thread: &Thread) -> String {
    thread
        .comments
        .first()
        .and_then(|comment| comment.body.lines().next())
        .unwrap_or_default()
        .to_string()
}

/// The threads part of `review: dump state`.
pub fn dump_threads(threads: &[Thread], filter: ThreadFilter) -> String {
    let counts = filter_counts(threads);
    let mut out = format!("threads filter: {}\n", filter.word());
    let summary: Vec<String> = ThreadFilter::ALL
        .iter()
        .zip(counts)
        .map(|(filter, count)| format!("{} {count}", filter.word()))
        .collect();
    out.push_str(&format!("threads counts: {}\n", summary.join(", ")));
    for group in group_threads(threads, filter) {
        out.push_str(&format!("threads file: {}\n", group.path));
        for thread in group.threads {
            let line = thread_line(thread).map(|line| line.to_string());
            out.push_str(&format!(
                "thread: {}:{} {} {}\n",
                group.path,
                line.as_deref().unwrap_or("-"),
                thread_status(thread),
                thread_summary(thread)
            ));
        }
    }
    out
}

/// The filter and the selected row of the threads list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadsList {
    pub filter: ThreadFilter,
    /// An index into [`visible_threads`].
    pub selected: usize,
}

impl ThreadsList {
    pub fn set_filter(&mut self, filter: ThreadFilter) {
        self.filter = filter;
        self.selected = 0;
    }

    pub fn select_next(&mut self, shown: usize) {
        self.selected = (self.selected + 1).min(shown.saturating_sub(1));
    }

    pub fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// Keeps the selected row inside a list of `shown` rows, after a refresh made it shorter.
    pub fn clamp(&mut self, shown: usize) {
        self.selected = self.selected.min(shown.saturating_sub(1));
    }
}

impl ReviewView {
    /// Picks a filter of the threads list.
    pub fn set_thread_filter(&mut self, filter: ThreadFilter, cx: &mut Context<Self>) {
        self.threads_list.set_filter(filter);
        cx.notify();
    }

    pub fn thread_filter(&self) -> ThreadFilter {
        self.threads_list.filter
    }

    /// The threads the list shows now, in order.
    pub fn visible_threads(&self, cx: &gpui::App) -> Vec<Thread> {
        let Some(data) = self.session.read(cx).data() else {
            return Vec::new();
        };
        visible_threads(&data.threads, self.threads_list.filter)
            .into_iter()
            .cloned()
            .collect()
    }

    /// The index of the selected row of the list.
    pub fn selected_thread(&self) -> usize {
        self.threads_list.selected
    }

    pub fn select_next_thread(&mut self, cx: &mut Context<Self>) {
        let shown = self.visible_threads(cx).len();
        self.threads_list.select_next(shown);
        cx.notify();
    }

    pub fn select_previous_thread(&mut self, cx: &mut Context<Self>) {
        self.threads_list.select_previous();
        cx.notify();
    }

    /// `RET` on the selected row: emits `ThreadChosen`.
    pub fn choose_selected_thread(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible_threads(cx);
        if let Some(thread) = visible.get(self.threads_list.selected) {
            cx.emit(ReviewViewEvent::ThreadChosen {
                id: thread.id.clone(),
                path: thread.path.clone(),
                line: thread_line(thread),
            });
        }
    }

    pub(crate) fn render_threads(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let data = self.session.read(cx).data();
        let threads: &[Thread] = data.as_ref().map_or(&[], |data| data.threads.as_slice());
        let counts = filter_counts(threads);
        let filter = self.threads_list.filter;

        let mut pills = h_flex().gap(px(6.)).flex_wrap();
        for (filter_option, count) in ThreadFilter::ALL.into_iter().zip(counts) {
            let label = match filter_option {
                ThreadFilter::Mine => filter_option.word().to_string(),
                _ => format!("{} {count}", filter_option.word()),
            };
            // A pill as the design draws it: a radius-10 `border` outline, the active one with
            // the focused border and the selected fill.
            let active = filter == filter_option;
            pills = pills.child(
                div()
                    .id(("thread-filter", filter_option as usize))
                    .px(px(9.))
                    .py(px(1.))
                    .rounded(px(10.))
                    .border_1()
                    .text_xs()
                    .cursor_pointer()
                    .map(|pill| {
                        if active {
                            pill.border_color(colors.border_focused)
                                .bg(colors.ghost_element_selected)
                                .text_color(colors.text_accent)
                        } else {
                            pill.border_color(colors.border)
                                .text_color(colors.text_muted)
                                .hover(|pill| pill.bg(colors.ghost_element_hover))
                        }
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_thread_filter(filter_option, cx);
                    }))
                    .child(label),
            );
        }

        let mut list = v_flex().gap_1();
        let mut index = 0;
        for group in group_threads(threads, filter) {
            list = list.child(
                div()
                    .pt_1()
                    .text_xs()
                    .font_buffer(cx)
                    .text_color(colors.text_muted)
                    .child(group.path.to_string()),
            );
            for thread in group.threads {
                let row_index = index;
                index += 1;
                let selected = row_index == self.threads_list.selected;
                let word = thread_status(thread);
                let word_color = match word {
                    "open" => status.warning,
                    "resolved" => status.success,
                    _ => colors.text_muted,
                };
                let author = thread
                    .comments
                    .first()
                    .map(|comment| comment.author.clone())
                    .unwrap_or_default();
                let line = thread_line(thread)
                    .map(|line| format!(":{line}"))
                    .unwrap_or_default();
                let id = thread.id.clone();
                let path = thread.path.clone();
                let on_line = thread_line(thread);
                list = list.child(
                    v_flex()
                        .id(("thread-row", row_index))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .when(selected, |row| row.bg(colors.ghost_element_selected))
                        .hover(|row| row.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.threads_list.selected = row_index;
                            window.focus(&this.threads_focus, cx);
                            cx.emit(ReviewViewEvent::ThreadChosen {
                                id: id.clone(),
                                path: path.clone(),
                                line: on_line,
                            });
                            cx.notify();
                        }))
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.text_muted)
                                        .child(format!("{line} {author}")),
                                )
                                .child(
                                    div()
                                        .px(px(5.))
                                        .rounded(px(8.))
                                        .bg(word_color.opacity(0.16))
                                        .text_color(word_color)
                                        .text_xs()
                                        .child(word),
                                ),
                        )
                        .child(
                            Label::new(thread_summary(thread))
                                .size(LabelSize::Small)
                                .color(ui::Color::Default),
                        ),
                );
            }
        }

        let shown = index;
        v_flex()
            .key_context("ReviewThreads menu")
            .track_focus(&self.threads_focus)
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| {
                this.choose_selected_thread(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| {
                this.select_next_thread(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.select_previous_thread(cx);
            }))
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().font_weight(gpui::FontWeight::BOLD).child("Threads"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child(threads.len().to_string()),
                    ),
            )
            .child(pills)
            .child(list)
            .when(shown == 0, |column| {
                column.child(
                    Label::new("No threads match")
                        .size(LabelSize::Small)
                        .color(ui::Color::Muted),
                )
            })
    }
}
