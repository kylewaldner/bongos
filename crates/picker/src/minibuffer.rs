//! The minibuffer presentation of a picker: no container of its own, a one-line input row
//! (`[count] [prompt] [editor]`) and a candidate list drawn upward above that row. The same
//! parts also fill the body of a centered dialog (`modal_host`).

mod modal_host;
mod strip_input;
mod strip_list;

use std::{cell::Cell, rc::Rc};

use bongos_minibuffer_model::{common_prefix, count_text, hint_keys};
use gpui::{
    Action, AnyElement, Bounds, BoxShadow, Div, FocusHandle, Focusable as _, KeyDownEvent,
    MouseDownEvent, Pixels, point, prelude::*,
};
use ui::prelude::*;
use workspace::{MinibufferHost, MinibufferMessageKind, MinibufferRouting, PromptPlacement};
use zed_actions::minibuffer;

use crate::{Direction, Picker, PickerDelegate, footer::PickerAction, head::Head};
use strip_input::strip_input;
pub use strip_input::{strip_count, strip_hints_text};
use strip_list::strip_list;

/// The height of the strip's input line.
pub const STRIP_HEIGHT: Pixels = px(34.);
/// The padding inside the strip's list box.
pub const STRIP_LIST_PADDING: Pixels = px(6.);
/// The gap between two rows of the strip's list.
pub const STRIP_ROW_GAP: Pixels = px(1.);
/// The text size of the strip's key hints.
pub const STRIP_HINT_TEXT_SIZE: Pixels = px(12.);

/// The shadow the strip's list box casts upward over the editor.
pub fn strip_list_shadow() -> BoxShadow {
    BoxShadow {
        color: gpui::hsla(0., 0., 0., 0x40 as f32 / 255.),
        offset: point(px(0.), px(-8.)),
        blur_radius: px(24.),
        spread_radius: px(0.),
        inset: false,
    }
}

/// What the echo area says when M-o finds nothing to list.
const NO_ACTIONS: &str = "no actions";

/// Rows shown at once when the routing global is absent (it is installed by the minibuffer).
const DEFAULT_MAX_ROWS: usize = 15;

/// One line of the actions menu.
pub(crate) struct MenuEntry {
    pub(crate) key: char,
    label: SharedString,
    action: Box<dyn Action>,
}

/// What the minibuffer shows, split from where it is drawn: the strip draws it today, and any
/// other host takes the same parts.
pub struct MinibufferParts {
    /// The position over the matches ("3/10"), when the count is shown.
    pub count: Option<SharedString>,
    /// The text before the input.
    pub prompt: SharedString,
    /// The input editor.
    pub editor: AnyElement,
    /// The delegate's `minibuffer_status`; the host draws it, the parts only carry it.
    pub status: Option<SharedString>,
    /// Each hint as `keys label`, already formatted; hints whose action is unbound are absent.
    pub hints: Vec<SharedString>,
    /// The rows, the M-o menu or "no match", undecorated.
    pub list: Option<AnyElement>,
    /// The delegate's `render_detail`; `None` while the menu shows.
    pub detail: Option<AnyElement>,
}

/// The keys of the highest-precedence binding of `action` in `focus`, in Emacs notation
/// (`C-c w d a`, `M-g g`), or `None` when it is bound to none.
pub fn emacs_binding_text(
    action: &dyn Action,
    focus: &FocusHandle,
    window: &Window,
) -> Option<SharedString> {
    binding_text(action, focus, window)
}

/// A row's binding in Emacs notation (`C-x r k`, `C-x SPC`): the keys of the highest-precedence
/// binding of `action` in the context of `focus_handle`, found as the minibuffer's hints find
/// theirs, or `None` when it is bound to none.
pub fn binding_text(
    action: &dyn Action,
    focus_handle: &FocusHandle,
    window: &Window,
) -> Option<SharedString> {
    let keys = binding_keys(action, focus_handle, window)?;
    Some(bongos_minibuffer_model::emacs_notation(&keys).into())
}

/// The keys of the highest-precedence binding of `action` in the context of `focus`, falling
/// back to the window's own context, or `None` when it is bound to none.
fn binding_keys(
    action: &dyn Action,
    focus: &FocusHandle,
    window: &Window,
) -> Option<Vec<bongos_minibuffer_model::Keystroke>> {
    let binding = window
        .highest_precedence_binding_for_action_in(action, focus)
        .or_else(|| window.highest_precedence_binding_for_action(action))?;
    Some(
        binding
            .keystrokes()
            .iter()
            .map(|keystroke| model_keystroke(keystroke.inner()))
            .collect(),
    )
}

