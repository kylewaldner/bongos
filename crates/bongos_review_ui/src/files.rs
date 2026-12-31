//! The files column of the Review tab: the changed files of a pull request as a flat list or a
//! tree of folders. A row has a viewed checkbox, the file's name, its `+N -M` line counts and the
//! number of review threads and of local notes on it.
//!
//! The rows are computed by [`build_rows`], a pure function of the pull request's copy, the notes
//! and the view state, so they are tested without a window. Listing reads nothing but the copy:
//! no blob is read to draw a row. A file is viewed for the blob pair it was marked at, so a mark
//! resets when the file's blobs change; the marks live in the task's view state, which every change
//! here reads again from disk, changes and writes back.
//!
//! The column emits [`FileListEvent::FileChosen`] when a file is confirmed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use bongos_review_model::{NoteAnchor, NotesDoc, OUTDATED_THREADS_ONLY, PrFile, Thread};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    Subscription, Window, div, prelude::*, px, uniform_list,
};
use settings::{ReviewFileList, Settings as _};
use theme::ActiveTheme as _;
use ui::{Checkbox, ToggleState, h_flex, v_flex};

use crate::thread_blocks::{is_outdated_only, outdated_only_files};
use bongos_review::ReviewSettings;
use bongos_review::collapse::CollapsePolicy;
use bongos_review::notes_file::{NotesFile, NotesFileEvent};
use bongos_review::state::{OpenFile, ViewState, ViewStateStore, blob_pair};
use bongos_review::store::{PrSession, PrSessionEvent};

/// The height of a file row, in pixels.
pub const ROW_HEIGHT: f32 = 28.0;
/// The height of the header with the filter, in pixels.
pub const HEADER_HEIGHT: f32 = 34.0;
/// How far each level of the tree indents a row, in pixels.
const INDENT: f32 = 12.0;

/// One file row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    pub file: PrFile,
    /// The last component of the path.
    pub name: String,
    /// The folder of the file with a trailing `/`, or empty at the root. Shown after the name in
    /// the list; the tree shows it as the nesting.
    pub dir: String,
    pub depth: usize,
    pub viewed: bool,
    /// Review threads on the file, in any state.
    pub threads: usize,
    /// Local notes on lines of the file.
    pub notes: usize,
    /// The file left the diff but still has review threads: it is listed for them alone.
    pub outdated_only: bool,
    /// The file changed when the head of the pull request moved (see
    /// [`FileList::set_changed`]).
    pub changed: bool,
}

/// One folder row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirRow {
    /// The full path of the folder.
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub collapsed: bool,
    /// Files under the folder after the filter.
    pub files: usize,
    /// Of those, the viewed ones.
    pub viewed: usize,
}

/// A row of the files column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Dir(DirRow),
    File(FileRow),
}

impl Row {
    /// What identifies the row for the selection: `d:<path>` or `f:<path>`.
    pub fn key(&self) -> String {
        match self {
            Row::Dir(dir) => format!("d:{}", dir.path),
            Row::File(file) => format!("f:{}", file.file.path),
        }
    }

    pub fn depth(&self) -> usize {
        match self {
            Row::Dir(dir) => dir.depth,
            Row::File(file) => file.depth,
        }
    }
}

/// The part of `path` after its last `/`, and the folder before it with its `/`.
fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(slash) => (&path[slash + 1..], &path[..=slash]),
        None => (path, ""),
    }
}

/// Whether `path` matches `filter`: every whitespace-separated word of the filter is a substring
/// of the path, ignoring case. An empty filter matches everything.
pub fn matches_filter(path: &str, filter: &str) -> bool {
    let path = path.to_lowercase();
    filter
        .split_whitespace()
        .all(|word| path.contains(&word.to_lowercase()))
}

/// The number of threads on each path.
pub fn thread_counts(threads: &[Thread]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for thread in threads {
        *counts.entry(thread.path.as_str()).or_default() += 1;
    }
    counts
}

/// The number of notes on lines of each path.
pub fn note_counts(notes: &NotesDoc) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for note in notes.notes() {
        if let NoteAnchor::Line { path, .. } = note.anchor() {
            *counts.entry(path.as_str()).or_default() += 1;
        }
    }
    counts
}

