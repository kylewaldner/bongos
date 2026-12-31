//! The notes of the diff surface: the blocks of the notes of the open file, and the editor blocks
//! a note is added or edited in.
//!
//! A note on lines sits in a block under the last line of its range, on its side of the diff (the
//! removed rows of a hunk are the old side). A stale note and a note on the whole pull request sit
//! at the top of the file. The blocks are made again whenever the notes file changes or another
//! file is shown, so a note an agent appends shows up at once.
//!
//! `review: add note` opens an editor block under the line the cursor is on, or under the last line
//! of the selection; `review: add pr note` opens one at the top of the file and `review: edit note`
//! opens one in place of the note nearest to the cursor. Only one editor is open at a time. A save
//! writes through the [`NotesFile`] (one note for an add, one body for an edit); a write that fails
//! shows the error in the editor and keeps its text. A note changed in `notes.md` while it is being
//! edited makes the save fail with a notice, and the text is kept.
//!
//! `review: reply` opens the same kind of editor block under the block of a thread; its `C-c C-c`
//! posts the reply through [`crate::writes::post_with_confirm`] and, once posted, the thread shows
//! the reply in place. Anything short of a post keeps the typed text in the editor.
//!
//! `review: post note` posts the note nearest to the cursor, after a question, as a new thread or
//! a pull request comment, and records its address in the note ([`post_note`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bongos_minibuffer::{ReadKey, read_key, yes_or_no};
use bongos_review_model::{
    Clock, NewNote, NewThread, Note, NoteAnchor, NoteEdit, NoteEditError, NoteRef, NoteState,
    NoteStatus, NotesDoc, SNIPPET_MAX_LINES, Side, Thread, TransitionError, effective_status,
    side_word,
};
use collections::HashSet;
use editor::display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId};
use editor::scroll::Autoscroll;
use editor::{Anchor, MultiBufferSnapshot, SelectionEffects, ToPoint as _};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Subscription, Task, WeakEntity,
    Window,
};
use language::Point;
use multi_buffer::MultiBufferRow;
use settings::Settings as _;
use workspace::{OpenOptions, Workspace};

use crate::actions::{OFF_MESSAGE, show_toast};
use crate::diff::{DiffSurface, Shown};
use crate::note_blocks::{
    NoteBlockData, NoteInputEvent, NoteInputView, heading_of, render_note_block,
};
use crate::surface::{HunkSummary, RevealTarget};
use crate::view::ReviewView;
use crate::writes::PROMPT_HOST;
use crate::writes::{
    Write, WriteOutcome, WritePrepare, WriteTarget, new_thread_write, note_write,
    post_with_confirm, posting_time, reply_title, reply_write, resolve_write,
};
use bongos_review::ReviewSettings;
use bongos_review::notes_file::{NotesFile, NotesFileError, NotesFileEvent};
use bongos_review::store::{PrData, PrSession};

/// What a note being added is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewNoteTarget {
    pub anchor: NoteAnchor,
    pub snippet: Option<Vec<String>>,
}

/// What an editor block does when it is saved.
#[derive(Clone, Debug)]
pub(crate) enum InputKind {
    Add(NewNoteTarget),
    Edit(NoteRef),
    /// A reply to the thread with this id, posted to GitHub.
    Reply(String),
    /// A new thread on a line or a range, posted to GitHub; the body is the typed text.
    NewThread(NewThread),
}

/// The editor block that is open.
pub(crate) struct OpenInput {
    view: Entity<NoteInputView>,
    block: CustomBlockId,
    kind: InputKind,
    _subscription: Subscription,
}

/// What the diff tells its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffEvent {
    /// The note or reply editor closed (saved, posted or cancelled).
    InputClosed,
}

impl EventEmitter<DiffEvent> for DiffSurface {}

/// The notes state of a diff surface.
#[derive(Default)]
pub(crate) struct NotesUi {
    notes: Option<Entity<NotesFile>>,
    blocks: Vec<CustomBlockId>,
    input: Option<OpenInput>,
    author: Option<String>,
    _subscription: Option<Subscription>,
}

/// The author written on the notes of this machine's user: `$USER`, else `me`.
fn default_author() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "me".to_string())
}

/// The rows of the multibuffer by side and buffer line.
struct RowMap {
    right: BTreeMap<u32, MultiBufferRow>,
    left: BTreeMap<u32, MultiBufferRow>,
}

impl RowMap {
    fn new(snapshot: &MultiBufferSnapshot) -> Self {
        let mut map = Self {
            right: BTreeMap::new(),
            left: BTreeMap::new(),
        };
        for info in snapshot.row_infos(MultiBufferRow(0)) {
            let (Some(buffer_row), Some(row)) = (info.buffer_row, info.multibuffer_row) else {
                continue;
            };
            if info.diff_status.is_some_and(|status| status.is_deleted()) {
                map.left.entry(buffer_row).or_insert(row);
            } else {
                map.right.entry(buffer_row).or_insert(row);
            }
        }
        map
    }

    /// The row of the line `line` (from 1) of `side`, or of the nearest line before it that is
    /// shown.
    fn row_at_or_before(&self, side: Side, line: u32) -> Option<MultiBufferRow> {
        let rows = match side {
            Side::Right => &self.right,
            Side::Left => &self.left,
        };
        rows.range(..line).next_back().map(|(_, row)| *row)
    }
}

/// What the cursor is on, as a note sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CursorLines {
    pub side: Side,
    /// The first line, from 1.
    pub line: u32,
    /// The last line of a range, when it is below `line`.
    pub end_line: Option<u32>,
    /// The text of the lines, at most [`SNIPPET_MAX_LINES`] of them.
    pub snippet: Vec<String>,
    /// The row the block goes under.
    pub last_row: MultiBufferRow,
}

fn row_side(snapshot: &MultiBufferSnapshot, row: u32) -> Option<(Side, u32)> {
    let info = snapshot.row_infos(MultiBufferRow(row)).next()?;
    let line = info.buffer_row? + 1;
    let side = if info.diff_status.is_some_and(|status| status.is_deleted()) {
        Side::Left
    } else {
        Side::Right
    };
    Some((side, line))
}

fn row_text(snapshot: &MultiBufferSnapshot, row: u32) -> String {
    let end = Point::new(row, snapshot.line_len(MultiBufferRow(row)));
    snapshot
        .text_for_range(Point::new(row, 0)..end)
        .collect::<String>()
}

