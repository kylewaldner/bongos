//! The notes of the diff as editor blocks: a note block for each local note, and the editor block
//! a note is typed in.
//!
//! [`NoteBlockData`] is what one note block shows, computed from a parsed note by a pure function
//! and tested without a window: its badge (`note, agent-checked`, `note, draft`, `note, stale` and
//! so on), where it is kept, its lines of text, the verdict of an agent that checked it and the
//! hints of the keys that act on it. [`render_note_block`] draws it in the colors of the theme.
//!
//! [`NoteInputView`] is the block a note is typed in. Its editor carries the key context
//! [`INPUT_CONTEXT`] (`ReviewInput`), so the keys that act on the diff are not read while it has
//! the focus; `C-c C-c` saves and `C-c C-k` cancels. The view only says what the person asked for
//! ([`NoteInputEvent`]); the diff surface does the write and shows an error in the view when the
//! write failed, keeping the typed text.

use std::any::Any;

use bongos_review_model::{Note, NoteStatus, effective_status};
use editor::display_map::BlockContext;
use editor::{Addon, Editor, EditorEvent};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla,
    IntoElement, KeyContext, ParentElement, Render, SharedString, Styled, Subscription, Window,
    div, px,
};
use theme::ActiveTheme as _;
use ui::{StyledTypography as _, h_flex, v_flex};

use crate::thread_blocks::{BLOCK_INDENT, BLOCK_MARGIN_RIGHT};

/// The key context of the editors the review tab is typed in.
pub const INPUT_CONTEXT: &str = "ReviewInput";

/// The most lines of a note's text a block shows; the rest is cut with an ellipsis.
pub const MAX_BODY_ROWS: usize = 8;
/// The most lines the editor of a note grows to.
pub const MAX_INPUT_ROWS: usize = 8;
/// The fewest lines the editor of a note has.
pub const MIN_INPUT_ROWS: usize = 2;
/// The longest heading a note gets from the first line of its text, in characters.
pub const HEADING_MAX_CHARS: usize = 72;

/// How a badge is colored, by the badge vocabulary of the design.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    /// A note that is local: `text.muted`.
    Check,
    /// Posted: `success`.
    Posted,
    /// Posting: `info`.
    Posting,
    /// Stale or discarded: `text.placeholder`.
    Stale,
    /// A note on the whole pull request: `info`.
    Pr,
}

fn tone_color(tone: BadgeTone, cx: &App) -> Hsla {
    match tone {
        BadgeTone::Check => cx.theme().colors().text_muted,
        BadgeTone::Posted => cx.theme().status().success,
        BadgeTone::Posting | BadgeTone::Pr => cx.theme().status().info,
        BadgeTone::Stale => cx.theme().colors().text_placeholder,
    }
}

/// What one note block shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteBlockData {
    /// The note's index in the notes file when the block was made.
    pub index: usize,
    pub status: NoteStatus,
    /// A note on the whole pull request, not on lines.
    pub pr_note: bool,
    pub author: String,
    pub body: Vec<String>,
    /// The first line of the verdict of an agent that checked this body.
    pub verdict: Option<String>,
}

impl NoteBlockData {
    pub fn from_note(index: usize, note: &Note) -> Self {
        let status = effective_status(note);
        let verdict = match status {
            NoteStatus::Checked => note
                .verdict()
                .and_then(|verdict| verdict.text.lines().next())
                .map(str::to_string),
            _ => None,
        };
        Self {
            index,
            status,
            pr_note: note.is_pr_note(),
            author: note.author().name.to_string(),
            body: note.body().lines().map(str::to_string).collect(),
            verdict,
        }
    }

    /// The badge: `note, agent-checked`, `note, draft`, `pr note, stale` and so on.
    pub fn badge(&self) -> String {
        let kind = if self.pr_note { "pr note" } else { "note" };
        let state = match self.status {
            NoteStatus::Checked => "agent-checked",
            ref other => other.name(),
        };
        format!("{kind}, {state}")
    }

    pub fn tone(&self) -> BadgeTone {
        match self.status {
            NoteStatus::Draft | NoteStatus::Checked => {
                if self.pr_note {
                    BadgeTone::Pr
                } else {
                    BadgeTone::Check
                }
            }
            NoteStatus::Posting(_) => BadgeTone::Posting,
            NoteStatus::Posted(_) => BadgeTone::Posted,
            NoteStatus::Stale | NoteStatus::Discarded => BadgeTone::Stale,
        }
    }

    /// Where the note is kept, next to the badge.
    pub fn location(&self) -> String {
        match &self.status {
            NoteStatus::Posting(_) => "posting".to_string(),
            NoteStatus::Posted(_) => "posted".to_string(),
            _ => "local, not posted".to_string(),
        }
    }