#[derive(Default)]
struct Node {
    dirs: BTreeMap<String, Node>,
    files: Vec<usize>,
}

/// The rows of the column. `files` are the changed files; a file whose path does not match
/// `filter` is left out, and in the tree so is a folder without a matching file. While a filter
/// is set no folder is collapsed.
pub fn build_rows(
    files: &[PrFile],
    threads: &[Thread],
    notes: &NotesDoc,
    state: &ViewState,
    mode: ReviewFileList,
    filter: &str,
    collapsed: &BTreeSet<String>,
) -> Vec<Row> {
    let thread_counts = thread_counts(threads);
    let note_counts = note_counts(notes);
    // A path with threads that is no longer in the diff is listed too, marked as such.
    let extra = outdated_only_files(files, threads);
    let merged: Vec<PrFile>;
    let files = if extra.is_empty() {
        files
    } else {
        merged = files.iter().cloned().chain(extra).collect();
        &merged[..]
    };
    let make = |index: usize, depth: usize| {
        let file = &files[index];
        let (name, dir) = split_path(&file.path);
        FileRow {
            file: file.clone(),
            name: name.to_string(),
            dir: dir.to_string(),
            depth,
            viewed: state.is_viewed(file),
            threads: thread_counts.get(file.path.as_str()).copied().unwrap_or(0),
            notes: note_counts.get(file.path.as_str()).copied().unwrap_or(0),
            outdated_only: is_outdated_only(file),
            changed: false,
        }
    };
    let mut shown: Vec<usize> = (0..files.len())
        .filter(|&index| matches_filter(&files[index].path, filter))
        .collect();
    shown.sort_by(|&a, &b| files[a].path.cmp(&files[b].path));
    if mode == ReviewFileList::List {
        return shown
            .into_iter()
            .map(|index| Row::File(make(index, 0)))
            .collect();
    }

    let mut root = Node::default();
    for &index in &shown {
        let (_, dir) = split_path(&files[index].path);
        let mut node = &mut root;
        for part in dir.split('/').filter(|part| !part.is_empty()) {
            node = node.dirs.entry(part.to_string()).or_default();
        }
        node.files.push(index);
    }
    let mut rows = Vec::new();
    let filtering = !filter.trim().is_empty();
    emit_node(
        &root,
        "",
        0,
        filtering,
        collapsed,
        &make,
        &|index| state.is_viewed(&files[index]),
        &mut rows,
    );
    rows
}

fn count_files(node: &Node, viewed: &dyn Fn(usize) -> bool) -> (usize, usize) {
    let mut total = node.files.len();
    let mut seen = node.files.iter().filter(|&&index| viewed(index)).count();
    for child in node.dirs.values() {
        let (child_total, child_viewed) = count_files(child, viewed);
        total += child_total;
        seen += child_viewed;
    }
    (total, seen)
}

#[allow(clippy::too_many_arguments)]
fn emit_node(
    node: &Node,
    prefix: &str,
    depth: usize,
    filtering: bool,
    collapsed: &BTreeSet<String>,
    make: &dyn Fn(usize, usize) -> FileRow,
    viewed: &dyn Fn(usize) -> bool,
    rows: &mut Vec<Row>,
) {
    for (name, child) in &node.dirs {
        let path = format!("{prefix}{name}");
        let is_collapsed = !filtering && collapsed.contains(&path);
        let (files, seen) = count_files(child, viewed);
        rows.push(Row::Dir(DirRow {
            path: path.clone(),
            name: name.clone(),
            depth,
            collapsed: is_collapsed,
            files,
            viewed: seen,
        }));
        if !is_collapsed {
            emit_node(
                child,
                &format!("{path}/"),
                depth + 1,
                filtering,
                collapsed,
                make,
                viewed,
                rows,
            );
        }
    }
    // Files are already sorted by path, so they are sorted by name within a folder.
    for &index in &node.files {
        rows.push(Row::File(make(index, depth)));
    }
}