/// The lines of the diff between the rows `first` and `last` (inclusive) that are on the side of
/// the first row that has a line.
fn lines_between(snapshot: &MultiBufferSnapshot, first: u32, last: u32) -> Option<CursorLines> {
    let (side, line) = (first..=last).find_map(|row| row_side(snapshot, row))?;
    let mut end_line = line;
    let mut snippet = Vec::new();
    let mut last_row = MultiBufferRow(first);
    for row in first..=last {
        let Some((row_side, row_line)) = row_side(snapshot, row) else {
            continue;
        };
        if row_side != side {
            continue;
        }
        end_line = row_line;
        last_row = MultiBufferRow(row);
        if snippet.len() < SNIPPET_MAX_LINES {
            snippet.push(row_text(snapshot, row));
        }
    }
    Some(CursorLines {
        side,
        line,
        end_line: (end_line > line).then_some(end_line),
        snippet,
        last_row,
    })
}

/// The message a failed save shows.
pub fn describe_error(error: &NotesFileError) -> String {
    match error {
        NotesFileError::Edit(NoteEditError::TargetMismatch { .. })
        | NotesFileError::Edit(NoteEditError::NoSuchNote { .. }) => {
            "This note changed in notes.md while you were editing it. Your text is kept; \
             C-c C-k closes the editor and shows the new note."
                .to_string()
        }
        other => format!("Could not save the note: {other}. Your text is kept."),
    }
}

impl DiffSurface {
    /// Shows the notes of `notes` in the diff, and keeps them in step with the file.
    pub fn set_notes_file(&mut self, notes: Entity<NotesFile>, cx: &mut Context<Self>) {
        self.notes_ui._subscription = Some(cx.subscribe(&notes, |this, _, event, cx| {
            if matches!(event, NotesFileEvent::Changed) {
                this.rebuild_note_blocks(cx);
            }
        }));
        self.notes_ui.notes = Some(notes);
        self.rebuild_note_blocks(cx);
    }

    /// The name written as the author of the notes added here.
    pub fn set_author(&mut self, author: impl Into<String>) {
        self.notes_ui.author = Some(author.into());
    }

    pub fn notes_file(&self) -> Option<&Entity<NotesFile>> {
        self.notes_ui.notes.as_ref()
    }

    /// How many note blocks are in the diff now (not counting an editor block).
    pub fn note_block_count(&self) -> usize {
        self.notes_ui.blocks.len()
    }

    /// Whether a note or reply editor is open: the diff must not be rebuilt under it.
    pub fn has_open_input(&self) -> bool {
        self.notes_ui.input.is_some()
    }

    /// The editor block that is open, if any.
    pub fn note_input(&self) -> Option<&Entity<NoteInputView>> {
        self.notes_ui.input.as_ref().map(|input| &input.view)
    }

    /// Removes the note blocks and the open editor block; the excerpts they sit in go away.
    pub(crate) fn drop_note_blocks(&mut self, cx: &mut Context<Self>) {
        let mut ids: HashSet<CustomBlockId> = self.notes_ui.blocks.drain(..).collect();
        if let Some(input) = self.notes_ui.input.take() {
            ids.insert(input.block);
        }
        if !ids.is_empty() {
            let rhs = self.editor.read(cx).rhs_editor().clone();
            rhs.update(cx, |editor, cx| editor.remove_blocks(ids, None, cx));
        }
    }

    fn top_anchor(&self, cx: &Context<Self>) -> Anchor {
        self.multibuffer
            .read(cx)
            .snapshot(cx)
            .anchor_before(Point::zero())
    }

    fn placement_of(
        &self,
        anchor: &NoteAnchor,
        stale: bool,
        snapshot: &MultiBufferSnapshot,
        rows: &RowMap,
        cx: &Context<Self>,
    ) -> Option<BlockPlacement<Anchor>> {
        let top = || BlockPlacement::Above(self.top_anchor(cx));
        match anchor {
            NoteAnchor::Pr => Some(top()),
            NoteAnchor::Line {
                path,
                line,
                end_line,
                side,
                ..
            } => {
                if Some(path.as_str()) != self.path.as_deref() {
                    return None;
                }
                if stale {
                    return Some(top());
                }
                let last = end_line.unwrap_or(*line);
                Some(match rows.row_at_or_before(*side, last) {
                    Some(row) => {
                        let end = Point::new(row.0, snapshot.line_len(row));
                        BlockPlacement::Below(snapshot.anchor_after(end))
                    }
                    None => top(),
                })
            }
        }
    }

    /// Makes the blocks of the notes of the open file again.
    pub(crate) fn rebuild_note_blocks(&mut self, cx: &mut Context<Self>) {
        let old: HashSet<CustomBlockId> = self.notes_ui.blocks.drain(..).collect();
        let rhs = self.editor.read(cx).rhs_editor().clone();
        if !old.is_empty() {
            rhs.update(cx, |editor, cx| editor.remove_blocks(old, None, cx));
        }
        if !matches!(self.shown, Shown::Diff) {
            return;
        }
        let Some(notes) = self.notes_ui.notes.clone() else {
            return;
        };
        let doc = notes.read(cx).doc();
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let rows = RowMap::new(&snapshot);
        // The note being edited has no block meanwhile; it is found by its identity, not by its
        // position in the list.
        let editing = match self.notes_ui.input.as_ref().map(|input| &input.kind) {
            Some(InputKind::Edit(target)) => Some(target.clone()),
            _ => None,
        };
        let mut blocks = Vec::new();
        for (index, note) in doc.notes().iter().enumerate() {
            if editing.is_some() && doc.note_ref(index) == editing {
                continue;
            }
            let stale = effective_status(note) == NoteStatus::Stale;
            let Some(placement) = self.placement_of(note.anchor(), stale, &snapshot, &rows, cx)
            else {
                continue;
            };
            let data = NoteBlockData::from_note(index, note);
            blocks.push(BlockProperties {
                placement,
                height: Some(data.height()),
                style: BlockStyle::Flex,
                priority: 0,
                render: Arc::new(move |cx| render_note_block(&data, cx)),
            });
        }
        if blocks.is_empty() {
            return;
        }
        self.notes_ui.blocks = rhs.update(cx, |editor, cx| editor.insert_blocks(blocks, None, cx));
    }