    /// The keys that act on the note now, as `(key, what it does)`; only keys that are bound.
    pub fn hints(&self) -> Vec<(&'static str, &'static str)> {
        match self.status {
            NoteStatus::Draft | NoteStatus::Checked => {
                vec![("e", "edit"), ("d", "discard"), ("s", "post as thread")]
            }
            // `e` on a stale note asks whether to re-anchor it (`r`), make it a pull request note
            // (`p`) or discard it (`d`); `d` discards it at once.
            NoteStatus::Stale => vec![("e", "re-anchor or pr note"), ("d", "discard")],
            NoteStatus::Discarded | NoteStatus::Posting(_) | NoteStatus::Posted(_) => Vec::new(),
        }
    }

    /// Whether the text is struck through.
    pub fn struck(&self) -> bool {
        self.status.is_discarded()
    }

    /// The lines of text the block shows: the body, cut at [`MAX_BODY_ROWS`] with an ellipsis.
    pub fn shown_body(&self) -> Vec<String> {
        if self.body.len() <= MAX_BODY_ROWS {
            return self.body.clone();
        }
        let mut shown: Vec<String> = self.body[..MAX_BODY_ROWS - 1].to_vec();
        shown.push("…".to_string());
        shown
    }

    /// The height of the block in lines: the header, the text, the verdict row and the hints.
    pub fn height(&self) -> u32 {
        let verdict = u32::from(self.verdict.is_some());
        let hints = u32::from(!self.hints().is_empty());
        1 + self.shown_body().len().max(1) as u32 + verdict + hints
    }
}

fn block_shell(
    cx: &BlockContext,
    border: Hsla,
    dashed: bool,
    rows: impl IntoIterator<Item = AnyElement>,
) -> AnyElement {
    let colors = cx.app.theme().colors();
    let mut inner = v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .border_1()
        .border_color(border)
        .rounded(px(6.))
        .bg(colors.elevated_surface_background);
    if dashed {
        inner = inner.border_dashed();
    }
    for row in rows {
        inner = inner.child(row);
    }
    // The same margins as a thread block, so notes and threads line up: a non-flex frame, so
    // the long lines of the note do not widen it past the editor.
    div()
        .size_full()
        .overflow_hidden()
        .pl(px(BLOCK_INDENT))
        .pr(px(BLOCK_MARGIN_RIGHT))
        .child(inner)
        .into_any_element()
}

fn badge(text: String, color: Hsla, cx: &App) -> gpui::Div {
    let _ = cx;
    div()
        .px(px(6.))
        .rounded(px(9.))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_xs()
        .child(text)
}

/// Draws one note block in the colors of the theme.
pub fn render_note_block(data: &NoteBlockData, cx: &mut BlockContext) -> AnyElement {
    let colors = cx.app.theme().colors().clone();
    let line_height = cx.line_height;
    let tone = tone_color(data.tone(), cx.app);
    let header = h_flex()
        .h(line_height)
        .flex_none()
        .px_2()
        .gap_2()
        .items_center()
        .text_color(colors.text_muted)
        .child(badge(data.badge(), tone, cx.app))
        .child(div().text_xs().child(data.location()))
        .child(div().flex_1())
        .child(div().text_xs().child(data.author.clone()));
    let mut rows = vec![header.into_any_element()];
    let body = data.shown_body();
    let text_color = if data.struck() {
        colors.text_muted
    } else {
        colors.text
    };
    for line in if body.is_empty() {
        vec![String::new()]
    } else {
        body
    } {
        let mut row = h_flex()
            .h(line_height)
            .flex_none()
            .px_2()
            .items_center()
            .overflow_hidden()
            .text_ui(cx.app)
            .text_color(text_color)
            .child(div().whitespace_nowrap().text_ellipsis().child(line));
        if data.struck() {
            row = row.line_through();
        }
        rows.push(row.into_any_element());
    }
    if let Some(verdict) = &data.verdict {
        rows.push(
            h_flex()
                .h(line_height)
                .flex_none()
                .px_2()
                .gap_1()
                .items_center()
                .overflow_hidden()
                .text_ui(cx.app)
                .text_color(colors.text_muted)
                .child(
                    div()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(colors.text)
                        .child("agent:"),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(verdict.clone()),
                )
                .into_any_element(),
        );
    }
    let hints = data.hints();
    if !hints.is_empty() {
        let mut footer = h_flex()
            .h(line_height)
            .flex_none()
            .px_2()
            .gap_3()
            .items_center()
            .text_xs()
            .text_color(colors.text_muted);
        for (key, what) in hints {
            footer = footer.child(
                h_flex()
                    .gap_1()
                    .child(div().font_buffer(cx.app).text_color(colors.text).child(key))
                    .child(what),
            );
        }
        rows.push(footer.into_any_element());
    }
    block_shell(cx, colors.border_focused, false, rows)
}

/// The key context of an editor that is typed in: `ReviewInput`.
pub struct ReviewInputAddon;

impl Addon for ReviewInputAddon {
    fn extend_key_context(&self, context: &mut KeyContext, _: &App) {
        context.add(INPUT_CONTEXT);
    }

    fn to_any(&self) -> &dyn Any {
        self
    }
}

