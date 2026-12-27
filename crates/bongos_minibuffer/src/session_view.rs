//! The view of a completing read: a modal that wraps a `Picker` over a [`SessionDelegate`]. The
//! delegate narrows a fixed list with the model engine on the background executor, streams a
//! dynamic source, and answers the keys of the minibuffer through the session's [`Core`].

use std::sync::{Arc, Mutex, PoisonError};

use bongos_minibuffer_model::{Cancel, Candidate as Scored, HistoryRing, Narrower, texts};
use futures::StreamExt as _;
use gpui::{
    Action, AnyElement, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    KeyContext, SharedString, Subscription, Task, prelude::*,
};
use picker::{Direction, MinibufferHint, Picker, PickerAction, PickerDelegate};
use theme::ActiveTheme as _;
use ui::{HighlightedLabel, ListItem, ListItemSpacing, prelude::*};
use workspace::{DismissDecision, MinibufferHost, MinibufferStyle, ModalView, PromptPlacement};

use crate::session::{Candidate, Core, DynamicSource, Finish, Outcome, Preview, Source, Value};
use zed_actions::minibuffer::ToggleMark;

use std::rc::Rc;

/// Runs the entry `ix` of the session's M-o menu, with the selected candidate. It is dispatched
/// by the picker's actions menu and handled by the view.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = bongos_minibuffer, no_json, no_register)]
pub(crate) struct RunSessionAction {
    pub(crate) ix: usize,
}

pub struct SessionView {
    pub(crate) picker: Entity<Picker<SessionDelegate>>,
    pub(crate) core: Rc<Core>,
    key_context: Option<KeyContext>,
    /// Where the session opened, fixed for its life.
    host: Option<MinibufferHost>,
    _dismiss: Subscription,
}

impl SessionView {
    /// The text after the input, as a host set it.
    pub fn status(&self) -> SharedString {
        self.core.status.borrow().clone()
    }

    /// The count the strip draws before the prompt (`3/417`), or `None` when it draws none.
    #[cfg(any(test, feature = "test-support"))]
    pub fn strip_count(&self, window: &Window, cx: &App) -> Option<SharedString> {
        self.picker
            .read(cx)
            .minibuffer_count_and_hints(window, cx)
            .0
    }

    /// The prompt in front of the input, as the host last set it.
    pub fn prompt_text(&self) -> SharedString {
        self.core.prompt.borrow().clone()
    }

    /// The text of the input.
    pub fn input(&self, cx: &App) -> String {
        self.picker.read(cx).query(cx)
    }