    /// The lines the selection (or the cursor) covers, on the side of its first line.
    pub(crate) fn cursor_lines(&self, cx: &mut Context<Self>) -> Option<CursorLines> {
        let rhs = self.editor.read(cx).rhs_editor().clone();
        let (snapshot, head, tail) = rhs.update(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let selection = editor.selections.newest_anchor();
            let head = selection.head().to_point(&snapshot);
            let tail = selection.tail().to_point(&snapshot);
            (snapshot, head, tail)
        });
        let (start, end) = if head <= tail {
            (head, tail)
        } else {
            (tail, head)
        };
        let mut last = end.row;
        if end.column == 0 && end.row > start.row {
            last -= 1;
        }
        lines_between(&snapshot, start.row, last)
    }

    /// `review: add note`: opens an editor block under the cursor line (or the last line of the
    /// selection). Gives whether one opened; with an editor already open (an add or an edit) it
    /// only moves the focus back to that editor and gives `false`.
    pub fn add_note(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        if self.refocus_open_input(window, cx) {
            return false;
        }
        let (Some(path), Some(sha)) = (self.path.clone(), self.head_sha(cx)) else {
            return false;
        };
        let Some(lines) = self.cursor_lines(cx) else {
            return false;
        };
        let anchor = NoteAnchor::Line {
            path: path.clone(),
            line: lines.line,
            end_line: lines.end_line,
            side: lines.side,
            sha,
        };
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let end = Point::new(lines.last_row.0, snapshot.line_len(lines.last_row));
        let placement = BlockPlacement::Below(snapshot.anchor_after(end));
        let range = match lines.end_line {
            Some(end) => format!("{}-{end}", lines.line),
            None => lines.line.to_string(),
        };
        let title = format!("new note on {path}:{range} ({})", side_word(lines.side));
        let target = NewNoteTarget {
            anchor,
            snippet: Some(lines.snippet),
        };
        self.open_input(InputKind::Add(target), title, "", placement, window, cx);
        true
    }

    /// `review: add pr note`: opens an editor block at the top of the file for a note on the whole
    /// pull request. Gives whether one opened; with an editor already open it only moves the focus
    /// back to that editor and gives `false`.
    pub fn add_pr_note(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        if self.refocus_open_input(window, cx) {
            return false;
        }
        let placement = BlockPlacement::Above(self.top_anchor(cx));
        let target = NewNoteTarget {
            anchor: NoteAnchor::Pr,
            snippet: None,
        };
        self.open_input(
            InputKind::Add(target),
            "new note on the pull request".to_string(),
            "",
            placement,
            window,
            cx,
        );
        true
    }

    /// `review: edit note`: opens an editor block holding the body of the note nearest to the
    /// cursor, in place of the note's block. A posted or posting note is not edited. Gives whether
    /// an editor opened.
    pub fn edit_note(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        if self.refocus_open_input(window, cx) {
            return false;
        }
        let Some(notes) = self.notes_ui.notes.clone() else {
            return false;
        };
        let doc = notes.read(cx).doc();
        let Some(index) = self.note_near_cursor(&doc, true, cx) else {
            return false;
        };
        let (Some(note), Some(target)) = (doc.note(index), doc.note_ref(index)) else {
            return false;
        };
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let rows = RowMap::new(&snapshot);
        let stale = effective_status(note) == NoteStatus::Stale;
        let Some(placement) = self.placement_of(note.anchor(), stale, &snapshot, &rows, cx) else {
            return false;
        };
        let title = match note.anchor() {
            NoteAnchor::Pr => "edit the note on the pull request".to_string(),
            anchor => format!("edit note on {anchor}"),
        };
        self.open_input(
            InputKind::Edit(target),
            title,
            note.body(),
            placement,
            window,
            cx,
        );
        true
    }

    /// The index in `doc` of the note nearest to the cursor among the notes shown with the open
    /// file (its line notes and the pull request notes): a line note whose range holds the cursor
    /// line first, then by distance in lines on the cursor's side, then the pull request notes.
    /// `editable` leaves out the posted and posting notes.
    fn note_near_cursor(
        &self,
        doc: &NotesDoc,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let cursor = self.cursor_lines(cx);
        let mut best: Option<(u32, usize)> = None;
        for (index, note) in doc.notes().iter().enumerate() {
            let status = effective_status(note);
            if editable && matches!(status, NoteStatus::Posted(_) | NoteStatus::Posting(_)) {
                continue;
            }
            let distance = match (note.anchor(), &cursor) {
                (
                    NoteAnchor::Line {
                        path,
                        line,
                        end_line,
                        side,
                        ..
                    },
                    Some(cursor),
                ) if Some(path.as_str()) == self.path.as_deref() => {
                    let last = end_line.unwrap_or(*line);
                    if status == NoteStatus::Stale {
                        // A stale note is shown at the top of the file, not at its old lines.
                        cursor.line.saturating_sub(1)
                    } else if *side != cursor.side {
                        u32::MAX / 2
                    } else if (*line..=last).contains(&cursor.line) {
                        0
                    } else {
                        cursor.line.abs_diff(*line).min(cursor.line.abs_diff(last))
                    }
                }
                (NoteAnchor::Line { path, .. }, _)
                    if Some(path.as_str()) != self.path.as_deref() =>
                {
                    continue;
                }
                _ => u32::MAX / 2,
            };
            if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                best = Some((distance, index));
            }
        }
        best.map(|(_, index)| index)
    }

    /// The note nearest to the cursor, for the commands that act on a note: the notes file, the
    /// note's identity and what it counts as. `editable` leaves out posted and posting notes.
    fn note_at_point(&mut self, editable: bool, cx: &mut Context<Self>) -> Option<NoteAtPoint> {
        if !matches!(self.shown, Shown::Diff) {
            return None;
        }
        let notes = self.notes_ui.notes.clone()?;
        let doc = notes.read(cx).doc();
        let index = self.note_near_cursor(&doc, editable, cx)?;
        let note = doc.note(index)?;
        Some(NoteAtPoint {
            notes,
            target: doc.note_ref(index)?,
            status: effective_status(note),
            heading: note.heading().to_string(),
        })
    }

    /// The note `e` is on when it is stale, with the anchor of the lines at the cursor (none when
    /// the cursor is on no line). `None` for any other note, or while an editor is open.
    fn stale_note_at_point(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(NoteAtPoint, Option<NoteAnchor>)> {
        if self.notes_ui.input.is_some() {
            return None;
        }
        let found = self.note_at_point(true, cx)?;
        if found.status != NoteStatus::Stale {
            return None;
        }
        let anchor = self.anchor_at_point(cx);
        Some((found, anchor))
    }

    /// The anchor of the lines at the cursor, at the head the view shows.
    fn anchor_at_point(&mut self, cx: &mut Context<Self>) -> Option<NoteAnchor> {
        let path = self.path.clone()?;
        let sha = self.head_sha(cx)?;
        let lines = self.cursor_lines(cx)?;
        Some(NoteAnchor::Line {
            path,
            line: lines.line,
            end_line: lines.end_line,
            side: lines.side,
            sha,
        })
    }

    /// The row of the multibuffer a note's block sits under: the top for a note on the pull
    /// request or a stale one, none for a note on another file.
    fn note_row(&self, note: &Note, rows: &RowMap) -> Option<u32> {
        match note.anchor() {
            NoteAnchor::Pr => Some(0),
            NoteAnchor::Line {
                path,
                line,
                end_line,
                side,
                ..
            } => {
                if Some(path.as_str()) != self.path.as_deref() {
                    return None;
                }
                if effective_status(note) == NoteStatus::Stale {
                    return Some(0);
                }
                let last = end_line.unwrap_or(*line);
                Some(rows.row_at_or_before(*side, last).map_or(0, |row| row.0))
            }
        }
    }

    /// `review: next note` and `review: previous note` inside the shown file: moves the cursor
    /// `delta` note blocks on (back when negative), or to the last one that is there. Gives
    /// whether the cursor moved; it does not wrap.
    pub(crate) fn step_note(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        let Some(notes) = self.notes_ui.notes.clone() else {
            return false;
        };
        let doc = notes.read(cx).doc();
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let rows = RowMap::new(&snapshot);
        let mut stops: Vec<u32> = doc
            .notes()
            .iter()
            .filter_map(|note| self.note_row(note, &rows))
            .collect();
        stops.sort_unstable();
        stops.dedup();
        let rhs = self.editor.read(cx).rhs_editor().clone();
        let current = rhs
            .read(cx)
            .selections
            .newest_anchor()
            .head()
            .to_point(&snapshot)
            .row;
        let steps = delta.unsigned_abs().max(1) - 1;
        let target = if delta >= 0 {
            let ahead: Vec<u32> = stops.into_iter().filter(|row| *row > current).collect();
            ahead.get(steps).or(ahead.last()).copied()
        } else {
            let behind: Vec<u32> = stops
                .into_iter()
                .rev()
                .filter(|row| *row < current)
                .collect();
            behind.get(steps).or(behind.last()).copied()
        };
        let Some(row) = target else {
            return false;
        };
        let point = Point::new(row, 0);
        rhs.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| selections.select_ranges([point..point]),
            );
        });
        let handle = gpui::Focusable::focus_handle(rhs.read(cx), cx);
        window.focus(&handle, cx);
        true
    }

    fn head_sha(&self, cx: &Context<Self>) -> Option<String> {
        self.session
            .read(cx)
            .data()
            .map(|data| data.pr.head_oid.clone())
    }

    /// Moves the focus to the open editor block, if there is one. Gives whether there was one.
    fn refocus_open_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(input) = &self.notes_ui.input else {
            return false;
        };
        let handle = gpui::Focusable::focus_handle(input.view.read(cx), cx);
        window.focus(&handle, cx);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn open_input(
        &mut self,
        kind: InputKind,
        title: String,
        text: &str,
        placement: BlockPlacement<Anchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reply = matches!(kind, InputKind::Reply(_));
        let posts = reply || matches!(kind, InputKind::NewThread(_));
        let placeholder = match kind {
            InputKind::Reply(_) => "Type the reply",
            InputKind::NewThread(_) => "Type the comment",
            _ => "Type the note",
        };
        let view = cx.new(|cx| {
            let mut view = NoteInputView::new(title, text, placeholder, window, cx);
            if posts {
                view.set_save_label("post");
            }
            view
        });
        let height = view.read(cx).height(cx);
        let render_view = view.clone();
        let properties = BlockProperties {
            placement,
            height: Some(height),
            style: BlockStyle::Flex,
            // A reply editor sits under the block of its thread, which has the same placement.
            priority: usize::from(posts),
            render: Arc::new(move |cx| NoteInputView::render_block(&render_view, cx)),
        };
        let rhs = self.editor.read(cx).rhs_editor().clone();
        let ids = rhs.update(cx, |editor, cx| {
            editor.insert_blocks([properties], None, cx)
        });
        let Some(block) = ids.first().copied() else {
            return;
        };
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                NoteInputEvent::Save => this.save_input(window, cx),
                NoteInputEvent::Cancel => this.close_input(window, cx),
                NoteInputEvent::Resized(height) => {
                    if let Some(input) = &this.notes_ui.input {
                        let heights = [(input.block, *height)].into_iter().collect();
                        let rhs = this.editor.read(cx).rhs_editor().clone();
                        rhs.update(cx, |editor, cx| editor.resize_blocks(heights, None, cx));
                    }
                }
            });
        let handle = gpui::Focusable::focus_handle(view.read(cx), cx);
        let editing = matches!(kind, InputKind::Edit(_));
        self.notes_ui.input = Some(OpenInput {
            view,
            block,
            kind,
            _subscription: subscription,
        });
        if editing {
            self.rebuild_note_blocks(cx);
        }
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Closes the editor block without writing, and gives the focus back to the diff.
    pub fn close_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.notes_ui.input.take() else {
            return;
        };
        let rhs = self.editor.read(cx).rhs_editor().clone();
        let ids: HashSet<CustomBlockId> = [input.block].into_iter().collect();
        rhs.update(cx, |editor, cx| editor.remove_blocks(ids, None, cx));
        if matches!(input.kind, InputKind::Edit(_)) {
            self.rebuild_note_blocks(cx);
        }
        let handle = gpui::Focusable::focus_handle(self, cx);
        window.focus(&handle, cx);
        cx.emit(DiffEvent::InputClosed);
        cx.notify();
    }

    /// Writes the typed text through the notes file: one new note for an add, the body of the
    /// note for an edit. On an error the editor stays open with its text and shows the error.
    pub fn save_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.notes_ui.input else {
            return;
        };
        if let InputKind::Reply(thread_id) = &input.kind {
            let thread_id = thread_id.clone();
            self.post_reply(thread_id, window, cx);
            return;
        }
        if let InputKind::NewThread(new) = &input.kind {
            let new = new.clone();
            self.post_new_thread(new, window, cx);
            return;
        }
        let view = input.view.clone();
        if view.read(cx).is_saving() {
            return;
        }
        let text = view.read(cx).text(cx);
        if text.trim().is_empty() {
            view.update(cx, |view, cx| {
                view.set_error(
                    Some("The note is empty. Type something, or C-c C-k to cancel.".into()),
                    cx,
                )
            });
            return;
        }
        let Some(notes) = self.notes_ui.notes.clone() else {
            view.update(cx, |view, cx| {
                view.set_error(Some("There is no notes file to write to.".into()), cx)
            });
            return;
        };
        let edit = match &input.kind {
            InputKind::Add(target) => NoteEdit::Add(NewNote {
                author: self.notes_ui.author.clone().unwrap_or_else(default_author),
                heading: heading_of(&text),
                anchor: target.anchor.clone(),
                snippet: target.snippet.clone(),
                state: Some(NoteState::Draft),
                body: text,
            }),
            InputKind::Edit(target) => NoteEdit::SetBody {
                target: target.clone(),
                body: text,
            },
            InputKind::Reply(_) | InputKind::NewThread(_) => return,
        };
        view.update(cx, |view, cx| {
            view.set_error(None, cx);
            view.set_saving(true, cx);
        });
        let written = notes.update(cx, |notes, cx| notes.apply(edit, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = written.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.close_input(window, cx),
                Err(error) => view.update(cx, |view, cx| {
                    view.set_saving(false, cx);
                    view.set_error(Some(describe_error(&error)), cx);
                }),
            })
            .ok();
        })
        .detach();
    }

    /// `review: reply`: opens an editor block under the block of the thread `thread_id`. Gives
    /// whether one opened; with an editor already open it only moves the focus back to it.
    pub fn open_reply(
        &mut self,
        thread_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        if self.refocus_open_input(window, cx) {
            return false;
        }
        let Some(placement) = self.thread_spots.get(thread_id).cloned() else {
            return false;
        };
        let Some(thread) = self.thread(thread_id, cx) else {
            return false;
        };
        let title = reply_title(&thread);
        self.open_input(
            InputKind::Reply(thread_id.to_string()),
            title,
            "",
            placement,
            window,
            cx,
        );
        true
    }

    /// The thread `thread_id` of the session's copy.
    fn thread(&self, thread_id: &str, cx: &App) -> Option<Thread> {
        self.session
            .read(cx)
            .data()?
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .cloned()
    }

    /// Posts the typed reply through [`post_with_confirm`]. Whatever happens short of a post, the
    /// editor keeps its text; a refusal or a failure shows in it.
    fn post_reply(&mut self, thread_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.note_input().cloned() else {
            return;
        };
        let text = view.read(cx).text(cx);
        if text.trim().is_empty() {
            show_in_input(
                &view,
                "The reply is empty. Type something, or C-c C-k to cancel.",
                cx,
            );
            return;
        }
        let Some(thread) = self.thread(&thread_id, cx) else {
            show_in_input(
                &view,
                "This thread is no longer on the pull request. Your text is kept.",
                cx,
            );
            return;
        };
        let key = self.session.read(cx).key().clone();
        let write = reply_write(key, thread, text);
        self.post_typed(view, write, window, cx, |session, thread, cx| {
            session.replace_thread(thread, cx);
        });
    }

    /// Sends the typed text of the editor `view` as `write`, through [`post_with_confirm`]. Once
    /// posted `apply` updates the session's copy and the editor closes; whatever else happens, the
    /// editor keeps its text and shows the refusal or the failure.
    fn post_typed<T: Send + 'static>(
        &mut self,
        view: Entity<NoteInputView>,
        write: Write<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut PrSession, T, &mut Context<PrSession>) + 'static,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        if !ReviewSettings::get_global(cx).enabled {
            workspace.update(cx, |workspace, cx| {
                show_toast(workspace, OFF_MESSAGE.to_string(), cx)
            });
            show_in_input(&view, OFF_MESSAGE, cx);
            return;
        }
        view.update(cx, |view, cx| view.set_error(None, cx));
        let posted = workspace.update(cx, |workspace, cx| {
            post_with_confirm(write, workspace, window, cx)
        });
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = posted.await;
            this.update_in(cx, |this, window, cx| match outcome {
                WriteOutcome::Posted(value) => {
                    session.update(cx, |session, cx| apply(session, value, cx));
                    if this.note_input() == Some(&view) {
                        this.close_input(window, cx);
                    }
                }
                WriteOutcome::Declined => {}
                WriteOutcome::Refused(message)
                | WriteOutcome::Failed(message)
                | WriteOutcome::Unknown(message) => show_in_input(&view, &message, cx),
            })
            .ok();
        })
        .detach();
    }

    /// `review: new thread`: opens an editor block under the cursor line (or the last line of the
    /// selection), on either side of the diff. Gives whether one opened; with an editor already
    /// open it only moves the focus back to that editor and gives `false`. The thread is started
    /// on GitHub from that editor, after a question.
    pub fn open_new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.shown, Shown::Diff) {
            return false;
        }
        if self.refocus_open_input(window, cx) {
            return false;
        }
        let (Some(path), Some(commit)) = (self.path.clone(), self.head_sha(cx)) else {
            return false;
        };
        let Some(lines) = self.cursor_lines(cx) else {
            return false;
        };
        // A single line has no start line; a range ends at `line`.
        let (start_line, line) = match lines.end_line {
            Some(end) => (Some(lines.line), end),
            None => (None, lines.line),
        };
        let range = match start_line {
            Some(start) => format!("{start}-{line}"),
            None => line.to_string(),
        };
        let title = format!("new thread on {path}:{range} ({})", side_word(lines.side));
        let new = NewThread {
            commit,
            path,
            line,
            side: lines.side,
            start_line,
            body: String::new(),
        };
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let end = Point::new(lines.last_row.0, snapshot.line_len(lines.last_row));
        let placement = BlockPlacement::Below(snapshot.anchor_after(end));
        self.open_input(InputKind::NewThread(new), title, "", placement, window, cx);
        true
    }

    /// Posts the typed text as a new thread through [`post_with_confirm`]. Whatever happens short
    /// of a post, the editor keeps its text.
    fn post_new_thread(&mut self, new: NewThread, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.note_input().cloned() else {
            return;
        };
        let body = view.read(cx).text(cx);
        if body.trim().is_empty() {
            show_in_input(
                &view,
                "The comment is empty. Type something, or C-c C-k to cancel.",
                cx,
            );
            return;
        }
        // The lines were read at the head the editor opened on; a refresh since then may have
        // moved them, so the thread is not sent against another commit.
        if self.head_sha(cx).as_deref() != Some(new.commit.as_str()) {
            show_in_input(&view, HEAD_MOVED, cx);
            return;
        }
        if let Some(start) = new.start_line {
            let hunks = self.hunks(&new.path);
            if region_crosses_hunks(&hunks, new.side, start, new.line) {
                show_in_input(&view, CROSSES_HUNKS, cx);
                return;
            }
        }
        let known: Vec<String> = self
            .session
            .read(cx)
            .data()
            .map(|data| {
                data.threads
                    .iter()
                    .map(|thread| thread.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let key = self.session.read(cx).key().clone();
        let write = new_thread_write(key, NewThread { body, ..new }, known);
        self.post_typed(view, write, window, cx, |session, thread, cx| {
            if let Some(thread) = thread {
                session.add_thread(thread, cx);
            }
        });
    }

    /// `review: resolve thread` (`resolved` true) and `review: unresolve thread`: asks, then sets
    /// the state of the thread `thread_id` on GitHub once, and shows it in place. A refusal or a
    /// failure shows in a toast; nothing is typed, so nothing needs keeping. The question opens
    /// once the action that ran this is done, since it updates the workspace.
    pub fn set_thread_resolved(
        &mut self,
        thread_id: &str,
        resolved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread_id = thread_id.to_string();
        cx.defer_in(window, move |this, window, cx| {
            this.resolve_now(&thread_id, resolved, window, cx)
        });
    }

    fn resolve_now(
        &mut self,
        thread_id: &str,
        resolved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(thread) = self.thread(thread_id, cx) else {
            return;
        };
        let key = self.session.read(cx).key().clone();
        let write = resolve_write(key, thread, resolved);
        let posted = workspace.update(cx, |workspace, cx| {
            post_with_confirm(write, workspace, window, cx)
        });
        let session = self.session.clone();
        cx.spawn_in(window, async move |_, cx| {
            let message = match posted.await {
                WriteOutcome::Posted(thread) => {
                    session.update(cx, |session, cx| session.replace_thread(thread, cx));
                    return;
                }
                WriteOutcome::Declined => return,
                WriteOutcome::Refused(message)
                | WriteOutcome::Failed(message)
                | WriteOutcome::Unknown(message) => message,
            };
            // The text of a write is only kept when one was typed.
            let message = message.replace(" Your text is kept.", "");
            workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx));
        })
        .detach();
    }
}

