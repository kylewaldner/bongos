//! The native completing read: a [`Session`] is built by the host (which feature asks, what the
//! candidates are, what a result means), opened with [`open`], and answered through exactly one
//! of its `on_confirm` and `on_cancel` handlers. The minibuffer owns focus, rendering, narrowing
//! of fixed lists, history, the count and focus restore. A session whose host is not routed to
//! the minibuffer (see `minibuffer.enabled_for`) is drawn centered, as any other picker.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use bongos_minibuffer_model::Cancel;
use futures::channel::mpsc;
use gpui::{Action, AnyElement, App, Context, KeyContext, SharedString, WeakEntity, Window};
use ui::IconName;
use util::ResultExt as _;
use workspace::{MinibufferStyle, PromptPlacement, Workspace};

use crate::history_store::HistoryStore;
use crate::session_view::SessionView;

/// The value a candidate stands for, which the host downcasts to what it put there.
pub type Value = Arc<dyn Any + Send + Sync>;

/// One extra cell of a candidate, drawn in the column of its position (see
/// [`Session::columns`]). A cell marked `filter` is narrowed together with the primary text, so a
/// directory column can be typed against; other cells are only drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateCell {
    pub text: SharedString,
    pub filter: bool,
}

impl CandidateCell {
    /// A cell that is drawn only.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            filter: false,
        }
    }

    /// A cell that the input narrows as well as the primary text.
    pub fn filtered(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            filter: true,
        }
    }
}

/// The layout of one column of a session with [`Session::columns`]: the primary text is the first
/// column and the cells of a candidate follow it, one per column.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Column {
    /// Whether the cells are padded at their start, so that they end at the same place.
    pub right_aligned: bool,
}

impl Column {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn right_aligned(mut self) -> Self {
        self.right_aligned = true;
        self
    }
}

/// One candidate of a session: the text that is narrowed and shown, an optional second line and
/// kind, the value the host gets back, and the input that replaces the typed text when the
/// candidate is confirmed with `descend` set (a directory, as in ivy's `ivy-alt-done`). A
/// candidate may also mark parts of its text as highlighted, and be drawn dimmed.
#[derive(Clone)]
pub struct Candidate {
    pub primary: SharedString,
    pub secondary: Option<SharedString>,
    pub kind: Option<SharedString>,
    pub value: Value,
    pub descend: Option<String>,
    /// Byte ranges of `primary` drawn in the highlight color.
    pub highlights: Vec<Range<usize>>,
    /// Whether the row is drawn in the muted text color.
    pub dimmed: bool,
    /// An icon drawn before the primary text, in the dialog host only.
    pub leading_icon: Option<IconName>,
    /// Whether the secondary text is right aligned and fills the rest of the row, cut at its
    /// start when it is too long, in the dialog host only.
    pub secondary_right_aligned: bool,
    /// Extra cells drawn as aligned columns after the primary text (with [`Session::columns`]).
    pub cells: Vec<CandidateCell>,
}

impl Candidate {
    pub fn new(primary: impl Into<SharedString>, value: impl Any + Send + Sync) -> Self {
        Self {
            primary: primary.into(),
            secondary: None,
            kind: None,
            value: Arc::new(value),
            descend: None,
            highlights: Vec::new(),
            dimmed: false,
            leading_icon: None,
            secondary_right_aligned: false,
            cells: Vec::new(),
        }
    }

    /// A candidate whose value is its own text, a `String`.
    pub fn text(primary: impl Into<SharedString>) -> Self {
        let primary = primary.into();
        let value = primary.to_string();
        Self::new(primary, value)
    }

    pub fn secondary(mut self, secondary: impl Into<SharedString>) -> Self {
        self.secondary = Some(secondary.into());
        self
    }

    pub fn leading_icon(mut self, icon: IconName) -> Self {
        self.leading_icon = Some(icon);
        self
    }

    pub fn secondary_right_aligned(mut self) -> Self {
        self.secondary_right_aligned = true;
        self
    }