    pub(crate) fn new(
        core: Rc<Core>,
        source: Source,
        initial_input: String,
        select_initial: bool,
        initial_selection: Option<usize>,
        key_context: Option<KeyContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Before the picker exists, so that the first `on_input` already has a handle.
        core.view.replace(Some(cx.entity().downgrade()));
        let history = core.history.ring(&core.history_name);
        let delegate = SessionDelegate::new(core.clone(), source, history, &initial_input);
        let host_name = core.host;
        let placement = core.placement;
        // Fixed for the session's whole life, as the modal layer fixes it when it opens.
        let host = workspace::minibuffer_host_styled(host_name, placement, core.style, cx);
        let picker = cx.new(|cx| {
            Picker::uniform_list(delegate, window, cx)
                .initial_width(rems(34.))
                .minibuffer_hosted_styled(host_name, placement, core.style, cx)
        });
        if !initial_input.is_empty() {
            picker.update(cx, |picker, cx| {
                picker.set_query(&initial_input, window, cx)
            });
            if select_initial {
                picker.update(cx, |picker, cx| picker.select_query(window, cx));
            }
        }
        if let Some(index) = initial_selection {
            picker.update(cx, |picker, _| {
                picker
                    .delegate
                    .select_after_narrowing(index, !initial_input.is_empty())
            });
        }
        picker.update(cx, |picker, cx| picker.delegate.highlight(window, cx));
        let dismiss = cx.subscribe(&picker, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent));
        Self {
            picker,
            core,
            key_context,
            host,
            _dismiss: dismiss,
        }
    }

    /// The context the session's view declares: the host's own, plus `multi_pick` for a session
    /// that picks several candidates.
    fn key_context(&self) -> Option<KeyContext> {
        let mut context = self.key_context.clone();
        if self.core.is_multi_pick() {
            context
                .get_or_insert_with(KeyContext::default)
                .add("multi_pick");
        }
        context
    }

    /// Where the session was opened: the strip, a dialog, or `None` for a plain modal.
    pub fn host(&self) -> Option<MinibufferHost> {
        self.host
    }

    pub(crate) fn refresh_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker
            .update(cx, |picker, cx| picker.refresh_placeholder(window, cx));
        cx.notify();
    }

    pub(crate) fn set_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.picker
            .update(cx, |picker, cx| picker.set_query(text, window, cx));
    }

    /// Runs the source again for the current input, as a new pass.
    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker
            .update(cx, |picker, cx| picker.refresh(window, cx));
    }

    /// Replaces a fixed list and narrows it again for the current input.
    pub(crate) fn set_candidates(
        &mut self,
        candidates: Vec<Candidate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker.update(cx, |picker, cx| {
            if picker.delegate.replace_candidates(candidates) {
                picker.refresh(window, cx);
            }
        });
    }

    /// Marks or unmarks the selected row of a multi-pick session. Any other session leaves the
    /// action to its next handler.
    fn toggle_mark(&mut self, _: &ToggleMark, _: &mut Window, cx: &mut Context<Self>) {
        if !self.core.is_multi_pick() {
            cx.propagate();
            return;
        }
        self.picker.update(cx, |picker, cx| {
            picker.delegate.toggle_mark();
            cx.notify();
        });
    }

    fn run_action(
        &mut self,
        action: &RunSessionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.core.actions.get(action.ix) else {
            return;
        };
        let handler = entry.handler.clone();
        if let Some(value) = self.picker.read(cx).delegate.selected_value() {
            self.core
                .finish(Finish::Action(handler, value), true, window, cx);
        }
    }

    /// Runs the M-o entry labeled `label` with the selected candidate, as picking it in the menu
    /// does, whether or not the menu is open. Returns whether the session has such an entry; with
    /// no selected candidate it does nothing, as the menu does.
    pub fn run_action_labeled(
        &mut self,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ix) = self
            .core
            .actions
            .iter()
            .position(|entry| &*entry.label == label)
        else {
            return false;
        };
        self.run_action(&RunSessionAction { ix }, window, cx);
        true
    }
}

impl EventEmitter<DismissEvent> for SessionView {}

impl Focusable for SessionView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl ModalView for SessionView {
    fn minibuffer_name(&self) -> Option<&'static str> {
        Some(self.core.host)
    }

    fn prompt_placement(&self) -> PromptPlacement {
        self.core.placement
    }

    fn minibuffer_style(&self) -> Option<MinibufferStyle> {
        self.core.style
    }

    fn dialog_has_preview(&self) -> bool {
        self.core.on_preview.is_some()
    }

    /// With a preview, the prompt without its trailing colon: "Go to file: " is "Go to file".
    fn dialog_title(&self) -> Option<SharedString> {
        if !self.dialog_has_preview() {
            return None;
        }
        let prompt = self.core.prompt.borrow();
        let title = prompt.trim_end_matches(|c: char| c == ':' || c.is_whitespace());
        (!title.is_empty()).then(|| SharedString::from(title.to_string()))
    }

    /// Always lets the session go (a session that refused would be stranded, undrawn, when the
    /// strip goes away), and ends it as cancelled when nothing answered it yet.
    fn on_before_dismiss(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        self.core.finish(Finish::Cancel, false, window, cx);
        DismissDecision::Dismiss(true)
    }
}

impl Render for SessionView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.core.status.borrow().clone();
        let status =
            (!status.is_empty()).then(|| Label::new(status).color(Color::Muted).single_line());
        let body: AnyElement = if matches!(
            self.host,
            Some(MinibufferHost::Dialog | MinibufferHost::Strip)
        ) {
            // The dialog's footer and the strip's input line draw the status
            // (`PickerDelegate::minibuffer_status`); the picker spans the whole host.
            div().w_full().child(self.picker.clone()).into_any_element()
        } else {
            v_flex()
                .child(self.picker.clone())
                .children(status.map(|status| div().px_2().child(status)))
                .into_any_element()
        };
        div()
            .id("minibuffer-session")
            .when_some(self.key_context(), |this, context| {
                this.key_context(context)
            })
            .on_action(cx.listener(Self::run_action))
            .on_action(cx.listener(Self::toggle_mark))
            .child(body)
    }
}