/// Shows `message` in the editor block `view`, which keeps its text.
fn show_in_input(view: &Entity<NoteInputView>, message: &str, cx: &mut Context<DiffSurface>) {
    view.update(cx, |view, cx| view.set_error(Some(message.to_string()), cx));
}

/// What `review: post note` says about an empty note.
pub const NOTHING_TO_POST: &str = "This note is empty: nothing to post.";

/// Why the note `note` cannot be posted now, if it cannot; checked before any question. `data`
/// is the copy of the pull request the view shows. Only a draft or checked note with a body is
/// posted, and a line note only while its file is in the diff at the head it was written for.
pub(crate) fn post_refusal(note: &Note, data: Option<&PrData>) -> Option<String> {
    let re_anchor = |why: &str| {
        format!("Nothing was posted: {why}; re-anchor first (`e` on the note). Your note is kept.")
    };
    match effective_status(note) {
        NoteStatus::Draft | NoteStatus::Checked => {}
        NoteStatus::Posted(url) => {
            return Some(format!(
                "This note is already posted ({url}); it is not posted twice."
            ));
        }
        NoteStatus::Posting(_) => {
            return Some(
                "This note is being posted; wait for it to finish, or run `review: refresh`."
                    .to_string(),
            );
        }
        NoteStatus::Stale => return Some(re_anchor("this note's lines left the diff")),
        NoteStatus::Discarded => {
            return Some("This note is discarded: nothing to post.".to_string());
        }
    }
    if note.body().trim().is_empty() {
        return Some(NOTHING_TO_POST.to_string());
    }
    let NoteAnchor::Line {
        path, side, sha, ..
    } = note.anchor()
    else {
        return None;
    };
    let Some(data) = data else {
        return Some(
            "Nothing was posted: the pull request is not loaded yet; run `review: refresh` first."
                .to_string(),
        );
    };
    let in_diff = data
        .files
        .iter()
        .any(|file| file.path == *path || file.old_path.as_deref() == Some(path.as_str()));
    if !in_diff {
        return Some(re_anchor("this note's file is no longer in the diff"));
    }
    if *side == Side::Right && *sha != data.pr.head_oid {
        return Some(re_anchor("this note was written on an older commit"));
    }
    None
}

