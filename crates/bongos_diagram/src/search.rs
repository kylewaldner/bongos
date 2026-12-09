//! Searching the boxes of a diagram (`diagram: search boxes`). The search runs on the editor's
//! incremental search state machine (`bongos_isearch_model`) and its compiled queries
//! (`bongos_isearch::engine`) over one flattened text with a line for each box: its title, kind,
//! bound path and the text of its note with the newlines folded to spaces. A line-to-box map says
//! which box a match is in, and each match selects its box. The pure part is [`SearchText`] and
//! [`BoxSearch`]; the tab's part (the prompt, accepting and canceling) is in `impl DiagramView`.
//!
//! RET keeps the selection the last match made; C-g, in a search that is not failing, puts the
//! selection back where it was before the search.

use std::any::Any;
use std::collections::HashMap;
use std::ops::Range;

use bongos_diagram_model::{Diagram, nav};
use bongos_isearch::engine::{Engine, InvalidPattern};
use bongos_isearch_model::{AbortOutcome, Direction, Isearch, Request, SearchSpec, prompt};
use bongos_minibuffer::{Session, Source};
use gpui::{App, AppContext as _, Context, Task, Window};
use project::search::SearchQuery;
use workspace::Workspace;

use crate::actions::{SearchBoxes, SearchNext, SearchPrevious, ToggleMinimap, ToggleSearchRegexp};
use crate::notes::note_file;
use crate::select;
use crate::view::DiagramView;

/// The actions of the search the workspace handles, by name: the minibuffer has the focus while
/// the prompt is open, so these cannot be the tab's.
pub const SEARCH_ACTIONS: &[&str] = &[
    "diagram::SearchBoxes",
    "diagram::SearchNext",
    "diagram::SearchPrevious",
    "diagram::ToggleSearchRegexp",
];

/// What stands between the parts of a box's line.
const SEPARATOR: &str = " | ";

/// The text of the boxes, one line each, and which box each line is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchText {
    text: String,
    /// The offset each line starts at and the box it is of.
    lines: Vec<(usize, String)>,
}

impl SearchText {
    /// The lines of the boxes that show in `diagram`, in reading order. `notes` has the text of
    /// each box's note, by box id.
    pub fn build(diagram: &Diagram, notes: &HashMap<String, String>) -> Self {
        let mut text = String::new();
        let mut lines = Vec::new();
        for id in nav::reading_order(diagram) {
            let Some(summary) = select::summary(diagram, &id) else {
                continue;
            };
            let mut parts = vec![summary.title, summary.kind];
            if let Some(path) = diagram
                .nodes
                .iter()
                .find(|node| node.id == id)
                .and_then(|node| node.bongos.as_ref()?.code.as_ref())
                .map(|code| code.path.clone())
            {
                parts.push(path);
            }
            if let Some(note) = notes.get(&id) {
                let folded = note.split_whitespace().collect::<Vec<_>>().join(" ");
                if !folded.is_empty() {
                    parts.push(folded);
                }
            }
            if !lines.is_empty() {
                text.push('\n');
            }
            lines.push((text.len(), id));
            text.push_str(&parts.join(SEPARATOR));
        }
        Self { text, lines }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The box whose line holds the offset `offset`.
    pub fn box_at(&self, offset: usize) -> Option<&str> {
        let after = self.lines.partition_point(|(start, _)| *start <= offset);
        self.lines
            .get(after.checked_sub(1)?)
            .map(|(_, id)| id.as_str())
    }

    /// The range of the line of the box `id`, without its newline.
    pub fn line_of(&self, id: &str) -> Option<Range<usize>> {
        let index = self.lines.iter().position(|(_, line)| line == id)?;
        let start = self.lines[index].0;
        let end = self
            .lines
            .get(index + 1)
            .map_or(self.text.len(), |(next, _)| next - 1);
        Some(start..end)
    }
}

/// The match nearest to `from` in `text`: going forward the first one starting at or after it,
/// going backward the last one ending at or before it. With `wrap` a search that finds none goes
/// on from the other end. The same rule the editor's search follows.
pub fn find(
    text: &str,
    query: &SearchQuery,
    from: usize,
    direction: Direction,
    wrap: bool,
) -> Option<Range<usize>> {
    let matches: Vec<Range<usize>> = query
        .search_str(text)
        .into_iter()
        .filter(|found| found.start < found.end)
        .collect();
    let found = match direction {
        Direction::Forward => matches.iter().find(|found| found.start >= from),
        Direction::Backward => matches.iter().rev().find(|found| found.end <= from),
    };
    let found = found.or_else(|| {
        wrap.then(|| match direction {
            Direction::Forward => matches.first(),
            Direction::Backward => matches.last(),
        })
        .flatten()
    });
    found.cloned()
}

/// How C-g ended the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Aborted {
    /// The search was failing: its failing steps are gone and it goes on, on this box.
    Trimmed(Option<String>),
    /// The search is over; the selection goes back to this box (`None` for no selection).
    Quit(Option<String>),
}