/// The candidates that are shown, in order.
enum Shown {
    /// Every candidate, in source order.
    All,
    /// The matches of the last narrowing pass, best first.
    Matches(Arc<[Scored]>),
}

enum Kind {
    Fixed(Arc<Mutex<Narrower>>),
    Dynamic(Rc<DynamicSource>),
}

pub struct SessionDelegate {
    core: Rc<Core>,
    kind: Kind,
    items: Vec<Candidate>,
    shown: Shown,
    selected: usize,
    /// The input as the last pass saw it.
    query: String,
    /// The input the host was last told about.
    last_input: String,
    /// Which pass the delegate is waiting for; a result of any other is dropped.
    generation: usize,
    /// Stops the pass of the previous query, which a new one makes stale.
    cancel: Cancel,
    last_highlight: Option<Value>,
    history: HistoryRing,
    history_position: Option<usize>,
    /// The input that was typed before the history was walked, and the entry shown from it.
    history_saved: String,
    history_shown: Option<String>,
    /// The row to keep selected (clamped to the list) by the next pass, instead of the first:
    /// set when the host replaces a fixed list.
    keep_selection: Option<usize>,
    /// The values of the marked rows of a multi-pick session. They are kept by value, not by row,
    /// so a mark survives the input hiding its row.
    marked: Vec<Value>,
    /// The widest text, in characters, of the primary column and then each cell column.
    widths: Vec<usize>,
}

/// Closing the session stops the pass that still runs (cancelling twice is harmless).
impl Drop for SessionDelegate {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl SessionDelegate {
    fn new(core: Rc<Core>, source: Source, history: HistoryRing, initial_input: &str) -> Self {
        let (kind, items) = match source {
            Source::Fixed(items) => {
                let narrower = Narrower::new(texts(items.iter().map(Candidate::filter_text)));
                (Kind::Fixed(Arc::new(Mutex::new(narrower))), items)
            }
            Source::Dynamic(source) => (Kind::Dynamic(Rc::new(source)), Vec::new()),
        };
        let mut this = Self {
            core,
            kind,
            items,
            shown: Shown::All,
            selected: 0,
            query: String::new(),
            last_input: initial_input.to_string(),
            generation: 0,
            cancel: Cancel::new(),
            last_highlight: None,
            history,
            history_position: None,
            history_saved: String::new(),
            history_shown: None,
            keep_selection: None,
            marked: Vec::new(),
            widths: Vec::new(),
        };
        let items = std::mem::take(&mut this.items);
        this.widen(&items);
        this.items = items;
        this.select_initial();
        this
    }

    fn candidate(&self, ix: usize) -> Option<&Candidate> {
        match &self.shown {
            Shown::All => self.items.get(ix),
            Shown::Matches(matches) => self.items.get(matches.get(ix)?.index as usize),
        }
    }

    fn len(&self) -> usize {
        match &self.shown {
            Shown::All => self.items.len(),
            Shown::Matches(matches) => matches.len(),
        }
    }

    /// The text of every candidate that is shown, in order.
    #[cfg(test)]
    pub(crate) fn shown_texts(&self) -> Vec<String> {
        (0..self.len())
            .filter_map(|ix| self.candidate(ix))
            .map(|candidate| candidate.primary.to_string())
            .collect()
    }

    /// The padded column texts of every candidate that is shown, in order.
    #[cfg(test)]
    pub(crate) fn shown_columns(&self) -> Vec<Vec<String>> {
        (0..self.len())
            .filter_map(|ix| self.candidate(ix))
            .filter_map(|candidate| self.column_texts(candidate))
            .collect()
    }

    /// Whether each candidate that is shown is marked, in order.
    #[cfg(test)]
    pub(crate) fn shown_marks(&self) -> Vec<bool> {
        (0..self.len()).map(|ix| self.is_marked(ix)).collect()
    }

    /// The kind label of every candidate that is shown, in order.
    #[cfg(test)]
    pub(crate) fn shown_kinds(&self) -> Vec<Option<String>> {
        (0..self.len())
            .filter_map(|ix| self.candidate(ix))
            .map(|candidate| candidate.kind.as_ref().map(ToString::to_string))
            .collect()
    }

