//! The small prompts built on the session machinery: a string read, a read-key (one key answers,
//! as `read-char-choice`), the yes/no question that is a read-key over `y` and `n`, and the strict
//! `yes or no` question that is a string read accepting only the words. None of them is opened
//! unless a host asks, and a host that is not routed to the minibuffer (see
//! `minibuffer.enabled_for`) gets them centered, as any other prompt.

use bongos_minibuffer_model::parse_strict;
use gpui::{
    App, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    WeakEntity, Window, prelude::*,
};
use ui::prelude::*;
use workspace::{
    DismissDecision, MinibufferHost, ModalView, PromptPlacement, Workspace, minibuffer_host,
};

use crate::session::{Outcome, Session, open};

/// The history that the strict `yes or no` question keeps its answers in.
const STRICT_HISTORY: &str = "yes-or-no";

impl Session {
    /// A string read: a session with free input and no candidates, so the list stays empty and
    /// says nothing about matches. It shares the keys and the input row of every session, so
    /// RET answers the text typed (or the [default](Session::default) when it is empty) and
    /// M-p / M-n walk the [history](Session::history).
    pub fn string(host: &'static str, prompt: impl Into<SharedString>) -> Self {
        let mut session = Session::completing_read(host, prompt).free_input(true);
        session.no_candidates = true;
        session
    }
}

/// A prompt that one key answers, as the host declares them: `y n ! q`.
pub struct ReadKey {
    host: &'static str,
    prompt: SharedString,
    keys: Vec<(char, SharedString)>,
    default: Option<char>,
    any_char: bool,
    on_answer: Option<Box<dyn FnOnce(char, &mut Window, &mut App)>>,
    on_cancel: Option<Box<dyn FnOnce(&mut Window, &mut App)>>,
    placement: PromptPlacement,
}

impl ReadKey {
    pub fn new(host: &'static str, prompt: impl Into<SharedString>) -> Self {
        Self {
            host,
            prompt: prompt.into(),
            keys: Vec::new(),
            default: None,
            any_char: false,
            on_answer: None,
            on_cancel: None,
            placement: PromptPlacement::Picker,
        }
    }

    /// Marks the prompt as a short question answered in place rather than a picker.
    pub fn inline(mut self) -> Self {
        self.placement = PromptPlacement::Inline;
        self
    }

    /// Declares a key that answers, with the label shown after it.
    pub fn key(mut self, key: char, label: impl Into<SharedString>) -> Self {
        self.keys.push((key, label.into()));
        self
    }

    /// The declared key that RET answers, and C-g too (so the prompt never needs a cancel).
    pub fn default(mut self, key: char) -> Self {
        self.default = Some(key);
        self
    }

    /// Lets any single printable character answer, with or without Shift, whether or not it is
    /// a declared key (zap-to-char's `)` or `Z`). C-g and Escape still cancel; keys with Ctrl,
    /// Alt, the platform key or Fn are ignored.
    pub fn any_char(mut self) -> Self {
        self.any_char = true;
        self
    }

    /// Runs with the key that answered.
    pub fn on_answer(
        mut self,
        handler: impl FnOnce(char, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_answer = Some(Box::new(handler));
        self
    }

    /// Runs when the prompt ends without an answer: C-g with no default, or the prompt being
    /// replaced or closed.
    pub fn on_cancel(mut self, handler: impl FnOnce(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(handler));
        self
    }
}

/// The view of a read-key: a focusable line that answers from the keys it was given.
pub struct ReadKeyView {
    host: &'static str,
    prompt: SharedString,
    keys: Vec<(char, SharedString)>,
    default: Option<char>,
    any_char: bool,
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    done: bool,
    on_answer: Option<Box<dyn FnOnce(char, &mut Window, &mut App)>>,
    on_cancel: Option<Box<dyn FnOnce(&mut Window, &mut App)>>,
    placement: PromptPlacement,
    /// Where the prompt opened, fixed for its life.
    drawn_in: Option<MinibufferHost>,
}

/// Opens `prompt` as the workspace's modal, replacing the one that is open (which ends as
/// cancelled).
pub fn read_key(
    workspace: &mut Workspace,
    prompt: ReadKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let ReadKey {
        host,
        prompt,
        keys,
        default,
        any_char,
        on_answer,
        on_cancel,
        placement,
    } = prompt;
    let weak = cx.entity().downgrade();
    let mut parts = Some((prompt, keys, on_answer, on_cancel));
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, |_, cx| {
        let (prompt, keys, on_answer, on_cancel) = parts.take().expect("built once");
        ReadKeyView {
            host,
            prompt,
            keys,
            default,
            any_char,
            focus_handle: cx.focus_handle(),
            workspace: weak,
            done: false,
            on_answer,
            on_cancel,
            placement,
            drawn_in: minibuffer_host(host, placement, cx),
        }
    });
}