/// One search over the boxes of a diagram, from the first C-s to RET or C-g.
pub struct BoxSearch {
    text: SearchText,
    isearch: Isearch,
    engine: Engine,
    /// The selection before the search.
    before: Option<String>,
    invalid: Option<String>,
}

impl BoxSearch {
    /// A search in `direction` over `text`, starting from the box `selected`.
    pub fn new(
        text: SearchText,
        direction: Direction,
        regexp: bool,
        selected: Option<String>,
    ) -> Self {
        let line = selected.as_deref().and_then(|id| text.line_of(id));
        let origin = match (direction, line) {
            (Direction::Forward, Some(line)) => line.start,
            (Direction::Backward, Some(line)) => line.end,
            (Direction::Forward, None) => 0,
            (Direction::Backward, None) => text.as_str().len(),
        };
        Self {
            isearch: Isearch::new(origin, direction, SearchSpec::new(regexp)),
            text,
            engine: Engine::new(),
            before: selected,
            invalid: None,
        }
    }

    /// The text searched.
    pub fn text(&self) -> &SearchText {
        &self.text
    }

    /// The string searched for.
    pub fn string(&self) -> &str {
        &self.isearch.current().string
    }

    pub fn is_regexp(&self) -> bool {
        self.isearch.spec().regexp
    }

    /// Whether the last string found nothing.
    pub fn is_failing(&self) -> bool {
        self.isearch.current().failing
    }

    /// The box the current match is in.
    pub fn current_box(&self) -> Option<String> {
        let found = self.isearch.current().found.as_ref()?;
        self.text.box_at(found.start).map(str::to_string)
    }

    /// The prompt the search shows: "I-search: ", "Failing regexp I-search: " and so on, with the
    /// regexp's error when it does not compile.
    pub fn prompt(&self) -> String {
        let prompt = prompt(self.isearch.current(), self.isearch.spec());
        match &self.invalid {
            Some(message) => format!("{prompt}[{message}] "),
            None => prompt,
        }
    }

    /// The string was typed or edited. Returns the box the search is on now.
    pub fn set_string(&mut self, string: &str) -> Option<String> {
        let request = self.isearch.set_string(string);
        self.run(request)
    }

    /// C-s (`Forward`) or C-r (`Backward`): the next or previous match.
    pub fn repeat(&mut self, direction: Direction) -> Option<String> {
        let request = self.isearch.repeat(direction, None);
        self.run(request)
    }

    /// Switches between searching for text and for a regexp, and searches again.
    pub fn toggle_regexp(&mut self) -> Option<String> {
        let mut spec = self.isearch.spec().clone();
        spec.regexp = !spec.regexp;
        let request = self.isearch.set_spec(spec);
        self.run(request)
    }

    /// C-g.
    pub fn abort(&mut self) -> Aborted {
        match self.isearch.abort() {
            AbortOutcome::TrimmedFailingSuffix(_) => Aborted::Trimmed(self.current_box()),
            AbortOutcome::Quit => Aborted::Quit(self.before.clone()),
        }
    }