    /// The text of the detail panel for the selected candidate.
    pub(crate) fn detail_text(&self, cx: &App) -> Option<SharedString> {
        let detail = self.core.detail.as_ref()?;
        detail(&self.candidate(self.selected)?.value, cx)
    }

    /// How the row `ix` draws its primary text: the highlighted byte indices and the color.
    #[cfg(test)]
    pub(crate) fn row_style(&self, ix: usize) -> Option<(Vec<usize>, Color)> {
        self.candidate(ix).map(primary_style)
    }

    /// Replaces the list of a fixed source, keeping the selected row for the next pass. Returns
    /// whether it did: a dynamic source keeps its candidates.
    fn replace_candidates(&mut self, candidates: Vec<Candidate>) -> bool {
        if matches!(self.kind, Kind::Dynamic(_)) {
            return false;
        }
        let narrower = Narrower::new(texts(candidates.iter().map(Candidate::filter_text)));
        self.kind = Kind::Fixed(Arc::new(Mutex::new(narrower)));
        // A mark stays only while its candidate is still in the list.
        self.marked.retain(|marked| {
            candidates
                .iter()
                .any(|candidate| same_value(&candidate.value, marked))
        });
        self.widths.clear();
        self.widen(&candidates);
        self.items = candidates;
        self.shown = Shown::All;
        self.keep_selection = Some(self.selected);
        true
    }

    /// The row to select: now when nothing narrows the list, else by the pass the input starts.
    fn select_after_narrowing(&mut self, index: usize, narrowing: bool) {
        if narrowing {
            self.keep_selection = Some(index);
        } else {
            self.selected = index.min(self.len().saturating_sub(1));
        }
    }

    /// Grows the column widths to fit `items`.
    fn widen(&mut self, items: &[Candidate]) {
        if self.core.columns.is_empty() {
            return;
        }
        for item in items {
            let cells = std::iter::once(&item.primary).chain(item.cells.iter().map(|c| &c.text));
            for (column, text) in cells.take(self.core.columns.len() + 1).enumerate() {
                let width = text.chars().count();
                match self.widths.get_mut(column) {
                    Some(widest) => *widest = (*widest).max(width),
                    None => self.widths.push(width),
                }
            }
        }
    }

    /// The text of the row's columns, each padded to its column's width so that they line up in
    /// a fixed-width font: the primary text first. `None` for a session without columns.
    pub(crate) fn column_texts(&self, candidate: &Candidate) -> Option<Vec<String>> {
        if self.core.columns.is_empty() {
            return None;
        }
        let cells: Vec<&SharedString> = std::iter::once(&candidate.primary)
            .chain(candidate.cells.iter().map(|cell| &cell.text))
            .collect();
        Some(
            (0..=self.core.columns.len())
                .map(|column| {
                    let text = cells.get(column).map_or("", |text| text.as_ref());
                    let width = self.widths.get(column).copied().unwrap_or(0);
                    let padding = " ".repeat(width.saturating_sub(text.chars().count()));
                    let right = column > 0 && self.core.columns[column - 1].right_aligned;
                    if right {
                        format!("{padding}{text}")
                    } else {
                        format!("{text}{padding}")
                    }
                })
                .collect(),
        )
    }

    /// Marks the selected row, or unmarks it when it is marked.
    pub(crate) fn toggle_mark(&mut self) {
        let Some(value) = self.selected_value() else {
            return;
        };
        match self
            .marked
            .iter()
            .position(|marked| same_value(marked, &value))
        {
            Some(position) => {
                self.marked.remove(position);
            }
            None => self.marked.push(value),
        }
    }

    /// Whether the row `ix` is marked.
    pub(crate) fn is_marked(&self, ix: usize) -> bool {
        self.candidate(ix).is_some_and(|candidate| {
            self.marked
                .iter()
                .any(|marked| same_value(marked, &candidate.value))
        })
    }

    /// The values a multi-pick answers: the marked rows in the order of the list, or the selected
    /// row alone when none is marked.
    pub(crate) fn picked_values(&self) -> Vec<Value> {
        if self.marked.is_empty() {
            return self.selected_value().into_iter().collect();
        }
        let mut picked: Vec<Value> = self
            .items
            .iter()
            .filter(|item| self.marked.iter().any(|m| same_value(m, &item.value)))
            .map(|item| item.value.clone())
            .collect();
        // A streaming source may no longer list a marked row.
        let missing: Vec<Value> = self
            .marked
            .iter()
            .filter(|marked| !picked.iter().any(|value| same_value(value, marked)))
            .cloned()
            .collect();
        picked.extend(missing);
        picked
    }