/// A post of a note, ready for its question: the write, and what its end writes in.
pub(crate) struct NotePost {
    write: Write<String>,
    notes: Entity<NotesFile>,
    /// The id the note was marked `posting` under, and the mark's time, once marked.
    marked: Arc<Mutex<Option<(String, String)>>>,
}

impl DiffSurface {
    /// The post of the note nearest to the cursor, or why there is none. `None` when the diff
    /// does not show a file, so there is nothing to say. The note is not marked yet: the write's
    /// [`Write::prepare`] marks it `posting <time>` (time from `clock`) once `y` was answered.
    pub(crate) fn note_post(
        &mut self,
        clock: Arc<dyn Clock>,
        cx: &mut Context<Self>,
    ) -> Option<Result<NotePost, String>> {
        if !ReviewSettings::get_global(cx).enabled {
            return Some(Err(OFF_MESSAGE.to_string()));
        }
        if !matches!(self.shown, Shown::Diff) {
            return None;
        }
        let Some(notes) = self.notes_ui.notes.clone() else {
            return Some(Err(
                "There is no notes file, so there is no note to post.".to_string()
            ));
        };
        let doc = notes.read(cx).doc();
        let Some(index) = self.note_near_cursor(&doc, false, cx) else {
            return Some(Err("There is no note here to post.".to_string()));
        };
        note_post_at(notes, index, &self.session, clock, cx)
    }
}