    /// The selection before the search.
    pub fn before(&self) -> Option<&str> {
        self.before.as_deref()
    }

    /// Carries out a request of the state machine over the text at once and returns the box the
    /// search is on.
    fn run(&mut self, request: Request) -> Option<String> {
        self.invalid = None;
        if let Request::Find {
            generation,
            spec,
            from,
            direction,
            wrap,
        } = request
            && !spec.string.is_empty()
        {
            match self.engine.query(&spec) {
                Ok(query) => {
                    let found = find(self.text.as_str(), &query, from, direction, wrap);
                    self.isearch.apply(generation, found);
                }
                Err(InvalidPattern(message)) => {
                    self.invalid = Some(message.lines().next().unwrap_or_default().to_string());
                }
            }
        }
        self.current_box()
    }
}

/// The text of the note of each box of `diagram` whose note file reads, by box id. `named` is the
/// note a box has by the file's convention when it names none. Reads the disk; call it off the
/// main thread.
pub fn read_note_texts(
    task_dir: &std::path::Path,
    diagram: &Diagram,
    named: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut texts = HashMap::new();
    for node in &diagram.nodes {
        let note = node
            .bongos
            .as_ref()
            .and_then(|meta| meta.note.clone())
            .or_else(|| named.get(&node.id).cloned());
        if let Some(note) = note
            && let Some(file) = note_file(task_dir, &note)
            && let Ok(text) = std::fs::read_to_string(file)
        {
            texts.insert(node.id.clone(), text);
        }
    }
    texts
}

impl DiagramView {
    /// Whether a search over the boxes is going on.
    pub fn search_active(&self) -> bool {
        self.search.is_some()
    }

    /// The search going on.
    pub fn search(&self) -> Option<&BoxSearch> {
        self.search.as_ref()
    }

    /// `diagram: search boxes`: reads the notes, then starts a search from the selected box.
    /// Another search going on ends first and keeps its selection.
    pub fn begin_search(
        &mut self,
        direction: Direction,
        regexp: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.search = None;
        let Some(diagram) = self.shown().cloned() else {
            return Task::ready(());
        };
        let named: HashMap<String, String> = self
            .notes()
            .boxes
            .iter()
            .filter_map(|group| Some((group.box_id.clone(), group.notes.first()?.path.clone())))
            .collect();
        let task_dir = self.task_dir().clone();
        let read = cx.background_spawn({
            let diagram = diagram.clone();
            async move { read_note_texts(&task_dir, &diagram, &named) }
        });
        cx.spawn(async move |this, cx| {
            let notes = read.await;
            this.update(cx, |this, cx| {
                let text = SearchText::build(&diagram, &notes);
                this.search = Some(BoxSearch::new(
                    text,
                    direction,
                    regexp,
                    this.selected().map(str::to_string),
                ));
                cx.notify();
            })
            .ok();
        })
    }

    /// Selects the box a search step landed on.
    fn search_select(&mut self, landed: Option<String>, cx: &mut Context<Self>) {
        if landed.is_some() {
            self.select_box(landed, true, cx);
        }
    }

    /// The string of the search changed.
    pub fn search_set_string(&mut self, string: &str, cx: &mut Context<Self>) {
        let landed = self.search.as_mut().and_then(|s| s.set_string(string));
        self.search_select(landed, cx);
    }

    /// C-s (`forward`) or C-r: the next or previous match.
    pub fn search_repeat(&mut self, forward: bool, cx: &mut Context<Self>) {
        let direction = if forward {
            Direction::Forward
        } else {
            Direction::Backward
        };
        let landed = self.search.as_mut().and_then(|s| s.repeat(direction));
        self.search_select(landed, cx);
    }

    /// Switches the search between text and regexp.
    pub fn search_toggle_regexp(&mut self, cx: &mut Context<Self>) {
        let landed = self.search.as_mut().and_then(BoxSearch::toggle_regexp);
        self.search_select(landed, cx);
    }