/// What a note editor asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteInputEvent {
    /// `C-c C-c`.
    Save,
    /// `C-c C-k`.
    Cancel,
    /// The editor has another number of lines; the block must be this high.
    Resized(u32),
}

/// The editor block a note is typed in.
pub struct NoteInputView {
    editor: Entity<Editor>,
    title: SharedString,
    error: Option<SharedString>,
    saving: bool,
    rows: u32,
    /// What `C-c C-c` does, as its hint says: `save`, or `post` for a reply.
    save_label: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NoteInputEvent> for NoteInputView {}

impl Focusable for NoteInputView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

/// The height of a note editor block holding `lines` lines of text, with or without an error row.
pub fn input_height(lines: usize, has_error: bool) -> u32 {
    let editor = lines.clamp(MIN_INPUT_ROWS, MAX_INPUT_ROWS) as u32;
    // The header and the hints, one line each.
    2 + editor + u32::from(has_error)
}

impl NoteInputView {
    /// An editor holding `text`, titled `title` (what the note is on).
    pub fn new(
        title: impl Into<SharedString>,
        text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(MIN_INPUT_ROWS, MAX_INPUT_ROWS, window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor.register_addon(ReviewInputAddon);
            editor.set_text(text, window, cx);
            editor
        });
        let weak = cx.weak_entity();
        let save = editor.update(cx, |editor, _| {
            let weak = weak.clone();
            editor.register_action(move |_: &crate::review::SaveInput, _, cx| {
                weak.update(cx, |_, cx| cx.emit(NoteInputEvent::Save)).ok();
            })
        });
        let cancel = editor.update(cx, |editor, _| {
            editor.register_action(move |_: &crate::review::CancelInput, _, cx| {
                weak.update(cx, |_, cx| cx.emit(NoteInputEvent::Cancel))
                    .ok();
            })
        });
        let edited = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.resized(cx);
            }
        });
        let mut this = Self {
            editor,
            title: title.into(),
            error: None,
            saving: false,
            rows: 0,
            save_label: "save".into(),
            _subscriptions: vec![save, cancel, edited],
        };
        this.rows = this.height(cx);
        this
    }

    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    /// Names what `C-c C-c` does in the hints, in place of `save`.
    pub fn set_save_label(&mut self, label: impl Into<SharedString>) {
        self.save_label = label.into();
    }

    /// The text typed so far.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// Marks a write as running (the keys are ignored meanwhile) or finished.
    pub fn set_saving(&mut self, saving: bool, cx: &mut Context<Self>) {
        self.saving = saving;
        cx.notify();
    }

    /// Shows `error` above the hints, or clears it. The typed text is not touched.
    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.error = error.map(SharedString::from);
        self.resized(cx);
        cx.notify();
    }

    /// The height of the block in lines.
    pub fn height(&self, cx: &App) -> u32 {
        let lines = self.text(cx).split('\n').count();
        input_height(lines, self.error.is_some())
    }

    fn resized(&mut self, cx: &mut Context<Self>) {
        let rows = self.height(cx);
        if rows != self.rows {
            self.rows = rows;
            cx.emit(NoteInputEvent::Resized(rows));
        }
    }

    /// Draws the view as a block of the diff editor.
    pub fn render_block(this: &Entity<Self>, cx: &mut BlockContext) -> AnyElement {
        let view = this.clone();
        let _ = cx;
        div()
            .size_full()
            .overflow_hidden()
            .pl(px(BLOCK_INDENT))
            .pr(px(BLOCK_MARGIN_RIGHT))
            .child(view)
            .into_any_element()
    }
}

impl Render for NoteInputView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let focused = self.editor.focus_handle(cx).contains_focused(window, cx);
        let border = if focused {
            colors.border_focused
        } else {
            colors.border
        };
        let mut rows = v_flex()
            .size_full()
            .overflow_hidden()
            .border_1()
            .border_color(border)
            .rounded(px(6.))
            .bg(colors.elevated_surface_background)
            .child(
                h_flex()
                    .h(px(22.))
                    .flex_none()
                    .px_2()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .text_color(colors.text)
                    .child(self.editor.clone()),
            );
        if let Some(error) = &self.error {
            rows = rows.child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().status().error)
                    .child(error.clone()),
            );
        }
        rows.child(
            h_flex()
                .h(px(22.))
                .flex_none()
                .px_2()
                .gap_3()
                .items_center()
                .text_xs()
                .text_color(colors.text_muted)
                .child(
                    h_flex()
                        .gap_1()
                        .child("C-c C-c")
                        .child(self.save_label.clone()),
                )
                .child(h_flex().gap_1().child("C-c C-k").child("cancel")),
        )
    }
}

/// The heading of a note: the first line of its text that has words, at most
/// [`HEADING_MAX_CHARS`] characters, ending in an ellipsis when it was cut.
pub fn heading_of(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= HEADING_MAX_CHARS {
        return line.to_string();
    }
    let cut: String = line.chars().take(HEADING_MAX_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}