/// A key sequence in Emacs notation.
pub fn emacs_keys_text(keystrokes: &[gpui::Keystroke]) -> SharedString {
    let keys: Vec<_> = keystrokes.iter().map(model_keystroke).collect();
    bongos_minibuffer_model::emacs_notation(&keys).into()
}

/// Converts a gpui keystroke to the model's.
pub fn model_keystroke(keystroke: &gpui::Keystroke) -> bongos_minibuffer_model::Keystroke {
    bongos_minibuffer_model::Keystroke {
        key: keystroke.key.clone(),
        control: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift: keystroke.modifiers.shift,
        platform: keystroke.modifiers.platform,
    }
}

/// The state that only the minibuffer presentation uses.
#[derive(Default)]
pub(crate) struct MinibufferState {
    /// The actions menu, drawn in the list area while it is open.
    pub(crate) menu: Option<Vec<MenuEntry>>,
    /// Where the list was drawn, so that a click in it does not count as outside the session.
    list_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Gives each entry a one-key label: its own key when it has one, else the first letter or digit
/// of its label that no earlier entry took, else the first digit left over.
pub(crate) fn assign_keys(entries: &[(SharedString, Option<char>)]) -> Vec<char> {
    let mut taken: Vec<char> = entries
        .iter()
        .filter_map(|(_, key)| key.map(|key| key.to_ascii_lowercase()))
        .collect();
    entries
        .iter()
        .map(|(label, key)| {
            if let Some(key) = key {
                return key.to_ascii_lowercase();
            }
            let key = label
                .chars()
                .map(|c| c.to_ascii_lowercase())
                .filter(|c| c.is_ascii_alphanumeric())
                .chain('0'..='9')
                .find(|c| !taken.contains(c))
                .unwrap_or('?');
            taken.push(key);
            key
        })
        .collect()
}

impl<D: PickerDelegate> Picker<D> {
    /// Presents the picker in the minibuffer strip when `name` (the name the prompt is routed
    /// by, see `workspace::ModalView::minibuffer_name`) is listed in `minibuffer.enabled_for`.
    /// Otherwise the picker is left as it is, a modal. In the minibuffer the picker draws no
    /// container, ignores its persisted shape, preview, footer and resizing, puts the editor
    /// last and shows at most `minibuffer.max_rows` rows.
    pub fn minibuffer(self, name: &str, cx: &App) -> Self {
        self.minibuffer_hosted(name, PromptPlacement::Picker, cx)
    }

    /// [`Self::minibuffer`] for a prompt of the given placement: the picker goes where
    /// `workspace::minibuffer_host` puts it, the strip or a centered dialog, and is left as it is
    /// when the prompt is not routed.
    pub fn minibuffer_hosted(self, name: &str, placement: PromptPlacement, cx: &App) -> Self {
        self.minibuffer_hosted_styled(name, placement, None, cx)
    }

    /// [`Self::minibuffer_hosted`] with `style` in place of the `minibuffer.style` setting when it
    /// is `Some`.
    pub fn minibuffer_hosted_styled(
        mut self,
        name: &str,
        placement: PromptPlacement,
        style: Option<workspace::MinibufferStyle>,
        cx: &App,
    ) -> Self {
        match workspace::minibuffer_host_styled(name, placement, style, cx) {
            Some(MinibufferHost::Strip) => self.presentation = crate::Presentation::Minibuffer,
            Some(MinibufferHost::Dialog) => {
                let resizable = match self.presentation {
                    crate::Presentation::Modal { resizable } => resizable,
                    _ => false,
                };
                self.presentation = crate::Presentation::Dialog { resizable };
            }
            None => {}
        }
        self
    }

    /// Whether the picker is drawn in a centered dialog of the minibuffer.
    pub fn is_dialog(&self) -> bool {
        matches!(self.presentation, crate::Presentation::Dialog { .. })
    }

    pub(crate) fn is_minibuffer(&self) -> bool {
        matches!(self.presentation, crate::Presentation::Minibuffer)
    }