/// A yes/no question answered by `y` or `n` alone. RET and C-g answer `default`.
pub fn yes_or_no(
    workspace: &mut Workspace,
    host: &'static str,
    prompt: impl Into<SharedString>,
    default: bool,
    on_answer: impl FnOnce(bool, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let prompt = ReadKey::new(host, prompt)
        .key('y', "yes")
        .key('n', "no")
        .default(if default { 'y' } else { 'n' })
        .on_answer(move |key, window, cx| on_answer(key == 'y', window, cx));
    read_key(workspace, prompt, window, cx);
}

/// The strict `yes or no` question: a string read that only the whole words `yes` and `no`
/// answer, so `y` and an empty answer leave it open. The answer is `None` when it is cancelled.
pub fn strict_yes_or_no(
    workspace: &mut Workspace,
    host: &'static str,
    prompt: impl Into<SharedString>,
    on_answer: impl FnOnce(Option<bool>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let on_answer = std::rc::Rc::new(std::cell::RefCell::new(Some(on_answer)));
    let cancelled = on_answer.clone();
    let session = Session::string(host, prompt)
        .history(STRICT_HISTORY)
        .accept(
            |input| parse_strict(input).is_some(),
            "Please answer yes or no.",
        )
        .on_confirm(move |outcome, window, cx| {
            let answer = match outcome {
                Outcome::Input(input) => parse_strict(&input),
                Outcome::Candidate(_) => None,
            };
            if let Some(on_answer) = on_answer.borrow_mut().take() {
                on_answer(answer, window, cx);
            }
        })
        .on_cancel(move |window, cx| {
            if let Some(on_answer) = cancelled.borrow_mut().take() {
                on_answer(None, window, cx);
            }
        });
    open(workspace, session, window, cx);
}

impl ReadKeyView {
    /// The prompt in front of the keys.
    pub fn prompt_text(&self) -> SharedString {
        self.prompt.clone()
    }

    /// The declared keys as the line shows them, `y n ! q`.
    #[cfg(test)]
    pub(crate) fn legend(&self) -> String {
        let keys: Vec<String> = self.keys.iter().map(|(key, _)| key.to_string()).collect();
        keys.join(" ")
    }

    /// The strip line of a yes or no question: the prompt, then ` (y or n)` muted, with no key
    /// legend. `None` when the declared keys are not exactly `y` and `n`. A prompt that already
    /// ends in `(y or n)` is not suffixed twice.
    pub(crate) fn yes_or_no_line(&self) -> Option<Vec<(String, Color)>> {
        let is_yes_or_no = !self.any_char
            && self.keys.len() == 2
            && self.keys.iter().any(|(key, _)| *key == 'y')
            && self.keys.iter().any(|(key, _)| *key == 'n');
        if !is_yes_or_no {
            return None;
        }
        const SUFFIX: &str = "(y or n)";
        let prompt = self.prompt.trim_end();
        let mut line = Vec::new();
        if prompt.ends_with(SUFFIX) {
            line.push((prompt.to_string(), Color::Default));
        } else if prompt.is_empty() {
            line.push((SUFFIX.to_string(), Color::Muted));
        } else {
            line.push((prompt.to_string(), Color::Default));
            line.push((format!(" {SUFFIX}"), Color::Muted));
        }
        Some(line)
    }

    /// Ends the prompt, once: with the key that answered, or without one. The handlers run
    /// deferred, after the prompt has closed and focus is back where it was.
    fn finish(
        &mut self,
        answer: Option<char>,
        hide: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        let on_answer = self.on_answer.take();
        let on_cancel = self.on_cancel.take();
        let workspace = self.workspace.clone();
        let this = cx.entity();
        window.defer(cx, move |window, cx| {
            if hide {
                workspace
                    .update(cx, |workspace, cx| {
                        if workspace.active_modal::<Self>(cx) == Some(this) {
                            workspace.hide_modal(window, cx);
                        }
                    })
                    .ok();
            }
            match (answer, on_answer, on_cancel) {
                (Some(key), Some(on_answer), _) => on_answer(key, window, cx),
                (None, _, Some(on_cancel)) => on_cancel(window, cx),
                _ => {}
            }
        });
    }

    /// RET and C-g answer the default when there is one; without one C-g cancels.
    fn answer_default(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.default {
            Some(key) => {
                self.finish(Some(key), true, window, cx);
                true
            }
            None => false,
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if (modifiers.control && keystroke.key == "g") || keystroke.key == "escape" {
            if !self.answer_default(window, cx) {
                self.finish(None, true, window, cx);
            }
        } else if modifiers.number_of_modifiers() == 0 && keystroke.key == "enter" {
            self.answer_default(window, cx);
        } else if !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function
        {
            // Without a typed character, the shifted key is the uppercase of the key.
            let typed = match keystroke.key_char.as_deref() {
                Some(typed) if !typed.is_empty() => typed.to_string(),
                _ if modifiers.shift => keystroke.key.to_uppercase(),
                _ => keystroke.key.clone(),
            };
            let mut chars = typed.chars();
            let key = chars.next().filter(|_| chars.next().is_none());
            let answers = key.filter(|key| {
                if self.any_char {
                    !key.is_control()
                } else {
                    self.keys.iter().any(|(declared, _)| declared == key)
                }
            });
            let Some(key) = answers else {
                // An undeclared key is not an answer, and does not reach the editor behind.
                cx.stop_propagation();
                return;
            };
            self.finish(Some(key), true, window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }
}

impl EventEmitter<DismissEvent> for ReadKeyView {}

impl Focusable for ReadKeyView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for ReadKeyView {
    fn minibuffer_name(&self) -> Option<&'static str> {
        Some(self.host)
    }

    fn prompt_placement(&self) -> PromptPlacement {
        self.placement
    }

    /// Always lets the prompt go. C-g bound to `minibuffer::Cancel` lands here, so it answers the
    /// default like the key does; with none, the prompt ends as cancelled.
    fn on_before_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        self.finish(self.default, false, window, cx);
        DismissDecision::Dismiss(true)
    }
}

impl ReadKeyView {
    /// The outline of a key's button: the focus border for the default key, the border otherwise.
    pub(crate) fn outline(&self, key: char, cx: &App) -> gpui::Hsla {
        let colors = cx.theme().colors();
        if self.default == Some(key) {
            colors.border_focused
        } else {
            colors.border
        }
    }

    /// The compact dialog body: the question in a larger size, then one button per declared key.
    fn render_dialog_body(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let colors = cx.theme().colors().clone();
        let buttons = self.keys.iter().map(|(key, label)| {
            let key = *key;
            let outline = self.outline(key, cx);
            h_flex()
                .id(SharedString::from(format!(
                    "minibuffer-read-key-button-{key}"
                )))
                .debug_selector(move || format!("minibuffer-read-key-button-{key}"))
                .gap_2()
                .px_3()
                .py_1()
                .items_center()
                .rounded(px(6.))
                .border_1()
                .border_color(outline)
                .bg(colors.surface_background)
                .cursor_pointer()
                .child(Label::new(label.clone()))
                .child(
                    Label::new(key.to_string())
                        .buffer_font(cx)
                        .color(Color::Muted),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.finish(Some(key), true, window, cx);
                    cx.stop_propagation();
                }))
        });
        v_flex()
            .id("minibuffer-read-key")
            .debug_selector(|| "minibuffer-read-key-dialog".into())
            .key_context("ReadKey")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event, window, cx| this.key_down(event, window, cx)))
            .w_full()
            .gap_3()
            .p_4()
            .child(Label::new(self.prompt.clone()).size(LabelSize::Large))
            .child(h_flex().gap_2().children(buttons))
    }
}