/// `+N -M`, or nothing for a binary file.
pub fn stats_text(file: &PrFile) -> (String, String) {
    if file.binary || is_outdated_only(file) {
        (String::new(), String::new())
    } else {
        (format!("+{}", file.added), format!("-{}", file.removed))
    }
}

/// A file was confirmed: the file with the blob pair it is at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChosen {
    pub file: PrFile,
    /// `<old oid>..<new oid>`, the key of the viewed mark.
    pub blob_pair: String,
}

/// What the column tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileListEvent {
    FileChosen(FileChosen),
    /// A file was marked or unmarked viewed.
    ViewedChanged,
    /// The list switched between the flat list and the tree.
    ModeChanged,
}

/// The files column of one pull request of a review task.
pub struct FileList {
    session: Entity<PrSession>,
    task_id: String,
    state_store: ViewStateStore,
    state: ViewState,
    notes: Arc<NotesDoc>,
    filter: String,
    collapsed: BTreeSet<String>,
    selected: Option<String>,
    rows: Vec<Row>,
    /// Paths whose name matches `review.generated_patterns`: drawn in the placeholder color.
    generated: HashSet<String>,
    /// Paths marked changed by a head move; they lose their viewed marks.
    changed: BTreeSet<String>,
    focus_handle: FocusHandle,
    /// The file that was open when the tab was last closed, chosen again once its row exists and
    /// the host listens ([`FileList::restore_open_file`]).
    restore: Option<String>,
    _session_subscription: Subscription,
    notes_subscription: Option<Subscription>,
}

impl EventEmitter<FileListEvent> for FileList {}

impl Focusable for FileList {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FileList {
    /// The column of `session`, its marks and mode read from `state_store`. Marks of files whose
    /// blob pair changed since are dropped (and the drop is saved).
    pub fn new(
        session: Entity<PrSession>,
        state_store: ViewStateStore,
        cx: &mut Context<Self>,
    ) -> Self {
        let task_id = session.read(cx).task_id().to_string();
        let state = state_store.load(&task_id, ReviewSettings::get_global(cx));
        let subscription = cx.subscribe(&session, |this, _, event: &PrSessionEvent, cx| {
            // A fetch follows the update that already changed the copy.
            if *event != PrSessionEvent::Fetched {
                this.data_changed(cx);
            }
        });
        let mut list = Self {
            session,
            task_id,
            state_store,
            state,
            notes: Arc::new(NotesDoc::parse("")),
            filter: String::new(),
            collapsed: BTreeSet::new(),
            selected: None,
            rows: Vec::new(),
            generated: HashSet::new(),
            changed: BTreeSet::new(),
            focus_handle: cx.focus_handle(),
            restore: None,
            _session_subscription: subscription,
            notes_subscription: None,
        };
        list.data_changed(cx);
        list
    }

    /// Drops the stale marks and rebuilds the rows after the pull request's copy changed.
    fn data_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(data) = self.session.read(cx).data() {
            let files = data.files.clone();
            self.update_state(cx, |state| !state.drop_stale_viewed(&files).is_empty());
        }
        self.refresh_rows(cx);
        self.choose_restored_file(cx);
    }

    /// Chooses again the file that was open when the tab was last closed, as soon as it is a row
    /// of the list (now, or when the copy of the pull request arrives). Call it once the host
    /// listens to [`FileListEvent::FileChosen`]; nothing is chosen when a file is selected already.
    pub fn restore_open_file(&mut self, cx: &mut Context<Self>) {
        self.restore = self.state.open_file.as_ref().map(|open| open.path.clone());
        self.choose_restored_file(cx);
    }