    pub fn kind(mut self, kind: impl Into<SharedString>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    /// Confirming this candidate puts `input` in the input row instead of ending the session.
    pub fn descend(mut self, input: impl Into<String>) -> Self {
        self.descend = Some(input.into());
        self
    }

    /// Draws these byte ranges of the primary text in the highlight color. A range that is out
    /// of the text or does not fall on character boundaries is not drawn.
    pub fn highlights(mut self, highlights: Vec<Range<usize>>) -> Self {
        self.highlights = highlights;
        self
    }

    /// Sets the extra cells of the candidate, one per column of [`Session::columns`], in order.
    pub fn with_cells(mut self, cells: Vec<CandidateCell>) -> Self {
        self.cells = cells;
        self
    }

    /// The text the input narrows: the primary text, then each cell marked `filter`.
    pub(crate) fn filter_text(&self) -> String {
        let mut text = self.primary.to_string();
        for cell in self.cells.iter().filter(|cell| cell.filter) {
            text.push(' ');
            text.push_str(&cell.text);
        }
        text
    }

    /// Draws the row in the muted text color.
    pub fn dimmed(mut self) -> Self {
        self.dimmed = true;
        self
    }
}

/// Produces the candidates for a query as they are found. It is called on every change of the
/// input; the previous call's [`Cancel`] is set first, and the batches of the previous call are
/// never shown once the input has changed. The receiver may stay open for as long as the source
/// searches.
pub type DynamicSource = Box<dyn Fn(String, Cancel, &mut App) -> mpsc::Receiver<Vec<Candidate>>>;

/// Where the candidates come from.
pub enum Source {
    /// A list known up front. The minibuffer narrows it with the model engine, off the main
    /// thread.
    Fixed(Vec<Candidate>),
    /// A source that narrows by itself, asked again for each query.
    Dynamic(DynamicSource),
}

/// What the preview handler is told.
pub enum Preview {
    /// The selected candidate changed (also for the first one shown).
    Highlight(Value),
    /// The list went from some rows to none, so no candidate is selected any more.
    NoCandidate,
    /// The session ended with an answer.
    Confirmed,
    /// The session ended without one.
    Cancelled,
}

/// What a confirmed session answers.
pub enum Outcome {
    /// The candidate that was selected.
    Candidate(Value),
    /// The input as typed (or the default when it is empty): only for a session with free input.
    Input(String),
}

pub(crate) type PreviewHandler = Rc<dyn Fn(Preview, &mut Window, &mut App)>;
/// Describes a candidate in a panel under the list, from its value: `None` draws no panel.
pub(crate) type DetailHandler = Rc<dyn Fn(&Value, &App) -> Option<SharedString>>;
pub(crate) type InputHandler = Rc<dyn Fn(&str, &SessionHandle, &mut Window, &mut App)>;
pub(crate) type HistoryEntryHandler = Rc<dyn Fn(&str, &SessionHandle, &mut Window, &mut App)>;
pub(crate) type ConfirmHandler = Box<dyn FnOnce(Outcome, &mut Window, &mut App)>;
/// What a multi-pick session answers: the picked values, in the order of the list.
pub(crate) type MultiConfirmHandler = Box<dyn FnOnce(Vec<Value>, &mut Window, &mut App)>;
pub(crate) type CancelHandler = Box<dyn FnOnce(&mut Window, &mut App)>;
/// Decides whether free input may be answered as it is, for a session that refuses some of it:
/// `Err` holds the refusal to show.
pub(crate) type InputCheck = Rc<dyn Fn(&str) -> Result<(), SharedString>>;
pub(crate) type ActionHandler = Rc<dyn Fn(Value, &mut Window, &mut App)>;

/// An entry of the M-o menu: it answers the session in place of `on_confirm`, with the selected
/// candidate.
pub(crate) struct SessionAction {
    pub(crate) label: SharedString,
    pub(crate) key: Option<char>,
    pub(crate) handler: ActionHandler,
}

/// A key hint of the session: an action and its label, shown with the keys it is bound to.
pub(crate) struct SessionHint {
    pub(crate) action: Box<dyn Action>,
    pub(crate) label: SharedString,
}

/// A completing read, as the host describes it.
pub struct Session {
    host: &'static str,
    prompt: SharedString,
    source: Source,
    initial_input: String,
    select_initial: bool,
    initial_selection: Option<usize>,
    default: Option<String>,
    default_as_placeholder: bool,
    free_input: bool,
    /// Set by `Session::string`: the session has no candidate source, so it shows no count.
    pub(crate) no_candidates: bool,
    input_on_confirm_input_only: bool,
    accept: Option<InputCheck>,
    history: String,
    keep_history: bool,
    key_context: Option<KeyContext>,
    actions: Vec<SessionAction>,
    hints: Vec<SessionHint>,
    dialog_note: Option<SharedString>,
    on_preview: Option<PreviewHandler>,
    detail: Option<DetailHandler>,
    on_input: Option<InputHandler>,
    on_history_entry: Option<HistoryEntryHandler>,
    on_confirm: Option<ConfirmHandler>,
    on_multi_confirm: Option<MultiConfirmHandler>,
    columns: Vec<Column>,
    on_cancel: Option<CancelHandler>,
    placement: PromptPlacement,
    style: Option<MinibufferStyle>,
    dialog_controls: Option<DialogControls>,
}

/// Builds the controls a dialog draws between its input row and its list.
pub(crate) type DialogControls = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

impl Session {
    /// A completing read asked by `host`, which is the name it is routed by (listed in
    /// `minibuffer.enabled_for`) and, unless [`history`](Self::history) says otherwise, the name
    /// of its history.
    pub fn completing_read(host: &'static str, prompt: impl Into<SharedString>) -> Self {
        Self {
            host,
            prompt: prompt.into(),
            source: Source::Fixed(Vec::new()),
            initial_input: String::new(),
            select_initial: false,
            initial_selection: None,
            default: None,
            default_as_placeholder: false,
            free_input: false,
            no_candidates: false,
            input_on_confirm_input_only: false,
            accept: None,
            history: host.to_string(),
            keep_history: true,
            key_context: None,
            actions: Vec::new(),
            hints: Vec::new(),
            dialog_note: None,
            on_preview: None,
            detail: None,
            on_input: None,
            on_history_entry: None,
            on_confirm: None,
            on_multi_confirm: None,
            columns: Vec::new(),
            on_cancel: None,
            placement: PromptPlacement::Picker,
            style: None,
            dialog_controls: None,
        }
    }