/// The post of the note at `index` of `notes`, a note of the pull request of `session`, or why
/// it cannot be posted now (checked before any question). `None` when there is no note at
/// `index`. The note is not marked yet: the write's [`Write::prepare`] marks it `posting <time>`
/// (time from `clock`) once `y` was answered. Draft and checked notes are posted alike.
pub(crate) fn note_post_at(
    notes: Entity<NotesFile>,
    index: usize,
    session: &Entity<PrSession>,
    clock: Arc<dyn Clock>,
    cx: &App,
) -> Option<Result<NotePost, String>> {
    {
        let doc = notes.read(cx).doc();
        let (note, note_ref) = (doc.note(index)?, doc.note_ref(index)?);
        let data = session.read(cx).data();
        if let Some(reason) = post_refusal(note, data.as_deref()) {
            return Some(Err(reason));
        }
        let key = session.read(cx).key().clone();
        let name = match note.id() {
            Some(id) => id.to_string(),
            None => format!("#{index} {}", note.heading()),
        };
        let commit = data
            .map(|data| data.pr.head_oid.clone())
            .unwrap_or_default();
        let marked: Arc<Mutex<Option<(String, String)>>> = Arc::default();
        let prepare: WritePrepare = Box::new({
            let notes = notes.clone();
            let marked = marked.clone();
            move |cx: &mut App| {
                let time = posting_time(clock.now());
                let written = notes.update(cx, |notes, cx| {
                    notes.begin_posting(note_ref, time.clone(), cx)
                });
                cx.spawn(async move |_| match written.await {
                    Ok(id) => {
                        *lock(&marked) = Some((id, time));
                        Ok(())
                    }
                    Err(NotesFileError::Edit(
                        NoteEditError::TargetMismatch { .. } | NoteEditError::NoSuchNote { .. },
                    )) => Err(
                        "Nothing was posted: the note changed in notes.md since the \
                               command; run `review: post note` again."
                            .to_string(),
                    ),
                    Err(error) => Err(format!(
                        "Nothing was posted: the note could not be marked as posting ({error})."
                    )),
                })
            }
        });
        let write = note_write(
            WriteTarget::note(key, &name),
            note.anchor().clone(),
            commit,
            note.body().to_string(),
            prepare,
        );
        Some(Ok(NotePost {
            write,
            notes,
            marked,
        }))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `review: post note` on the diff `diff` of the active Review tab: posts the note nearest to the
/// cursor through [`post_with_confirm`], as a new thread on its lines at the head the view shows,
/// or as a comment on the pull request for a pull request note. Only this command, run by the
/// user, posts a note; no other command sends a draft. Refusals, failures and the address of a
/// post are shown as toasts:
///
/// - A note that cannot be posted ([`post_refusal`]) is refused before the question, as is every
///   write while the GitHub CLI is not ready.
/// - On `y` the note is marked `posting <time>` (time from `clock`), then posted once, its body
///   unchanged.
/// - Success writes `posted <url>`. A failure, or an outcome GitHub could not confirm, returns the
///   note to draft and says why. A crash in between leaves `posting`, which the next refresh
///   settles.
pub(crate) fn post_note(
    workspace: &mut Workspace,
    diff: &Entity<DiffSurface>,
    clock: Arc<dyn Clock>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let post = match diff.update(cx, |diff, cx| diff.note_post(clock, cx)) {
        None => return,
        Some(Err(reason)) => {
            show_toast(workspace, reason, cx);
            return;
        }
        Some(Ok(post)) => post,
    };
    post_prepared(post, workspace, window, cx).detach();
}

/// Asks the question of `post` and, on `y`, posts it once and records the outcome in the note,
/// as [`post_note`] describes; refusals, failures and the address are shown as toasts. The task
/// ends once the note was updated.
pub(crate) fn post_prepared(
    post: NotePost,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<()> {
    let NotePost {
        write,
        notes,
        marked,
    } = post;
    let posted = post_with_confirm(write, workspace, window, cx);
    cx.spawn(async move |workspace, cx| {
        let outcome = posted.await;
        let show = |message: String, cx: &mut AsyncApp| {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                .ok();
        };
        let mark = lock(&marked).take();
        let Some((id, time)) = mark else {
            // The note was never marked, so nothing was sent: declined, refused or not marked.
            match outcome {
                WriteOutcome::Declined => {}
                WriteOutcome::Refused(message)
                | WriteOutcome::Failed(message)
                | WriteOutcome::Unknown(message) => show(message, cx),
                WriteOutcome::Posted(url) => {
                    log::error!("a note was posted without its posting mark: {url}");
                }
            }
            return;
        };
        let (state, message) = match outcome {
            WriteOutcome::Posted(url) => {
                let message = format!("Posted the note: {url}");
                (NoteState::Posted(url), message)
            }
            WriteOutcome::Failed(message)
            | WriteOutcome::Unknown(message)
            | WriteOutcome::Refused(message) => (
                NoteState::Draft,
                format!("{message} The note is a draft again."),
            ),
            WriteOutcome::Declined => (NoteState::Draft, String::new()),
        };
        let posted_url = match &state {
            NoteState::Posted(url) => Some(url.clone()),
            _ => None,
        };
        let written = notes.update(cx, |notes, cx| notes.finish_posting(id, time, state, cx));
        let message = match (written.await, posted_url) {
            (Ok(_), _) => message,
            (Err(error), Some(url)) => format!(
                "Posted the note ({url}), but notes.md could not record it ({error}); the next \
                 refresh records it."
            ),
            (Err(error), None) => format!(
                "{message} notes.md could not be updated ({error}); the next refresh returns the \
                 note to draft."
            ),
        };
        if !message.is_empty() {
            show(message, cx);
        }
    })
}

/// The note a local command acts on: the nearest to the cursor.
pub(crate) struct NoteAtPoint {
    notes: Entity<NotesFile>,
    target: NoteRef,
    status: NoteStatus,
    heading: String,
}

/// Waits for a write of the notes file and shows `ok` of its result as a toast (none when it is
/// empty), or the error.
fn report<T: 'static>(
    workspace: WeakEntity<Workspace>,
    written: Task<Result<T, NotesFileError>>,
    ok: impl FnOnce(T) -> String + 'static,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let message = match written.await {
            Ok(value) => ok(value),
            Err(error) => format!("Could not update notes.md: {error}. Nothing was changed."),
        };
        if !message.is_empty() {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                .ok();
        }
    })
    .detach();
}