    /// The row limit and whether to show the count, as set by the minibuffer settings.
    fn minibuffer_display(cx: &App) -> (usize, bool) {
        cx.try_global::<MinibufferRouting>()
            .map(|routing| (routing.max_rows().max(1), routing.show_count()))
            .unwrap_or((DEFAULT_MAX_ROWS, true))
    }

    /// The text before the prompt: the position of the selection over the number of matches
    /// (`3/417`), or `None` when `minibuffer.show_count` is off.
    pub(crate) fn minibuffer_count(&self, cx: &App) -> Option<String> {
        if !self.delegate.minibuffer_shows_count() {
            return None;
        }
        let (_, show_count) = Self::minibuffer_display(cx);
        let matches = self.delegate.match_count();
        let position = if matches == 0 {
            0
        } else {
            self.delegate.selected_index() + 1
        };
        show_count.then(|| count_text(position, matches))
    }

    /// Closes the actions menu; true when it was open.
    pub(crate) fn close_minibuffer_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.minibuffer.menu.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    fn history(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let query = self.query(cx);
        match self.delegate.select_history(direction, &query, window, cx) {
            Some(query) => {
                self.set_query(&query, window, cx);
                true
            }
            None => false,
        }
    }

    pub(crate) fn minibuffer_select_next(
        &mut self,
        _: &minibuffer::SelectNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.delegate.match_count();
        if (count == 0 || self.delegate.selected_index() + 1 >= count)
            && self.history(Direction::Down, window, cx)
        {
            return;
        }
        if count > 0 {
            let index = self.delegate.selected_index();
            let ix = if index + 1 >= count { 0 } else { index + 1 };
            self.set_selected_index(ix, Some(Direction::Down), true, window, cx);
            cx.notify();
        }
    }

    pub(crate) fn minibuffer_select_prev(
        &mut self,
        _: &minibuffer::SelectPrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.delegate.match_count();
        if (count == 0 || self.delegate.selected_index() == 0)
            && self.history(Direction::Up, window, cx)
        {
            return;
        }
        if count > 0 {
            let index = self.delegate.selected_index();
            let ix = if index == 0 { count - 1 } else { index - 1 };
            self.set_selected_index(ix, Some(Direction::Up), true, window, cx);
            cx.notify();
        }
    }

    fn minibuffer_page(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.delegate.match_count();
        if count == 0 {
            return;
        }
        let (max_rows, _) = Self::minibuffer_display(cx);
        let index = self.delegate.selected_index();
        let (ix, direction) = if down {
            ((index + max_rows).min(count - 1), Direction::Down)
        } else {
            (index.saturating_sub(max_rows), Direction::Up)
        };
        self.set_selected_index(ix, Some(direction), true, window, cx);
        cx.notify();
    }

    pub(crate) fn minibuffer_page_down(
        &mut self,
        _: &minibuffer::PageDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.minibuffer_page(true, window, cx);
    }

    pub(crate) fn minibuffer_page_up(
        &mut self,
        _: &minibuffer::PageUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.minibuffer_page(false, window, cx);
    }

    /// RET: the selected candidate, or the candidate's `descend` text as the new input.
    pub(crate) fn minibuffer_confirm(
        &mut self,
        _: &minibuffer::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm(&menu::Confirm, window, cx);
    }

    /// C-j: the input as typed.
    pub(crate) fn minibuffer_confirm_input(
        &mut self,
        _: &minibuffer::ConfirmInput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delegate.confirm_input(false, window, cx);
    }

    /// TAB: extends the input to the common prefix of the matches, then selects the first row.
    /// A delegate that gives no `match_text` gets `confirm_completion` instead.
    pub(crate) fn minibuffer_complete_common_prefix(
        &mut self,
        _: &minibuffer::CompleteCommonPrefix,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.delegate.match_count();
        let texts: Option<Vec<String>> =
            (0..count).map(|ix| self.delegate.match_text(ix)).collect();
        let Some(texts) = texts.filter(|texts| !texts.is_empty()) else {
            self.confirm_completion(&crate::ConfirmCompletion, window, cx);
            return;
        };
        let query = self.query(cx);
        let prefix = common_prefix(texts.iter().map(String::as_str));
        if prefix.chars().count() > query.chars().count() {
            self.set_query(prefix, window, cx);
        }
        self.set_selected_index(0, Some(Direction::Down), true, window, cx);
        cx.notify();
    }