    fn choose_restored_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.restore.clone() else {
            return;
        };
        if self.selected.is_some() {
            self.restore = None;
            return;
        }
        let found = self.rows.iter().find_map(|row| match row {
            Row::File(row) if row.file.path == path => Some(row.file.clone()),
            _ => None,
        });
        if let Some(file) = found {
            self.restore = None;
            self.choose(file, cx);
        }
    }

    /// Reads the view state again, applies `change` to it and saves it when `change` says it
    /// changed something. Other fields of the state (the layout, say) are kept as they are on disk.
    fn update_state(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ViewState) -> bool,
    ) {
        let mut state = self
            .state_store
            .load(&self.task_id, ReviewSettings::get_global(cx));
        if change(&mut state) {
            if let Err(error) = self.state_store.save(&self.task_id, &state) {
                log::warn!(
                    "could not save the review view state of {}: {error}",
                    self.task_id
                );
            }
        }
        self.state = state;
    }

    fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        let data = self.session.read(cx).data();
        self.rows = match &data {
            Some(data) => build_rows(
                &data.files,
                &data.threads,
                &self.notes,
                &self.state,
                self.state.file_list,
                &self.filter,
                &self.collapsed,
            ),
            None => Vec::new(),
        };
        for row in &mut self.rows {
            if let Row::File(file) = row {
                file.changed = self.changed.contains(&file.file.path);
            }
        }
        let policy = CollapsePolicy::from_settings(ReviewSettings::get_global(cx));
        self.generated = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::File(file) if policy.is_generated_path(&file.file.path) => {
                    Some(file.file.path.clone())
                }
                _ => None,
            })
            .collect();
        if self
            .selected
            .as_ref()
            .is_some_and(|key| !self.rows.iter().any(|row| row.key() == *key))
        {
            self.selected = None;
        }
        cx.notify();
    }

    /// Marks `paths` as changed by a head move, in place of the earlier marks, and takes their
    /// viewed marks away. An empty set clears the marks.
    pub fn set_changed(&mut self, paths: &[String], cx: &mut Context<Self>) {
        self.changed = paths.iter().cloned().collect();
        if !paths.is_empty() {
            self.update_state(cx, |state| {
                let mut any = false;
                for path in paths {
                    any |= state.viewed.remove(path).is_some();
                }
                any
            });
        }
        self.refresh_rows(cx);
    }

    /// The rows now shown.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The file rows now shown, in order.
    pub fn file_rows(&self) -> impl Iterator<Item = &FileRow> {
        self.rows.iter().filter_map(|row| match row {
            Row::File(file) => Some(file),
            Row::Dir(_) => None,
        })
    }

    pub fn mode(&self) -> ReviewFileList {
        self.state.file_list
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The key of the selected row, see [`Row::key`].
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The notes counted on the rows, parsed from the text of the task's notes file.
    pub fn set_notes_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.set_notes(Arc::new(NotesDoc::parse(text)), cx);
    }

    pub fn set_notes(&mut self, notes: Arc<NotesDoc>, cx: &mut Context<Self>) {
        self.notes = notes;
        self.refresh_rows(cx);
    }

    /// Follows `file`: its notes are counted on the rows and the counts change with it.
    pub fn attach_notes_file(&mut self, file: Entity<NotesFile>, cx: &mut Context<Self>) {
        self.notes = file.read(cx).doc();
        self.notes_subscription = Some(cx.subscribe(&file, |this, file, event, cx| {
            if matches!(event, NotesFileEvent::Changed) {
                this.notes = file.read(cx).doc();
                this.refresh_rows(cx);
            }
        }));
        self.refresh_rows(cx);
    }

    /// Narrows the rows to the files whose path matches `filter`.
    pub fn set_filter(&mut self, filter: &str, cx: &mut Context<Self>) {
        self.filter = filter.to_string();
        self.refresh_rows(cx);
    }

    /// `review: toggle file tree`: switches between the list and the tree and saves the choice.
    pub fn toggle_tree(&mut self, cx: &mut Context<Self>) {
        self.update_state(cx, |state| {
            state.file_list = match state.file_list {
                ReviewFileList::List => ReviewFileList::Tree,
                ReviewFileList::Tree => ReviewFileList::List,
            };
            true
        });
        cx.emit(FileListEvent::ModeChanged);
        self.refresh_rows(cx);
    }

    /// Collapses or expands the folder `path` of the tree.
    pub fn toggle_dir(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.to_string());
        }
        self.refresh_rows(cx);
    }

    /// Whether `path` is marked viewed at its current blob pair.
    pub fn is_viewed(&self, path: &str, cx: &App) -> bool {
        self.file(path, cx)
            .is_some_and(|file| self.state.is_viewed(&file))
    }

    /// How many of the changed files are marked viewed.
    pub fn viewed_count(&self, cx: &App) -> usize {
        let Some(data) = self.session.read(cx).data() else {
            return 0;
        };
        data.files
            .iter()
            .filter(|file| self.state.is_viewed(file))
            .count()
    }

    /// How many files the pull request changes, whatever the filter says.
    pub fn file_count(&self, cx: &App) -> usize {
        self.session
            .read(cx)
            .data()
            .map_or(0, |data| data.files.len())
    }

    /// Marks `path` viewed (or not) at its current blob pair and saves it. Does nothing for a
    /// path that is not a changed file.
    pub fn set_viewed(&mut self, path: &str, viewed: bool, cx: &mut Context<Self>) {
        let Some(file) = self.file(path, cx) else {
            return;
        };
        self.update_state(cx, |state| {
            if viewed {
                state.mark_viewed(&file);
            } else {
                state.unmark_viewed(&file.path);
            }
            true
        });
        cx.emit(FileListEvent::ViewedChanged);
        self.refresh_rows(cx);
    }

    /// Flips the viewed mark of `path`.
    pub fn toggle_viewed(&mut self, path: &str, cx: &mut Context<Self>) {
        let viewed = self.is_viewed(path, cx);
        self.set_viewed(path, !viewed, cx);
    }

    fn file(&self, path: &str, cx: &App) -> Option<PrFile> {
        let data = self.session.read(cx).data()?;
        data.files.iter().find(|file| file.path == path).cloned()
    }

    /// Selects the row with `key` (see [`Row::key`]), if it is shown.
    pub fn select(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.rows.iter().any(|row| row.key() == key) {
            self.selected = Some(key.to_string());
            // A file the diff was moved to is the open file, which a relaunch opens again.
            if let Some(path) = key.strip_prefix("f:").map(str::to_string) {
                self.update_state(cx, |state| {
                    if state.open_file.as_ref().map(|open| &open.path) == Some(&path) {
                        return false;
                    }
                    state.open_file = Some(OpenFile { path, line: None });
                    true
                });
            }
            cx.notify();
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.key() == *key)
    }

    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        let next = match self.selected_index() {
            Some(index) => (index + 1).min(self.rows.len().saturating_sub(1)),
            None => 0,
        };
        self.select_index(next, cx);
    }

    pub fn select_previous(&mut self, cx: &mut Context<Self>) {
        let previous = match self.selected_index() {
            Some(index) => index.saturating_sub(1),
            None => self.rows.len().saturating_sub(1),
        };
        self.select_index(previous, cx);
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(index) {
            self.selected = Some(row.key());
            cx.notify();
        }
    }

    /// Confirms the selected row: a file is chosen, a folder collapses or expands.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected_index().map(|index| self.rows[index].clone()) else {
            return;
        };
        match row {
            Row::Dir(dir) => self.toggle_dir(&dir.path, cx),
            Row::File(row) => self.choose(row.file, cx),
        }
    }

    /// Chooses `file`: selects its row, remembers it as the open file and tells the host.
    pub fn choose(&mut self, file: PrFile, cx: &mut Context<Self>) {
        self.selected = Some(format!("f:{}", file.path));
        let path = file.path.clone();
        self.update_state(cx, |state| {
            if state.open_file.as_ref().map(|open| &open.path) == Some(&path) {
                return false;
            }
            state.open_file = Some(OpenFile { path, line: None });
            true
        });
        let blob_pair = blob_pair(&file);
        cx.emit(FileListEvent::FileChosen(FileChosen { file, blob_pair }));
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        match keystroke.key.as_str() {
            "down" => self.select_next(cx),
            "up" => self.select_previous(cx),
            "enter" => self.confirm(cx),
            "backspace" => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(&filter, cx);
            }
            "escape" => self.set_filter("", cx),
            "t" if self.filter.is_empty() => self.toggle_tree(cx),
            _ => {
                if let Some(text) = keystroke.key_char.as_deref()
                    && !text.chars().any(char::is_control)
                {
                    let filter = format!("{}{text}", self.filter);
                    self.set_filter(&filter, cx);
                }
            }
        }
    }
}