    pub(crate) fn selected_row(&self) -> usize {
        self.selected
    }

    pub(crate) fn selected_value(&self) -> Option<Value> {
        self.candidate(self.selected)
            .map(|candidate| candidate.value.clone())
    }

    /// The default's row while the input is empty, else the first.
    fn select_initial(&mut self) {
        self.selected = match (&self.core.default, self.query.trim().is_empty()) {
            (Some(default), true) => (0..self.len())
                .find(|ix| {
                    self.candidate(*ix)
                        .is_some_and(|candidate| candidate.primary.as_ref() == default)
                })
                .unwrap_or(0),
            _ => 0,
        };
    }

    /// Tells the preview handler which candidate is selected, when that changed, and that none
    /// is when the list went from some rows to none.
    pub(crate) fn highlight(&mut self, window: &mut Window, cx: &mut App) {
        let Some(on_preview) = self.core.on_preview.clone() else {
            return;
        };
        let value = self.selected_value();
        let same = match (&value, &self.last_highlight) {
            (Some(new), Some(old)) => std::ptr::addr_eq(Arc::as_ptr(new), Arc::as_ptr(old)),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.last_highlight = value.clone();
        let event = match value {
            Some(value) => Preview::Highlight(value),
            None => Preview::NoCandidate,
        };
        let core = self.core.clone();
        window.defer(cx, move |window, cx| {
            if !core.done.get() {
                on_preview(event, window, cx);
            }
        });
    }

    /// Tells the host about a changed input, after the current update.
    fn notify_input(&mut self, query: &str, window: &mut Window, cx: &mut App) {
        if self.last_input == query {
            return;
        }
        self.last_input = query.to_string();
        if self.core.refused.replace(false) {
            self.core.handle().set_status("", cx);
        }
        let Some(on_input) = self.core.on_input.clone() else {
            return;
        };
        let core = self.core.clone();
        let query = query.to_string();
        window.defer(cx, move |window, cx| {
            if !core.done.get() {
                on_input(&query, &core.handle(), window, cx);
            }
        });
    }

    fn input_outcome(&self) -> Outcome {
        let input = if self.query.is_empty() {
            self.core.default.clone().unwrap_or_default()
        } else {
            self.query.clone()
        };
        Outcome::Input(input)
    }
}

impl PickerDelegate for SessionDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "minibuffer session"
    }

    fn match_count(&self) -> usize {
        self.len()
    }

    fn selected_index(&self) -> usize {
        self.selected
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) {
        self.selected = ix;
        self.highlight(window, cx);
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        match (&self.core.default, self.core.default_as_placeholder) {
            (Some(default), true) => default.as_str().into(),
            _ => self.core.prompt.borrow().to_string().into(),
        }
    }

    fn prompt_label(&self, _: &App) -> Option<SharedString> {
        Some(self.core.prompt.borrow().clone())
    }

    fn minibuffer_hints(&self, _: &App) -> Vec<MinibufferHint> {
        self.core
            .hints
            .iter()
            .map(|hint| MinibufferHint {
                action: hint.action.boxed_clone(),
                label: hint.label.clone(),
            })
            .collect()
    }

    fn minibuffer_shows_count(&self) -> bool {
        !self.core.no_candidates
    }

    fn minibuffer_dialog_note(&self, _: &App) -> Option<SharedString> {
        self.core.dialog_note.clone()
    }

    fn minibuffer_dialog_controls(&self, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let controls = self.core.dialog_controls.as_ref()?;
        Some(controls(window, cx))
    }

    fn minibuffer_status(&self, _: &App) -> Option<SharedString> {
        let status = self.core.status.borrow();
        (!status.is_empty()).then(|| status.clone())
    }

    fn no_matches_text(&self, _: &mut Window, _: &mut App) -> Option<SharedString> {
        // With free input, text that matches nothing is a normal thing to type.
        (!self.core.free_input).then(|| "No matches".into())
    }