    pub(crate) fn minibuffer_history_prev(
        &mut self,
        _: &minibuffer::HistoryPrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history(Direction::Up, window, cx);
    }

    pub(crate) fn minibuffer_history_next(
        &mut self,
        _: &minibuffer::HistoryNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.history(Direction::Down, window, cx);
    }

    /// M-o: lists the delegate's actions in the list area, each under a key. With none, says so
    /// in the echo area.
    pub(crate) fn minibuffer_actions(
        &mut self,
        _: &minibuffer::Actions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_minibuffer_menu(cx) {
            return;
        }
        let actions: Vec<_> = self
            .delegate
            .actions_menu(window, cx)
            .into_iter()
            .filter_map(|action| match action {
                PickerAction::Entry {
                    label, action, key, ..
                } => Some((label, key, action)),
                PickerAction::Header(_) | PickerAction::Separator => None,
            })
            .collect();
        if actions.is_empty() {
            MinibufferRouting::message(window, cx, NO_ACTIONS, MinibufferMessageKind::Message);
            return;
        }
        let wanted: Vec<_> = actions
            .iter()
            .map(|(label, key, _)| (label.clone(), *key))
            .collect();
        let keys = assign_keys(&wanted);
        self.minibuffer.menu = Some(
            actions
                .into_iter()
                .zip(keys)
                .map(|((label, _, action), key)| MenuEntry { key, label, action })
                .collect(),
        );
        cx.notify();
    }

    /// `minibuffer::Cancel` closes an open actions menu; otherwise it goes on to the handler
    /// that ends the session.
    pub(crate) fn minibuffer_cancel(
        &mut self,
        _: &minibuffer::Cancel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.close_minibuffer_menu(cx) {
            cx.propagate();
        }
    }

    fn run_minibuffer_menu_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .minibuffer
            .menu
            .take()
            .and_then(|menu| menu.into_iter().nth(ix))
        else {
            return;
        };
        self.focus(window, cx);
        window.dispatch_action(entry.action, cx);
        cx.notify();
    }