impl Render for ReadKeyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.drawn_in == Some(MinibufferHost::Dialog) {
            return self.render_dialog_body(cx).into_any_element();
        }
        let in_strip = self.drawn_in == Some(MinibufferHost::Strip);
        if in_strip && let Some(line) = self.yes_or_no_line() {
            return h_flex()
                .id("minibuffer-read-key")
                .key_context("ReadKey")
                .track_focus(&self.focus_handle)
                .on_key_down(
                    cx.listener(|this, event, window, cx| this.key_down(event, window, cx)),
                )
                .px(px(16.))
                .children(
                    line.into_iter()
                        .map(|(text, color)| Label::new(text).color(color)),
                )
                .into_any_element();
        }
        h_flex()
            .id("minibuffer-read-key")
            .key_context("ReadKey")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event, window, cx| this.key_down(event, window, cx)))
            .gap_2()
            .px_2()
            .when(!in_strip, |this| this.py_1().min_w(rems(24.)))
            .child(Label::new(self.prompt.clone()))
            .children(self.keys.iter().map(|(key, label)| {
                h_flex()
                    .gap_1()
                    .child(Label::new(key.to_string()).color(Color::Accent))
                    .child(Label::new(label.clone()).color(Color::Muted))
            }))
            .into_any_element()
    }
}