    /// RET: ends the search and keeps the selection.
    pub fn search_accept(&mut self, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            cx.notify();
        }
    }

    /// C-g as the editor's search takes it: a failing search goes back to its last match and goes
    /// on; otherwise the search ends and the selection is put back. Returns whether it ended.
    pub fn search_abort(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(search) = self.search.as_mut() else {
            return true;
        };
        match search.abort() {
            Aborted::Trimmed(landed) => {
                self.search_select(landed, cx);
                false
            }
            Aborted::Quit(before) => {
                self.search = None;
                self.select_box(before, true, cx);
                true
            }
        }
    }

    /// Ends the search and puts the selection back, whatever state the search is in.
    pub fn search_cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = self.search.take() {
            self.select_box(search.before().map(str::to_string), true, cx);
        }
    }

    /// Opens the prompt of the search in the minibuffer.
    pub fn open_search_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let view = cx.entity().downgrade();
        let session = Session::completing_read("diagram", search.prompt())
            .inline()
            .source(Source::Fixed(Vec::new()))
            .free_input(true)
            .no_history()
            .on_input({
                let view = view.clone();
                move |text, handle, window, cx| {
                    let prompt = view
                        .update(cx, |view, cx| {
                            view.search_set_string(text, cx);
                            view.search.as_ref().map(BoxSearch::prompt)
                        })
                        .ok()
                        .flatten();
                    if let Some(prompt) = prompt {
                        handle.set_prompt(prompt, window, cx);
                    }
                }
            })
            .on_confirm({
                let view = view.clone();
                move |_, _, cx| {
                    view.update(cx, |view, cx| view.search_accept(cx)).ok();
                }
            })
            .on_cancel(move |_, cx| {
                view.update(cx, |view, cx| view.search_cancel(cx)).ok();
            });
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx);
        });
    }
}

/// The diagram tab the search actions work on: the one with a search going on, else the active
/// one.
fn target(workspace: &Workspace, cx: &App) -> Option<gpui::Entity<DiagramView>> {
    workspace
        .items_of_type::<DiagramView>(cx)
        .find(|view| view.read(cx).search_active())
        .or_else(|| {
            workspace
                .active_pane()
                .read(cx)
                .active_item()?
                .downcast::<DiagramView>()
        })
}

/// Runs the search actions (and the minimap's, which need the same tab) for the workspace; false when `action` is not one of them.
pub fn handle(
    workspace: &mut Workspace,
    action: &dyn Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let is_search = action.is::<SearchBoxes>()
        || action.is::<SearchNext>()
        || action.is::<SearchPrevious>()
        || action.is::<ToggleSearchRegexp>()
        || action.is::<ToggleMinimap>();
    if !is_search {
        return false;
    }
    let Some(view) = target(workspace, cx) else {
        crate::actions::show_toast(
            workspace,
            crate::actions::NO_DIAGRAM_MESSAGE.to_string(),
            cx,
        );
        return true;
    };
    if action.is::<SearchBoxes>() {
        view.update(cx, |view, cx| view.start_search_prompt(window, cx));
    } else if action.is::<ToggleMinimap>() {
        view.update(cx, |view, cx| view.toggle_minimap(cx));
    } else {
        view.update(cx, |view, cx| {
            if action.is::<SearchNext>() {
                view.search_repeat(true, cx);
            } else if action.is::<SearchPrevious>() {
                view.search_repeat(false, cx);
            } else {
                view.search_toggle_regexp(cx);
            }
        });
    }
    true
}

impl DiagramView {
    /// `diagram: search boxes`: starts a search and opens its prompt once the notes are read.
    pub fn start_search_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = self.begin_search(Direction::Forward, false, cx);
        cx.spawn_in(window, async move |this, cx| {
            read.await;
            this.update_in(cx, |this, window, cx| this.open_search_prompt(window, cx))
                .ok();
        })
        .detach();
    }
}

/// Registers this part of diagrams.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