/// `review: delete note`: discards the note nearest to the cursor (its text shows struck
/// through). On a note that is already discarded it asks first and then removes the note from
/// the notes file. A note being posted or already posted is refused.
pub(crate) fn delete_note(
    workspace: &mut Workspace,
    diff: &Entity<DiffSurface>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(found) = diff.update(cx, |diff, cx| diff.note_at_point(false, cx)) else {
        show_toast(
            workspace,
            "There is no note here to delete.".to_string(),
            cx,
        );
        return;
    };
    let NoteAtPoint {
        notes,
        target,
        status,
        heading,
    } = found;
    let weak = cx.entity().downgrade();
    match status.discard() {
        Ok(_) => {
            let written = notes.update(cx, |notes, cx| {
                notes.apply(
                    NoteEdit::SetState {
                        target,
                        state: NoteState::Discarded,
                    },
                    cx,
                )
            });
            report(weak, written, |()| String::new(), cx);
        }
        Err(TransitionError::AlreadyDiscarded) => {
            let prompt = format!("Remove this discarded note from notes.md? “{heading}” ");
            yes_or_no(
                workspace,
                PROMPT_HOST,
                prompt,
                false,
                move |yes, _window, cx| {
                    if yes {
                        let written = notes
                            .update(cx, |notes, cx| notes.apply(NoteEdit::Remove { target }, cx));
                        report(weak, written, |()| String::new(), cx);
                    }
                },
                window,
                cx,
            );
        }
        Err(error) => show_toast(workspace, format!("Nothing was discarded: {error}."), cx),
    }
}

/// `review: prune notes`: removes every discarded note from the notes file in one write.
pub(crate) fn prune_notes(
    workspace: &mut Workspace,
    diff: &Entity<DiffSurface>,
    cx: &mut Context<Workspace>,
) {
    let Some(notes) = diff.read(cx).notes_file().cloned() else {
        show_toast(
            workspace,
            "There is no notes file to prune.".to_string(),
            cx,
        );
        return;
    };
    let written = notes.update(cx, |notes, cx| notes.prune_discarded(cx));
    let weak = cx.entity().downgrade();
    report(
        weak,
        written,
        |removed| match removed {
            0 => "There are no discarded notes to prune.".to_string(),
            1 => "Pruned 1 discarded note.".to_string(),
            many => format!("Pruned {many} discarded notes."),
        },
        cx,
    );
}