    fn match_text(&self, ix: usize) -> Option<String> {
        self.candidate(ix)
            .map(|candidate| candidate.primary.to_string())
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        // A new input makes the pass of the previous one stale, whatever it has found.
        self.cancel.cancel();
        self.cancel = Cancel::new();
        self.generation += 1;
        let generation = self.generation;
        let keep_selection = self.keep_selection.take();
        if self.history_shown.as_deref() != Some(query.as_str()) {
            self.history_position = None;
            self.history_shown = None;
        }
        self.notify_input(&query, window, cx);
        self.query = query.clone();

        match &self.kind {
            Kind::Fixed(narrower) => {
                if query.trim().is_empty() {
                    self.shown = Shown::All;
                    match keep_selection {
                        Some(ix) => self.selected = ix.min(self.len().saturating_sub(1)),
                        None => self.select_initial(),
                    }
                    self.highlight(window, cx);
                    return Task::ready(());
                }
                let narrower = narrower.clone();
                let cancel = self.cancel.clone();
                let pass = cx.background_spawn(async move {
                    narrower
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .narrow(&query, &cancel)
                });
                cx.spawn_in(window, async move |picker, cx| {
                    let Some(matches) = pass.await else {
                        return;
                    };
                    picker
                        .update_in(cx, |picker, window, cx| {
                            if picker.delegate.generation != generation {
                                return;
                            }
                            let last = matches.len().saturating_sub(1);
                            picker.delegate.shown = Shown::Matches(matches);
                            picker.delegate.selected = keep_selection.map_or(0, |ix| ix.min(last));
                            picker.delegate.highlight(window, cx);
                            cx.notify();
                        })
                        .ok();
                })
            }
            Kind::Dynamic(source) => {
                let mut batches = source(query, self.cancel.clone(), cx);
                self.items.clear();
                self.widths.clear();
                self.shown = Shown::All;
                self.selected = 0;
                self.last_highlight = None;
                cx.spawn_in(window, async move |picker, cx| {
                    while let Some(batch) = batches.next().await {
                        let current = picker.update_in(cx, |picker, window, cx| {
                            if picker.delegate.generation != generation {
                                return false;
                            }
                            picker.delegate.widen(&batch);
                            picker.delegate.items.extend(batch);
                            picker.delegate.highlight(window, cx);
                            cx.notify();
                            true
                        });
                        if !current.unwrap_or(false) {
                            break;
                        }
                    }
                })
            }
        }
    }