    /// Opens the session in `style` whatever `minibuffer.style` says; fixed when it opens. An
    /// unrouted name stays the plain centered modal.
    pub fn style(mut self, style: MinibufferStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Controls the dialog draws between the input row and the list, rebuilt on every render. The
    /// strip does not draw them.
    pub fn dialog_controls(
        mut self,
        controls: Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>,
    ) -> Self {
        self.dialog_controls = Some(controls);
        self
    }

    /// Marks the session as a short question answered in place rather than a picker.
    pub fn inline(mut self) -> Self {
        self.placement = PromptPlacement::Inline;
        self
    }

    pub fn source(mut self, source: Source) -> Self {
        self.source = source;
        self
    }

    pub fn initial_input(mut self, input: impl Into<String>) -> Self {
        self.initial_input = input.into();
        self
    }

    /// Selects the initial input, so that typing replaces it and RET accepts it.
    pub fn select_initial_input(mut self) -> Self {
        self.select_initial = true;
        self
    }

    /// Selects the row at `index` (the last one when the list is shorter) once the initial input
    /// has narrowed the list, instead of the first. For a host that reopens a session where the
    /// user left it.
    pub fn initial_selection(mut self, index: usize) -> Self {
        self.initial_selection = Some(index);
        self
    }

    /// The candidate with this text is selected while the input is empty, and a session with free
    /// input answers it when it is confirmed with an empty input and nothing to select.
    pub fn default(mut self, default: impl Into<String>) -> Self {
        self.default = Some(default.into());
        self
    }

    /// Shows the default as the placeholder of an empty input (instead of the prompt, which stays
    /// the label). The input itself never holds the default; typing replaces the hint.
    pub fn default_as_placeholder(mut self) -> Self {
        self.default_as_placeholder = true;
        self
    }

    /// Whether the input can be answered as typed, when no candidate matches it (RET) or at any
    /// time (C-j).
    pub fn free_input(mut self, free_input: bool) -> Self {
        self.free_input = free_input;
        self
    }

    /// With free input, RET answers only a selected row; the input as typed is answered by C-j
    /// alone.
    pub fn free_input_only_on_confirm_input(mut self) -> Self {
        self.input_on_confirm_input_only = true;
        self
    }

    /// Free input is answered only when `accept` approves it (after an empty input became the
    /// default). Otherwise the session stays open and shows `refusal` after the input, until the
    /// input changes.
    pub fn accept(
        self,
        accept: impl Fn(&str) -> bool + 'static,
        refusal: impl Into<SharedString>,
    ) -> Self {
        let refusal = refusal.into();
        self.check(move |input| {
            if accept(input) {
                Ok(())
            } else {
                Err(refusal.clone())
            }
        })
    }

    /// Like [`Self::accept`], with the refusal decided by `check` for each input: `Err` holds
    /// the text shown after the input.
    pub fn check(mut self, check: impl Fn(&str) -> Result<(), SharedString> + 'static) -> Self {
        self.accept = Some(Rc::new(check));
        self
    }

    /// Names the history of this session, which is shared with every session of the same name.
    pub fn history(mut self, name: impl Into<String>) -> Self {
        self.history = name.into();
        self
    }

    /// Keeps what the user confirms out of the history: nothing is written to it, though the
    /// session can still walk the entries already there. For prompts whose text is private.
    pub fn no_history(mut self) -> Self {
        self.keep_history = false;
        self
    }

    /// A key context the session's view declares under `Minibuffer`, so the host can bind keys
    /// in `Minibuffer > <context> > Editor`.
    pub fn key_context(mut self, context: &str) -> Self {
        self.key_context = KeyContext::parse(context).log_err();
        self
    }

    /// An entry of the M-o menu. It runs with the selected candidate's value and ends the session
    /// in place of `on_confirm`. `key` is the key that picks it in the menu; `None` takes the
    /// first free letter of the label.
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        key: impl Into<Option<char>>,
        handler: impl Fn(Value, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.actions.push(SessionAction {
            label: label.into(),
            key: key.into(),
            handler: Rc::new(handler),
        });
        self
    }

    /// A key hint for the minibuffer: `label` is shown with the keys `action` is bound to in the
    /// input's key context (`Enter open`), and not shown when it is bound to none.
    pub fn hint(mut self, action: impl Action, label: impl Into<SharedString>) -> Self {
        self.hints.push(SessionHint {
            action: Box::new(action),
            label: label.into(),
        });
        self
    }

    /// A fixed note the dialog draws pushed right in its key footer (`recent first`), when the
    /// session has no status. The strip does not draw it.
    pub fn dialog_note(mut self, note: impl Into<SharedString>) -> Self {
        self.dialog_note = Some(note.into());
        self
    }

    pub fn on_preview(
        mut self,
        handler: impl Fn(Preview, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_preview = Some(Rc::new(handler));
        self
    }

    /// Draws the text `handler` returns for the selected candidate's value in a panel directly
    /// under the list, one line per line of text, in the buffer font. Nothing is drawn when the
    /// handler returns `None` or no candidate is selected. The text is drawn as given.
    pub fn detail(
        mut self,
        handler: impl Fn(&Value, &App) -> Option<SharedString> + 'static,
    ) -> Self {
        self.detail = Some(Rc::new(handler));
        self
    }

    /// Runs after each change of the input, with the new text.
    pub fn on_input(
        mut self,
        handler: impl Fn(&str, &SessionHandle, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_input = Some(Rc::new(handler));
        self
    }

    /// Runs after M-p or M-n put an entry of the history into the input, with that entry. It
    /// does not run when M-n goes back past the newest entry to the input that was typed.
    pub fn on_history_entry(
        mut self,
        handler: impl Fn(&str, &SessionHandle, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_history_entry = Some(Rc::new(handler));
        self
    }

    pub fn on_confirm(
        mut self,
        handler: impl FnOnce(Outcome, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_confirm = Some(Box::new(handler));
        self
    }

    /// Lays the extra [`CandidateCell`]s of the candidates out as columns after the primary text,
    /// each as wide as its widest cell, and narrows by the primary text plus the cells marked
    /// `filter`. `columns[i]` lays out cell `i`. A session without columns draws as before.
    pub fn columns(mut self, columns: Vec<Column>) -> Self {
        self.columns = columns;
        self
    }

    /// Turns the session into a multi-pick: M-m (`minibuffer::ToggleMark`) marks or unmarks the
    /// selected row, and RET answers `on_confirm` with the values of the marked rows in the order
    /// of the list (marks on rows the input hides still count), or with the selected row's value
    /// alone when none is marked. The session's own `on_confirm` is not used. The view declares
    /// the key context `multi_pick`, which is what binds M-m.
    pub fn multi_pick(
        mut self,
        on_confirm: impl FnOnce(Vec<Value>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_multi_confirm = Some(Box::new(on_confirm));
        self
    }

    pub fn on_cancel(mut self, handler: impl FnOnce(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(handler));
        self
    }
}

/// How a session ended.
pub(crate) enum Finish {
    Confirm {
        outcome: Outcome,
        /// What goes into the history, when something does.
        history: Option<String>,
    },
    Action(ActionHandler, Value),
    /// A multi-pick answer: the picked values, and what goes into the history.
    Multi {
        values: Vec<Value>,
        history: Option<String>,
    },
    Cancel,
}

/// What the view and the delegate of one session share.
pub(crate) struct Core {
    pub(crate) host: &'static str,
    pub(crate) workspace: WeakEntity<Workspace>,
    pub(crate) view: RefCell<Option<WeakEntity<SessionView>>>,
    pub(crate) done: Cell<bool>,
    pub(crate) prompt: RefCell<SharedString>,
    pub(crate) status: RefCell<SharedString>,
    pub(crate) default: Option<String>,
    pub(crate) default_as_placeholder: bool,
    pub(crate) free_input: bool,
    pub(crate) no_candidates: bool,
    pub(crate) input_on_confirm_input_only: bool,
    pub(crate) accept: Option<InputCheck>,
    /// Whether the status shows a refusal, which the next change of the input removes.
    pub(crate) refused: Cell<bool>,
    pub(crate) history_name: String,
    pub(crate) keep_history: bool,
    pub(crate) history: HistoryStore,
    pub(crate) actions: Vec<SessionAction>,
    pub(crate) hints: Vec<SessionHint>,
    pub(crate) dialog_note: Option<SharedString>,
    pub(crate) on_preview: Option<PreviewHandler>,
    pub(crate) detail: Option<DetailHandler>,
    pub(crate) on_input: Option<InputHandler>,
    pub(crate) on_history_entry: Option<HistoryEntryHandler>,
    on_confirm: RefCell<Option<ConfirmHandler>>,
    on_multi_confirm: RefCell<Option<MultiConfirmHandler>>,
    pub(crate) columns: Vec<Column>,
    multi_pick: bool,
    on_cancel: RefCell<Option<CancelHandler>>,
    pub(crate) placement: PromptPlacement,
    pub(crate) style: Option<MinibufferStyle>,
    pub(crate) dialog_controls: Option<DialogControls>,
}

impl Core {
    /// Whether the session picks several candidates (see [`Session::multi_pick`]).
    pub(crate) fn is_multi_pick(&self) -> bool {
        self.multi_pick
    }

    pub(crate) fn handle(self: &Rc<Self>) -> SessionHandle {
        SessionHandle {
            core: self.clone(),
            view: self
                .view
                .borrow()
                .clone()
                .unwrap_or_else(WeakEntity::new_invalid),
        }
    }

    /// Ends the session, once: whatever calls this after the first time does nothing. The
    /// handlers run deferred, after the session has closed (`hide`, unless the layer is already
    /// closing it) and focus is back where it was, so a handler may open the next prompt.
    pub(crate) fn finish(
        self: &Rc<Self>,
        finish: Finish,
        hide: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self.done.replace(true) {
            return;
        }
        if let Finish::Confirm {
            history: Some(entry),
            ..
        }
        | Finish::Multi {
            history: Some(entry),
            ..
        } = &finish
            && self.keep_history
        {
            self.history.push(&self.history_name, entry, cx);
        }
        let this = self.clone();
        let on_confirm = self.on_confirm.take();
        let on_multi_confirm = self.on_multi_confirm.take();
        let on_cancel = self.on_cancel.take();
        // Deferred, because the view is usually still being updated when it asks for this.
        window.defer(cx, move |window, cx| {
            if hide {
                this.hide_view(window, cx);
            }
            match finish {
                Finish::Confirm { outcome, .. } => {
                    this.preview(Preview::Confirmed, window, cx);
                    if let Some(on_confirm) = on_confirm {
                        on_confirm(outcome, window, cx);
                    }
                }
                Finish::Multi { values, .. } => {
                    this.preview(Preview::Confirmed, window, cx);
                    if let Some(on_multi_confirm) = on_multi_confirm {
                        on_multi_confirm(values, window, cx);
                    }
                }
                Finish::Action(handler, value) => {
                    this.preview(Preview::Confirmed, window, cx);
                    handler(value, window, cx);
                }
                Finish::Cancel => {
                    this.preview(Preview::Cancelled, window, cx);
                    if let Some(on_cancel) = on_cancel {
                        on_cancel(window, cx);
                    }
                }
            }
        });
    }

    fn preview(&self, event: Preview, window: &mut Window, cx: &mut App) {
        if let Some(on_preview) = &self.on_preview {
            on_preview(event, window, cx);
        }
    }

    /// Hides the workspace's modal if it is this session's view, and only then.
    fn hide_view(&self, window: &mut Window, cx: &mut App) {
        let view = self.view.borrow().clone();
        self.workspace
            .update(cx, |workspace, cx| {
                let active = workspace.active_modal::<SessionView>(cx);
                if active.map(|active| active.downgrade()) == view {
                    workspace.hide_modal(window, cx);
                }
            })
            .ok();
    }
}

/// What a host keeps of an open session: it changes the prompt, the status and the input, and
/// closes it. Every method does nothing once the session has ended.
#[derive(Clone)]
pub struct SessionHandle {
    core: Rc<Core>,
    view: WeakEntity<SessionView>,
}

impl SessionHandle {
    /// Replaces the prompt in front of the input ("Failing I-search: ").
    pub fn set_prompt(&self, prompt: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
        if self.core.done.get() {
            return;
        }
        *self.core.prompt.borrow_mut() = prompt.into();
        self.view
            .update(cx, |view, cx| view.refresh_prompt(window, cx))
            .ok();
    }

    /// Replaces the text after the input ("3/17"); empty text clears it.
    pub fn set_status(&self, status: impl Into<SharedString>, cx: &mut App) {
        if self.core.done.get() {
            return;
        }
        *self.core.status.borrow_mut() = status.into();
        // The strip draws the status inside the picker, so the picker redraws too. Deferred:
        // a refusal sets the status from inside an update of the picker.
        self.view
            .update(cx, |view, cx| {
                let picker = view.picker.clone();
                cx.defer(move |cx| picker.update(cx, |_, cx| cx.notify()));
                cx.notify();
            })
            .ok();
    }

    /// Replaces the text of the input, which narrows the candidates as typing would.
    pub fn set_input(&self, text: &str, window: &mut Window, cx: &mut App) {
        if self.core.done.get() {
            return;
        }
        self.view
            .update(cx, |view, cx| view.set_input(text, window, cx))
            .ok();
    }

    /// Asks the source again for the current input, as a new pass: a batch the previous pass
    /// sends later is dropped. A fixed list is narrowed again.
    pub fn refresh(&self, window: &mut Window, cx: &mut App) {
        if self.core.done.get() {
            return;
        }
        self.view
            .update(cx, |view, cx| view.refresh(window, cx))
            .ok();
    }

    /// Whether the session is still open.
    pub fn is_open(&self) -> bool {
        !self.core.done.get()
    }

    /// The text of the input, while the session is open.
    pub fn input(&self, cx: &App) -> Option<String> {
        if self.core.done.get() {
            return None;
        }
        let view = self.view.upgrade()?;
        Some(view.read(cx).picker.read(cx).query(cx))
    }

    /// The index of the selected row among the rows shown, while the session is open.
    pub fn selected_index(&self, cx: &App) -> Option<usize> {
        if self.core.done.get() {
            return None;
        }
        let view = self.view.upgrade()?;
        Some(view.read(cx).picker.read(cx).delegate.selected_row())
    }

    /// The key hints the session declared, as each action's name and its label, while the
    /// session is open (before the keymap drops the unbound ones).
    pub fn hint_labels(&self, cx: &App) -> Vec<(&'static str, String)> {
        if self.core.done.get() {
            return Vec::new();
        }
        use picker::PickerDelegate as _;
        let Some(view) = self.view.upgrade() else {
            return Vec::new();
        };
        view.read(cx)
            .picker
            .read(cx)
            .delegate
            .minibuffer_hints(cx)
            .into_iter()
            .map(|hint| (hint.action.name(), hint.label.to_string()))
            .collect()
    }

    /// The value of the selected candidate, if one is shown.
    pub fn selected(&self, cx: &App) -> Option<Value> {
        if self.core.done.get() {
            return None;
        }
        let view = self.view.upgrade()?;
        view.read(cx).picker.read(cx).delegate.selected_value()
    }

    /// Replaces the candidates of a fixed list, keeping the input, which narrows the new list.
    /// The selection keeps its row, or the last one when the new list is shorter. A session with
    /// a dynamic source ignores this.
    pub fn set_candidates(&self, candidates: Vec<Candidate>, window: &mut Window, cx: &mut App) {
        if self.core.done.get() {
            return;
        }
        self.view
            .update(cx, |view, cx| view.set_candidates(candidates, window, cx))
            .ok();
    }

    /// Ends the session as a cancel: `on_cancel` runs, as it does for C-g.
    pub fn close(&self, window: &mut Window, cx: &mut App) {
        self.core.finish(Finish::Cancel, true, window, cx);
    }
}

/// Opens `session` as the workspace's modal, in the minibuffer when its host is routed there and
/// centered when it is not. A modal that is open is replaced: a session that was open ends as
/// cancelled first.
pub fn open(
    workspace: &mut Workspace,
    session: Session,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> SessionHandle {
    let Session {
        host,
        prompt,
        source,
        initial_input,
        select_initial,
        initial_selection,
        default,
        default_as_placeholder,
        free_input,
        no_candidates,
        input_on_confirm_input_only,
        accept,
        history,
        keep_history,
        key_context,
        actions,
        hints,
        dialog_note,
        on_preview,
        detail,
        on_input,
        on_history_entry,
        on_confirm,
        on_multi_confirm,
        columns,
        on_cancel,
        placement,
        style,
        dialog_controls,
    } = session;
    let core = Rc::new(Core {
        host,
        workspace: cx.entity().downgrade(),
        view: RefCell::new(None),
        done: Cell::new(false),
        prompt: RefCell::new(prompt),
        status: RefCell::new(SharedString::default()),
        default,
        default_as_placeholder,
        free_input,
        no_candidates,
        input_on_confirm_input_only,
        accept,
        refused: Cell::new(false),
        history: HistoryStore::global(cx),
        history_name: history,
        keep_history,
        actions,
        hints,
        dialog_note,
        on_preview,
        detail,
        on_input,
        on_history_entry,
        on_confirm: RefCell::new(on_confirm),
        multi_pick: on_multi_confirm.is_some(),
        on_multi_confirm: RefCell::new(on_multi_confirm),
        columns,
        on_cancel: RefCell::new(on_cancel),
        placement,
        style,
        dialog_controls,
    });

    // `toggle_modal` alone would close a modal of the same type instead of replacing it.
    workspace.hide_modal(window, cx);
    let mut parts = Some((
        source,
        initial_input,
        select_initial,
        initial_selection,
        key_context,
    ));
    workspace.toggle_modal(window, cx, |window, cx| {
        let (source, initial_input, select_initial, initial_selection, key_context) =
            parts.take().expect("built once");
        SessionView::new(
            core.clone(),
            source,
            initial_input,
            select_initial,
            initial_selection,
            key_context,
            window,
            cx,
        )
    });
    if parts.is_some() {
        // Another modal refused to close, so this session never opened: it ends as cancelled.
        core.finish(Finish::Cancel, false, window, cx);
    }
    core.handle()
}