impl FileList {
    fn render_header(&self, cx: &App) -> gpui::Div {
        let colors = cx.theme().colors();
        let filter = if self.filter.is_empty() {
            div().text_color(colors.text_placeholder).child("filter")
        } else {
            div().text_color(colors.text).child(self.filter.clone())
        };
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(colors.border_variant)
            .text_sm()
            .child(
                div()
                    .text_color(colors.text_muted)
                    .child(format!("Files {}", self.file_count(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .bg(colors.surface_background)
                    .border_1()
                    .border_color(colors.border_variant)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(filter),
            )
            .child(
                div()
                    .text_color(colors.text_muted)
                    .child(format!("{} viewed", self.viewed_count(cx))),
            )
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        let row = &self.rows[index];
        let selected = self.selected.as_deref() == Some(row.key().as_str());
        let base = h_flex()
            .id(("file-row", index))
            .h(px(ROW_HEIGHT))
            .w_full()
            .flex_none()
            .gap_1p5()
            .px_2()
            .pl(px(8. + INDENT * row.depth() as f32))
            .items_center()
            .text_sm()
            .cursor_pointer()
            .when(selected, |row| row.bg(colors.ghost_element_selected))
            .hover(|row| row.bg(colors.ghost_element_hover));
        match row {
            Row::Dir(dir) => {
                let path = dir.path.clone();
                base.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select(&format!("d:{path}"), cx);
                    this.toggle_dir(&path, cx);
                }))
                .child(div().text_color(colors.text_muted).child(if dir.collapsed {
                    "▸"
                } else {
                    "▾"
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(colors.text)
                        .child(dir.name.clone()),
                )
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(format!("{}/{}", dir.viewed, dir.files)),
                )
                .into_any_element()
            }
            Row::File(file) => {
                let path = file.file.path.clone();
                let name_color = if self.generated.contains(&file.file.path) {
                    colors.text_placeholder
                } else if file.viewed {
                    colors.text_muted
                } else {
                    colors.text
                };
                let (added, removed) = stats_text(&file.file);
                let mut counts = h_flex().gap_1().text_color(colors.text_muted);
                if file.threads > 0 {
                    counts = counts.child(format!("{}", file.threads));
                }
                if file.notes > 0 {
                    counts = counts.child(format!("●{}", file.notes));
                }
                if file.changed {
                    counts = counts.child("changed");
                }
                let toggle_path = path;
                base.on_click(cx.listener({
                    let file = file.file.clone();
                    move |this, _: &ClickEvent, _, cx| this.choose(file.clone(), cx)
                }))
                .child(
                    Checkbox::new(
                        ("file-viewed", index),
                        if file.viewed {
                            ToggleState::Selected
                        } else {
                            ToggleState::Unselected
                        },
                    )
                    .on_click({
                        let list = cx.entity();
                        move |_, _, cx| {
                            let path = toggle_path.clone();
                            list.update(cx, |this, cx| this.toggle_viewed(&path, cx));
                        }
                    }),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(div().text_color(name_color).child(file.name.clone()))
                        .when(file.outdated_only, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.text_muted)
                                    .child(OUTDATED_THREADS_ONLY),
                            )
                        })
                        .when(
                            !file.dir.is_empty() && self.state.file_list == ReviewFileList::List,
                            |row| {
                                row.child(
                                    div().text_color(colors.text_muted).child(file.dir.clone()),
                                )
                            },
                        ),
                )
                .child(counts)
                .child(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .child(div().text_color(status.success).child(added))
                        .child(div().text_color(status.error).child(removed)),
                )
                .into_any_element()
            }
        }
    }
}

impl Render for FileList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .key_context("ReviewFiles")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_key_down(event, cx);
            }))
            .size_full()
            .bg(colors.panel_background)
            .child(self.render_header(cx))
            .child(
                uniform_list(
                    "review-files",
                    self.rows.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.map(|index| this.render_row(index, cx)).collect()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
    }
}