    /// A streaming source is never waited for: confirming acts on what is shown.
    fn finalize_update_matches(
        &mut self,
        _: String,
        _: std::time::Duration,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> bool {
        matches!(self.kind, Kind::Dynamic(_))
    }

    fn select_history(
        &mut self,
        direction: Direction,
        query: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        let next = match (direction, self.history_position) {
            (Direction::Up, None) => {
                self.history_saved = query.to_string();
                Some(0)
            }
            (Direction::Up, Some(position)) => Some(position + 1),
            (Direction::Down, Some(0)) => None,
            (Direction::Down, Some(position)) => Some(position - 1),
            (Direction::Down, None) => return None,
        };
        let entry = match next {
            Some(position) => {
                let entry = self.history.get(position)?.to_string();
                self.history_position = Some(position);
                self.history_shown = Some(entry.clone());
                if let Some(on_history_entry) = self.core.on_history_entry.clone() {
                    // Deferred, so that it runs once the picker has put the entry in the input.
                    let core = self.core.clone();
                    let shown = entry.clone();
                    window.defer(cx, move |window, cx| {
                        if !core.done.get() {
                            on_history_entry(&shown, &core.handle(), window, cx);
                        }
                    });
                }
                entry
            }
            None => {
                self.history_position = None;
                self.history_shown = None;
                std::mem::take(&mut self.history_saved)
            }
        };
        Some(entry)
    }

    fn confirm_update_query(
        &mut self,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<String> {
        self.candidate(self.selected)?.descend.clone()
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if self.core.is_multi_pick() {
            let values = self.picked_values();
            if values.is_empty() {
                return;
            }
            let history = (!self.query.is_empty()).then(|| self.query.clone());
            self.core
                .finish(Finish::Multi { values, history }, true, window, cx);
            return;
        }
        let finish = match self.candidate(self.selected) {
            Some(candidate) => Finish::Confirm {
                outcome: Outcome::Candidate(candidate.value.clone()),
                history: Some(if self.query.is_empty() {
                    candidate.primary.to_string()
                } else {
                    self.query.clone()
                }),
            },
            None if self.core.free_input && !self.core.input_on_confirm_input_only => {
                match self.input_finish(cx) {
                    Some(finish) => finish,
                    None => return,
                }
            }
            None => return,
        };
        self.core.finish(finish, true, window, cx);
    }

    fn confirm_input(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if self.core.free_input
            && let Some(finish) = self.input_finish(cx)
        {
            self.core.finish(finish, true, window, cx);
        }
    }

    fn actions_menu(&self, _: &mut Window, _: &mut Context<Picker<Self>>) -> Vec<PickerAction> {
        self.core
            .actions
            .iter()
            .enumerate()
            .map(|(ix, action)| {
                let entry = PickerAction::button(
                    action.label.clone(),
                    RunSessionAction { ix }.boxed_clone(),
                );
                match action.key {
                    Some(key) => entry.key(key),
                    None => entry,
                }
            })
            .collect()
    }

    /// The view ends the session when the picker says it was dismissed.
    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn render_detail(&self, _: &mut Window, cx: &mut Context<Picker<Self>>) -> Option<AnyElement> {
        let text = self.detail_text(cx)?;
        Some(
            v_flex()
                .id("minibuffer-detail")
                .debug_selector(|| "minibuffer-detail".to_string())
                .w_full()
                .px_2()
                .py_1()
                .children(text.lines().map(|line| {
                    Label::new(if line.is_empty() { " " } else { line }.to_string())
                        .buffer_font(cx)
                        .color(Color::Muted)
                        .single_line()
                }))
                .into_any_element(),
        )
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let candidate = self.candidate(ix)?;
        let (highlights, color) = primary_style(candidate);
        let host = workspace::minibuffer_host_styled(
            self.core.host,
            self.core.placement,
            self.core.style,
            cx,
        );
        let in_dialog = host == Some(MinibufferHost::Dialog);
        let icon = candidate.leading_icon.filter(|_| in_dialog).map(|name| {
            Icon::new(name)
                .size(IconSize::XSmall)
                .color(Color::Custom(cx.theme().colors().icon_muted))
        });
        let mark = self
            .core
            .is_multi_pick()
            .then(|| mark_cell(ix, self.is_marked(ix)));
        let columns = self
            .column_texts(candidate)
            .map(|texts| columns_group(texts, candidate, cx));
        if host == Some(MinibufferHost::Strip) {
            return Some(strip_row(ix, selected, candidate, mark, columns));
        }
        let right_aligned = in_dialog && candidate.secondary_right_aligned;
        let secondary = candidate.secondary.clone().map(|secondary| {
            let label = Label::new(secondary)
                .color(Color::Muted)
                .size(LabelSize::Small);
            if right_aligned {
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .debug_selector(|| format!("minibuffer-secondary-{ix}"))
                    .child(label.truncate_start())
                    .into_any_element()
            } else {
                label.into_any_element()
            }
        });
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    h_flex()
                        .gap_2()
                        .when(right_aligned, |row| row.w_full())
                        .children(mark)
                        .children(icon.map(|icon| {
                            div()
                                .debug_selector(|| format!("minibuffer-icon-{ix}"))
                                .child(icon)
                        }))
                        .child(columns.unwrap_or_else(|| {
                            HighlightedLabel::new(candidate.primary.clone(), highlights)
                                .color(color)
                                .into_any_element()
                        }))
                        .children(secondary)
                        .children(candidate.kind.clone().map(|kind| {
                            Label::new(kind).color(Color::Muted).size(LabelSize::Small)
                        })),
                ),
        )
    }
}

impl SessionDelegate {
    /// The answer for the input as typed, or `None` (with the refusal shown) when the session
    /// does not accept it.
    fn input_finish(&self, cx: &mut App) -> Option<Finish> {
        let outcome = self.input_outcome();
        if let (Some(accept), Outcome::Input(input)) = (&self.core.accept, &outcome)
            && let Err(refusal) = accept(input)
        {
            self.core.refused.set(true);
            self.core.handle().set_status(refusal, cx);
            return None;
        }
        let history = match &outcome {
            Outcome::Input(input) if !input.is_empty() => Some(input.clone()),
            _ => None,
        };
        Some(Finish::Confirm { outcome, history })
    }
}