/// `review: open notes file`: opens the notes file of the pull request in an editor.
pub(crate) fn open_notes_file(
    workspace: &mut Workspace,
    diff: &Entity<DiffSurface>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(path) = diff
        .read(cx)
        .notes_file()
        .map(|notes| notes.read(cx).path().to_path_buf())
    else {
        show_toast(workspace, "There is no notes file.".to_string(), cx);
        return;
    };
    let opened = workspace.open_abs_path(path, OpenOptions::default(), window, cx);
    cx.spawn(async move |workspace, cx| {
        if let Err(error) = opened.await {
            let message = format!("Could not open the notes file: {error:#}");
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                .ok();
        }
    })
    .detach();
}

/// What the editor of a new thread says when the pull request moved to another commit since it
/// opened.
pub(crate) const HEAD_MOVED: &str = "The pull request moved to a newer commit since this editor opened, so its lines may have changed. Your text is kept: C-c C-k, refresh, and start the thread again.";

/// What the editor of a new thread says when its lines are in more than one hunk, which GitHub
/// rejects (a 422) for a thread on a range of lines.
pub(crate) const CROSSES_HUNKS: &str = "GitHub takes a thread on several lines only inside one hunk, and these lines cross hunks. Your text is kept: select lines inside one hunk (or one line) and start the thread again.";

/// Unchanged lines GitHub shows around a change; changes closer than twice this share a hunk.
const HUNK_CONTEXT: u32 = 3;

/// Whether the lines `start..=end` of `side` are not all inside one hunk as GitHub shows it: a
/// hunk is a run of changes with at most `2 * HUNK_CONTEXT` unchanged lines between them, and
/// `HUNK_CONTEXT` lines around it.
pub(crate) fn region_crosses_hunks(
    hunks: &[HunkSummary],
    side: Side,
    start: u32,
    end: u32,
) -> bool {
    let mut ranges: Vec<std::ops::Range<u32>> = hunks
        .iter()
        .map(|hunk| match side {
            Side::Left => hunk.old_range.clone(),
            Side::Right => hunk.new_range.clone(),
        })
        .collect();
    ranges.sort_by_key(|range| range.start);
    let mut groups: Vec<std::ops::Range<u32>> = Vec::new();
    for range in ranges {
        match groups.last_mut() {
            Some(group) if range.start <= group.end + 2 * HUNK_CONTEXT => {
                group.end = group.end.max(range.end);
            }
            _ => groups.push(range),
        }
    }
    let (start, end) = (start.min(end), start.max(end));
    !groups.iter().any(|group| {
        let from = group.start.saturating_sub(HUNK_CONTEXT);
        let to = group.end + HUNK_CONTEXT;
        from <= start && end < to
    })
}

/// `review: edit note`. On a stale note it asks what to do instead: `r` re-anchors the note at the
/// lines at the cursor (at the head the view shows, and a draft again), `p` makes it a note on the
/// pull request, `d` discards it; any other key leaves it. On any other note it opens the editor.
pub(crate) fn edit_note(
    workspace: &mut Workspace,
    diff: &Entity<DiffSurface>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((found, anchor)) = diff.update(cx, |diff, cx| diff.stale_note_at_point(cx)) else {
        diff.update(cx, |diff, cx| diff.edit_note(window, cx));
        return;
    };
    let NoteAtPoint { notes, target, .. } = found;
    let weak = cx.entity().downgrade();
    let prompt = ReadKey::new(
        PROMPT_HOST,
        "This note is stale: its lines left the diff. Re-anchor at point, make it a PR note, or discard? ",
    )
    .key('r', "re-anchor here")
    .key('p', "pr note")
    .key('d', "discard")
    .on_answer(move |key, _window, cx| {
        let written = match key {
            'r' => {
                let Some(anchor) = anchor else {
                    weak.update(cx, |workspace, cx| {
                        show_toast(
                            workspace,
                            "Nothing was changed: the cursor is not on a line of the diff."
                                .to_string(),
                            cx,
                        )
                    })
                    .ok();
                    return;
                };
                notes.update(cx, |notes, cx| notes.move_note(target, anchor, cx))
            }
            'p' => notes.update(cx, |notes, cx| notes.move_note(target, NoteAnchor::Pr, cx)),
            'd' => notes.update(cx, |notes, cx| {
                notes.apply(
                    NoteEdit::SetState {
                        target,
                        state: NoteState::Discarded,
                    },
                    cx,
                )
            }),
            _ => return,
        };
        report(weak, written, |()| String::new(), cx);
    });
    read_key(workspace, prompt, window, cx);
}

impl ReviewView {
    /// `review: next note` and `review: previous note`: moves `delta` note blocks on (back when
    /// negative) in the shown file; from the last one of a file it goes to the first note of the
    /// next file that has one (the last of the previous file going back), which loads.
    pub fn step_note(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(diff) = self.diff().cloned() else {
            return;
        };
        if diff.update(cx, |diff, cx| diff.step_note(delta, window, cx)) {
            return;
        }
        let Some(notes) = self.notes().cloned() else {
            return;
        };
        let doc = notes.read(cx).doc();
        let files = self.pr_files(cx);
        let current = diff
            .read(cx)
            .cursor(cx)
            .map(|(path, _)| path)
            .or_else(|| diff.read(cx).path.clone());
        let position = current
            .as_deref()
            .and_then(|path| files.iter().position(|file| file.path == path));
        let candidates: Vec<&bongos_review_model::PrFile> = match (delta >= 0, position) {
            (true, Some(at)) => files.iter().skip(at + 1).collect(),
            (true, None) => files.iter().collect(),
            (false, Some(at)) => files.iter().take(at).rev().collect(),
            (false, None) => files.iter().rev().collect(),
        };
        for file in candidates {
            let mut places: Vec<(u32, Side, bool)> = doc
                .notes()
                .iter()
                .filter_map(|note| match note.anchor() {
                    NoteAnchor::Line {
                        path, line, side, ..
                    } if *path == file.path => {
                        let stale = effective_status(note) == NoteStatus::Stale;
                        Some((*line, *side, stale))
                    }
                    _ => None,
                })
                .collect();
            places.sort_by_key(|(line, _, _)| *line);
            let place = if delta >= 0 {
                places.first()
            } else {
                places.last()
            };
            let Some(&(line, side, stale)) = place else {
                continue;
            };
            let target = RevealTarget {
                file: file.path.clone(),
                line: (!stale).then_some(line),
                side,
                hunk: None,
            };
            self.reveal(target, window, cx).ok();
            return;
        }
    }
}