    /// While the menu is open a plain key picks its entry; other plain keys are swallowed so
    /// they do not edit the input. Chords (C-g) go on to their actions.
    fn minibuffer_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &self.minibuffer.menu else {
            return;
        };
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let mut chars = keystroke.key.chars();
        let (Some(key), None) = (chars.next(), chars.next()) else {
            return;
        };
        cx.stop_propagation();
        let key = key.to_ascii_lowercase();
        if let Some(ix) = menu.iter().position(|entry| entry.key == key) {
            self.run_minibuffer_menu_entry(ix, window, cx);
        }
    }

    /// What the minibuffer shows, as data that does not know where it is drawn.
    pub fn minibuffer_parts(&self, window: &mut Window, cx: &mut Context<Self>) -> MinibufferParts {
        self.minibuffer_parts_with_row_gap(px(0.), window, cx)
    }

    /// [`Self::minibuffer_parts`] with `row_gap` under every candidate row (the strip's look).
    fn minibuffer_parts_with_row_gap(
        &self,
        row_gap: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MinibufferParts {
        let (max_rows, _) = Self::minibuffer_display(cx);
        let line_height = window.line_height();
        let count = self.minibuffer_count(cx).map(SharedString::from);
        let prompt = self.delegate.prompt_label(cx).unwrap_or_else(|| {
            self.delegate
                .placeholder_text(window, cx)
                .to_string()
                .into()
        });
        let editor = match &self.head {
            Head::Editor(editor) => editor.render(window, cx),
            Head::Empty(head) => div().child(head.clone()).into_any_element(),
        };
        let list = self.render_minibuffer_list(max_rows, line_height, row_gap, window, cx);
        let detail = match self.minibuffer.menu {
            Some(_) => None,
            None => self.delegate.render_detail(window, cx),
        };
        MinibufferParts {
            count,
            prompt,
            editor,
            status: self.delegate.minibuffer_status(cx),
            hints: self.minibuffer_hint_texts(window, cx),
            list,
            detail,
        }
    }

    /// The count and the hints of [`Self::minibuffer_parts`], without building its elements
    /// (built outside a draw, they would live until the thread ends).
    #[cfg(any(test, feature = "test-support"))]
    pub fn minibuffer_count_and_hints(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Option<SharedString>, Vec<SharedString>) {
        (
            self.minibuffer_count(cx).map(SharedString::from),
            self.minibuffer_hint_texts(window, cx),
        )
    }

    /// Each hint of the delegate as `keys label`, with the keys of the highest-precedence
    /// binding of its action in the editor's focus context; a hint whose action is unbound is
    /// dropped.
    fn minibuffer_hint_texts(&self, window: &Window, cx: &App) -> Vec<SharedString> {
        self.minibuffer_hint_entries(window, cx)
            .into_iter()
            .map(|(keys, label)| SharedString::from(format!("{keys} {label}")))
            .collect()
    }

    /// The hints of [`Self::minibuffer_hint_texts`] as their keys and label apart, for a host
    /// that draws the two in different styles.
    pub(crate) fn minibuffer_hint_entries(
        &self,
        window: &Window,
        cx: &App,
    ) -> Vec<(SharedString, SharedString)> {
        let hints = self.delegate.minibuffer_hints(cx);
        if hints.is_empty() {
            return Vec::new();
        }
        let focus = match &self.head {
            Head::Editor(editor) => editor.focus_handle(cx),
            Head::Empty(head) => head.focus_handle(cx),
        };
        hints
            .into_iter()
            .filter_map(|hint| {
                let keys = binding_keys(hint.action.as_ref(), &focus, window)?;
                Some((SharedString::from(hint_keys(&keys)), hint.label))
            })
            .collect()
    }

    /// Registers every action the minibuffer answers on `element`, with the `Picker` key
    /// context. The strip and the dialog both draw through this one list, so the keys of the two
    /// hosts cannot drift apart.
    pub(crate) fn with_minibuffer_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .key_context("Picker")
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::editor_move_down))
            .on_action(cx.listener(Self::editor_move_up))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::secondary_confirm))
            .on_action(cx.listener(Self::confirm_completion))
            .on_action(cx.listener(Self::confirm_input))
            .on_action(cx.listener(Self::minibuffer_select_next))
            .on_action(cx.listener(Self::minibuffer_select_prev))
            .on_action(cx.listener(Self::minibuffer_page_down))
            .on_action(cx.listener(Self::minibuffer_page_up))
            .on_action(cx.listener(Self::minibuffer_confirm))
            .on_action(cx.listener(Self::minibuffer_confirm_input))
            .on_action(cx.listener(Self::minibuffer_complete_common_prefix))
            .on_action(cx.listener(Self::minibuffer_history_prev))
            .on_action(cx.listener(Self::minibuffer_history_next))
            .on_action(cx.listener(Self::minibuffer_actions))
            .on_action(cx.listener(Self::minibuffer_cancel))
            .when(self.minibuffer.menu.is_some(), |this| {
                this.capture_key_down(cx.listener(Self::minibuffer_key_down))
            })
    }

    /// The strip: the input line, with the list box drawn above it while there is a list.
    pub(crate) fn render_minibuffer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MinibufferParts {
            count,
            prompt,
            editor,
            status,
            hints,
            list,
            detail,
        } = self.minibuffer_parts_with_row_gap(crate::STRIP_ROW_GAP, window, cx);
        // The input line comes after the list: the list is a deferred box above this line, so
        // the line is the last in-flow child.
        let input_line = strip_input(count, prompt, editor, status, &hints, cx);
        // The strip is `STRIP_HEIGHT` tall with its 1 px border, so the input row is one less.
        let list_box = strip_list(
            list,
            detail,
            self.minibuffer.list_bounds.clone(),
            crate::STRIP_HEIGHT - px(1.),
            window,
            cx,
        );

        let list_bounds = self.minibuffer.list_bounds.clone();
        self.with_minibuffer_actions(v_flex(), cx)
            .relative()
            .w_full()
            // A click outside both this row and the list cancels the session. The list is
            // not a child of this box as far as bounds go (it is drawn above it), so the
            // element's own outside test is not enough.
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if list_bounds
                        .get()
                        .is_some_and(|bounds| bounds.contains(&event.position))
                    {
                        return;
                    }
                    this.minibuffer.menu = None;
                    window.dispatch_action(minibuffer::Cancel.boxed_clone(), cx);
                }),
            )
            .children(list_box)
            .child(input_line)
            .into_any_element()
    }
}