/// The primary text and the cells of a row laid out as columns: each text is already padded to
/// its column, and drawn in the buffer font so that the columns line up.
fn columns_group(texts: Vec<String>, candidate: &Candidate, cx: &App) -> AnyElement {
    let (highlights, color) = primary_style(candidate);
    let mut texts = texts.into_iter();
    let primary = texts.next().unwrap_or_default();
    h_flex()
        .gap_2()
        .child(
            HighlightedLabel::new(primary, highlights)
                .color(color)
                .buffer_font(cx)
                .single_line(),
        )
        .children(texts.map(|text| {
            Label::new(text)
                .color(Color::Muted)
                .buffer_font(cx)
                .single_line()
        }))
        .into_any_element()
}

/// Whether two values are the same candidate's value.
fn same_value(a: &Value, b: &Value) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// The mark column of a multi-pick row: a check in the accent color when the row is marked, and
/// as much room when it is not, so the rows stay aligned.
fn mark_cell(ix: usize, marked: bool) -> AnyElement {
    div()
        .w(rems(1.))
        .flex_none()
        .when(marked, |cell| {
            cell.debug_selector(|| format!("minibuffer-mark-{ix}"))
                .child(
                    Icon::new(IconName::Check)
                        .size(IconSize::XSmall)
                        .color(Color::Accent),
                )
        })
        .into_any_element()
}

/// The gap between the primary text and the secondary text of a strip row.
pub(crate) const STRIP_ROW_GAP: gpui::Pixels = gpui::px(10.);
/// The color and size of the secondary text of a strip row.
pub(crate) const STRIP_SECONDARY_STYLE: (Color, LabelSize) = (Color::Muted, LabelSize::Default);

/// The primary text of a strip row: its matches are semibold, in the accent color (the color a
/// `HighlightedLabel` draws its matches in, from the theme's `text_accent`).
pub(crate) fn strip_primary(candidate: &Candidate) -> HighlightedLabel {
    let (highlights, color) = primary_style(candidate);
    HighlightedLabel::new(candidate.primary.clone(), highlights)
        .color(color)
        .highlight_weight(gpui::FontWeight::SEMIBOLD)
}

/// A row as the strip draws it: the primary text, the secondary text left aligned after it, and
/// the kind at the right edge.
fn strip_row(
    ix: usize,
    selected: bool,
    candidate: &Candidate,
    mark: Option<AnyElement>,
    columns: Option<AnyElement>,
) -> ListItem {
    let (secondary_color, secondary_size) = STRIP_SECONDARY_STYLE;
    ListItem::new(ix)
        .inset(true)
        .spacing(ListItemSpacing::Sparse)
        .toggle_state(selected)
        .child(
            h_flex()
                .w_full()
                .gap(STRIP_ROW_GAP)
                .children(mark)
                .child(div().flex_none().child(match columns {
                    Some(columns) => columns,
                    None => strip_primary(candidate).into_any_element(),
                }))
                .children(candidate.secondary.clone().map(|secondary| {
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .debug_selector(|| format!("minibuffer-strip-secondary-{ix}"))
                        .child(
                            Label::new(secondary)
                                .color(secondary_color)
                                .size(secondary_size)
                                .truncate_start(),
                        )
                }))
                .children(candidate.kind.clone().map(|kind| {
                    div()
                        .ml_auto()
                        .flex_none()
                        .debug_selector(|| format!("minibuffer-strip-kind-{ix}"))
                        .child(Label::new(kind).color(Color::Muted).size(LabelSize::Small))
                })),
        )
}

/// The byte indices of `candidate`'s primary text drawn in the highlight color, and the color of
/// the rest of it. Ranges outside the text or off character boundaries are left out.
fn primary_style(candidate: &Candidate) -> (Vec<usize>, Color) {
    let text = candidate.primary.as_ref();
    let mut indices: Vec<usize> = candidate
        .highlights
        .iter()
        .filter(|range| {
            range.start < range.end
                && range.end <= text.len()
                && text.is_char_boundary(range.start)
                && text.is_char_boundary(range.end)
        })
        .flat_map(|range| {
            text[range.clone()]
                .char_indices()
                .map(move |(offset, _)| range.start + offset)
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    let color = if candidate.dimmed {
        Color::Muted
    } else {
        Color::Default
    };
    (indices, color)
}
