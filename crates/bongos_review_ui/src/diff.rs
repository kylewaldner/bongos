//! The diff of the Review tab: the file being reviewed as a unified diff in a read-only editor.
//!
//! A file's blobs are read only when the file is opened: [`load_blob_pair`] reads the base and the
//! head blob of a [`PrFile`] through one `git cat-file --batch` reader (two reads, nothing else)
//! and is tested without a window. [`DiffSurface`] turns the pair into a buffer of the head text
//! and a buffer diff against the base text, and shows one excerpt per hunk in a
//! [`SplittableEditor`] that is never split. A binary file or one too large to load shows a
//! notice in place of the editor.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context as _, Result};
use bongos_review_model::{OUTDATED_THREADS_ONLY, PrFile, PrKey, Thread};
use buffer_diff::BufferDiff;
use editor::actions::ExpandExcerpts;
use editor::display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId};
use editor::scroll::Autoscroll;
use editor::{
    HighlightKey, MultiBuffer, RowHighlightOptions, SelectionEffects, SplittableEditor,
    multibuffer_context_lines,
};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use git::repository::{RepoPath, is_binary_content};
use git_ui::blob_diff::{GitBlob, build_buffer, build_buffer_diff};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, HighlightStyle,
    InteractiveElement as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div, px,
};
use language::{Buffer, BufferId, Capability, OffsetRangeExt as _, Point};
use multi_buffer::{MultiBufferRow, PathKey};
use project::{Project, WorktreeId};
use settings::DiffViewStyle;
use theme::ActiveTheme as _;
use ui::{StyledTypography as _, h_flex, v_flex};
use util::rel_path::RelPath;
use workspace::Workspace;

use crate::actions::review::LoadFile;
use crate::diff_notes::NotesUi;
use crate::surface::{
    HunkSummary, RevealError, RevealTarget, Side, fold_row_text, hunk_rows, hunk_summaries,
    left_line_to_head,
};
use crate::thread_blocks::{
    BlockSpot, ThreadBlockPlan, is_outdated_only, plan_blocks, render_thread_block,
};
use bongos_review::collapse::{CollapsePolicy, CollapseReason, NOT_LOADED_TEXT, collapse_decision};
use bongos_review::objects::{Blob, ObjectStore, ObjectsError, Store};
use bongos_review::store::PrSession;

/// The key context of the diff: the keys that act on the diff are bound under it, not under
/// `ReviewInput`, the context of the editors that are typed in.
pub const KEY_CONTEXT: &str = "ReviewDiff";

/// The largest blob the diff loads, in bytes. A larger one shows a notice.
pub const MAX_BLOB_BYTES: u64 = 5 * 1024 * 1024;

/// The height of the file header, in pixels.
pub const HEADER_HEIGHT: f32 = 34.0;

/// The line height of the thread blocks of an outdated-threads-only file, in pixels.
const THREADS_ONLY_LINE_HEIGHT: f32 = 22.0;

/// Marks the rows of the collapsed-file placeholder lines for the row highlight.
struct PlaceholderRow;

/// What a blob gave, as the diff uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideText {
    /// The text; empty for a blob that is absent (an added file has no base, a deleted one no
    /// head).
    Text(String),
    /// The blob is binary.
    Binary,
    /// The blob is larger than [`MAX_BLOB_BYTES`].
    TooLarge(u64),
}

impl SideText {
    fn from_blob(blob: Blob) -> Self {
        match blob {
            Blob::Missing => Self::Text(String::new()),
            Blob::TooLarge { size } => Self::TooLarge(size),
            Blob::Data(bytes) if is_binary_content(&bytes) => Self::Binary,
            Blob::Data(bytes) => Self::Text(String::from_utf8_lossy(&bytes).into_owned()),
        }
    }
}

/// The two sides of one file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobPair {
    pub base: SideText,
    pub head: SideText,
}

impl BlobPair {
    /// The notice shown instead of a diff, when the pair has no text to diff.
    pub fn notice(&self) -> Option<&'static str> {
        let sides = [&self.base, &self.head];
        if sides.contains(&&SideText::Binary) {
            Some("(binary file)")
        } else if sides
            .iter()
            .any(|side| matches!(side, SideText::TooLarge(_)))
        {
            Some("(file too large to show)")
        } else {
            None
        }
    }
}

/// Reads the base and the head blob of `file` from `store`: two reads of one reader. A file
/// git reports as binary is not read at all.
pub async fn load_blob_pair(
    objects: &ObjectStore,
    store: &Store,
    file: &PrFile,
) -> Result<BlobPair, ObjectsError> {
    if file.binary {
        return Ok(BlobPair {
            base: SideText::Binary,
            head: SideText::Binary,
        });
    }
    let mut reader = objects.blob_reader(store)?;
    let base = reader.read(&file.old_oid, MAX_BLOB_BYTES).await?;
    let head = reader.read(&file.new_oid, MAX_BLOB_BYTES).await?;
    Ok(BlobPair {
        base: SideText::from_blob(base),
        head: SideText::from_blob(head),
    })
}

/// Where the diff gets the blobs of a file and which files are generated. The real one reads the
/// review's git store; tests give their own.
pub trait FileSource {
    /// The two sides of `file`.
    fn blob_pair(&self, file: PrFile) -> LocalBoxFuture<'static, Result<BlobPair>>;
    /// The paths among `paths` that carry the `linguist-generated` attribute at the head.
    fn generated(&self, paths: Vec<String>) -> LocalBoxFuture<'static, HashSet<String>>;
}

/// The [`FileSource`] of a pull request's git store.
struct StoreSource {
    objects: ObjectStore,
    key: PrKey,
    repository: Option<PathBuf>,
}

impl FileSource for StoreSource {
    fn blob_pair(&self, file: PrFile) -> LocalBoxFuture<'static, Result<BlobPair>> {
        let objects = self.objects.clone();
        let key = self.key.clone();
        let repository = self.repository.clone();
        async move {
            let store = objects.resolve_store(&key, repository).await?;
            Ok(load_blob_pair(&objects, &store, &file).await?)
        }
        .boxed_local()
    }

    fn generated(&self, paths: Vec<String>) -> LocalBoxFuture<'static, HashSet<String>> {
        let objects = self.objects.clone();
        let key = self.key.clone();
        let repository = self.repository.clone();
        async move {
            let result = async {
                let store = objects.resolve_store(&key, repository).await?;
                objects.generated_paths(&store, &key, &paths).await
            }
            .await;
            result.unwrap_or_else(|error| {
                log::warn!("could not read the generated attribute: {error}");
                HashSet::new()
            })
        }
        .boxed_local()
    }
}

/// What the centre region shows.
pub(crate) enum Shown {
    Nothing,
    Loading,
    Notice(SharedString),
    Diff,
    /// The file left the diff: only its threads are shown.
    ThreadsOnly,
}

/// Where a file of the all-files diff stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    /// Not read yet; a placeholder line stands for it.
    Unloaded,
    /// Its blobs are being read.
    Loading,
    /// Collapsed to a placeholder line; loading it takes a request.
    Collapsed(CollapseReason),
    /// Shows a notice (binary, too large, or unreadable) in place of a diff.
    Notice(String),
    /// Its diff is shown.
    Loaded,
}

/// The files of the all-files diff.
struct AllFiles {
    files: Vec<PrFile>,
    index: HashMap<String, u64>,
    states: HashMap<String, FileState>,
    policy: CollapsePolicy,
    generated: HashSet<String>,
}

impl AllFiles {
    fn file(&self, path: &str) -> Option<(u64, &PrFile)> {
        let index = *self.index.get(path)?;
        Some((index, &self.files[index as usize]))
    }
}

/// A file with excerpts in the editor.
struct Loaded {
    buffer: Entity<Buffer>,
    hunks: Vec<HunkSummary>,
    /// Whether the excerpt is a placeholder line and not the diff.
    placeholder: bool,
    /// The text of the base side, to anchor outdated threads on the removed side.
    base: String,
}

/// The diff of the open file, or of every file.
pub struct DiffSurface {
    pub(crate) session: Entity<PrSession>,
    pub(crate) editor: Entity<SplittableEditor>,
    pub(crate) multibuffer: Entity<MultiBuffer>,
    project: Entity<Project>,
    source: Option<Rc<dyn FileSource>>,
    pub(crate) path: Option<String>,
    pub(crate) shown: Shown,
    diff: Option<Entity<BufferDiff>>,
    all: Option<AllFiles>,
    loaded: HashMap<String, Loaded>,
    keys: HashMap<String, PathKey>,
    buffer_paths: HashMap<BufferId, String>,
    pending_reveal: Option<RevealTarget>,
    /// A thread to scroll to once its file is loaded.
    pending_thread: Option<String>,
    /// The blocks of each file's threads: the thread and its block.
    thread_blocks: HashMap<String, Vec<(String, CustomBlockId)>>,
    /// The plan each thread's block was made from, by thread id.
    thread_plans: HashMap<String, ThreadBlockPlan>,
    /// Where each thread's block sits, by thread id: a reply editor goes in the same place.
    pub(crate) thread_spots: HashMap<String, BlockPlacement<multi_buffer::Anchor>>,
    /// The workspace of the tab, which asks the questions of the writes.
    pub(crate) workspace: WeakEntity<Workspace>,
    loads: HashMap<String, Task<()>>,
    load: Task<()>,
    eager: Task<()>,
    pub(crate) notes_ui: NotesUi,
    /// The hunk header drawn in place of each shown file's header, by buffer.
    hunk_headers: Rc<RefCell<HashMap<BufferId, SharedString>>>,
    /// The hunk header rows (after a file's first stretch) and fold rows of each file.
    hunk_row_blocks: HashMap<String, Vec<CustomBlockId>>,
    _editor_subscription: Subscription,
}

impl Focusable for DiffSurface {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl DiffSurface {
    pub fn new(
        session: Entity<PrSession>,
        project: Entity<Project>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::new(Capability::ReadOnly);
            multibuffer.set_all_diff_hunks_expanded(cx);
            multibuffer
        });
        let weak_workspace = workspace.downgrade();
        let hunk_headers = Rc::new(RefCell::new(HashMap::new()));
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                DiffViewStyle::Unified,
                multibuffer.clone(),
                project.clone(),
                workspace,
                window,
                cx,
            );
            editor.disable_diff_hunk_controls(cx);
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_show_bookmarks(false, cx);
                editor.set_show_breakpoints(false, cx);
                // The design's diff has no hunk bar in the gutter and no expand arrows: the
                // rows are colored, and a fold row stands for the hidden lines.
                editor.set_show_git_diff_gutter(false, cx);
                editor.disable_expand_excerpt_buttons(cx);
                editor.set_show_code_actions(false, cx);
                editor.set_show_runnables(false, cx);
                editor.register_addon(HunkHeaderAddon {
                    headers: hunk_headers.clone(),
                });
            });
            editor
        });
        let subscription = cx.observe(&editor, |_, _, cx| cx.notify());
        Self {
            workspace: weak_workspace,
            thread_spots: HashMap::new(),
            session,
            editor,
            multibuffer,
            project,
            source: None,
            path: None,
            shown: Shown::Nothing,
            diff: None,
            all: None,
            loaded: HashMap::new(),
            keys: HashMap::new(),
            buffer_paths: HashMap::new(),
            pending_reveal: None,
            pending_thread: None,
            thread_blocks: HashMap::new(),
            thread_plans: HashMap::new(),
            loads: HashMap::new(),
            load: Task::ready(()),
            eager: Task::ready(()),
            notes_ui: NotesUi::default(),
            hunk_headers,
            hunk_row_blocks: HashMap::new(),
            _editor_subscription: subscription,
        }
    }

    /// Reads blobs from `source` instead of the review's git store.
    pub fn set_source(&mut self, source: Rc<dyn FileSource>) {
        self.source = Some(source);
    }

    fn source(&self, cx: &App) -> Rc<dyn FileSource> {
        if let Some(source) = &self.source {
            return source.clone();
        }
        let session = self.session.read(cx);
        Rc::new(StoreSource {
            objects: session.objects().clone(),
            key: session.key().clone(),
            repository: session.repository().cloned(),
        })
    }

    pub(crate) fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// The session the surface shows.
    pub fn session(&self) -> &Entity<PrSession> {
        &self.session
    }

    /// How many thread blocks the editor holds for `path`.
    pub fn thread_block_count(&self, path: &str) -> usize {
        self.thread_blocks.get(path).map_or(0, Vec::len)
    }

    /// The plan of the block of thread `id`, when it has one in the editor.
    pub fn thread_plan(&self, id: &str) -> Option<&ThreadBlockPlan> {
        self.thread_plans.get(id)
    }

    /// The thread whose block is nearest to the cursor, in the cursor's file: by line, a block at
    /// the top of the file last.
    pub fn thread_near_cursor(&self, cx: &App) -> Option<String> {
        let (path, point) = self.cursor(cx)?;
        let line = point.row + 1;
        self.thread_plans
            .values()
            .filter(|plan| plan.path == path)
            .min_by_key(|plan| {
                let distance = match plan.spot {
                    BlockSpot::Line { line: at, .. } => at.abs_diff(line),
                    BlockSpot::FileTop | BlockSpot::FileOnly => u32::MAX,
                };
                (distance, plan.thread_id.clone())
            })
            .map(|plan| plan.thread_id.clone())
    }

    /// Whether only the threads of the open file are shown, because it left the diff.
    pub fn shows_threads_only(&self) -> bool {
        matches!(self.shown, Shown::ThreadsOnly)
    }

    /// The path of the open file.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// The notice shown in place of the diff, if any.
    pub fn notice(&self) -> Option<&str> {
        match &self.shown {
            Shown::Notice(text) => Some(text.as_ref()),
            _ => None,
        }
    }

    /// The buffer diff of the open file, when its diff is shown.
    pub fn buffer_diff(&self) -> Option<&Entity<BufferDiff>> {
        self.diff.as_ref()
    }

    /// The multibuffer the editor shows.
    pub fn multibuffer(&self) -> &Entity<MultiBuffer> {
        &self.multibuffer
    }

    /// Whether every file is shown.
    pub fn is_all_files(&self) -> bool {
        self.all.is_some()
    }

    /// Where `path` stands in the all-files diff.
    pub fn file_state(&self, path: &str) -> Option<&FileState> {
        self.all.as_ref()?.states.get(path)
    }

    /// Starts loading `file` for hunk navigation: in the all-files diff it loads the file whatever
    /// collapsed it, else it opens it. Does nothing for a file that is loaded or loading.
    pub(crate) fn request_file(
        &mut self,
        file: PrFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.all.is_some() {
            if matches!(
                self.file_state(&file.path),
                Some(FileState::Unloaded | FileState::Collapsed(_))
            ) {
                self.load_file(&file.path, window, cx);
            }
        } else if self.path.as_deref() != Some(file.path.as_str()) {
            self.open_file(file, window, cx);
        }
    }

    /// Whether the hunks of `path` are known: its diff is shown, or it shows a notice instead.
    pub(crate) fn is_settled(&self, path: &str) -> bool {
        if self.all.is_some() {
            return matches!(
                self.file_state(path),
                Some(FileState::Loaded | FileState::Notice(_)) | None
            );
        }
        self.path.as_deref() == Some(path) && !matches!(self.shown, Shown::Nothing | Shown::Loading)
    }

    /// The file, side and line (from 1) the cursor is on: a removed line is on the left side. A
    /// removed line has no place in the head buffer, so its file is the one of the nearest row
    /// that has one.
    pub(crate) fn cursor_place(&self, cx: &mut Context<Self>) -> Option<(String, Side, u32)> {
        let lines = self.cursor_lines(cx)?;
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let head = self
            .editor
            .read(cx)
            .rhs_editor()
            .read(cx)
            .selections
            .newest_anchor()
            .head();
        let row: Point = snapshot.summary_for_anchor(&head);
        let path_of = |row: u32| {
            let info = snapshot.row_infos(MultiBufferRow(row)).next()?;
            self.buffer_paths.get(&info.buffer_id?).cloned()
        };
        let path = (row.row..=snapshot.max_point().row)
            .find_map(path_of)
            .or_else(|| (0..row.row).rev().find_map(path_of))?;
        Some((path, lines.side, lines.line))
    }

    /// The hunks of `path` when its diff is shown.
    pub fn hunks(&self, path: &str) -> Vec<HunkSummary> {
        self.loaded
            .get(path)
            .map(|loaded| loaded.hunks.clone())
            .unwrap_or_default()
    }

    /// The file and the buffer position of the cursor.
    pub fn cursor(&self, cx: &App) -> Option<(String, Point)> {
        let head = self
            .editor
            .read(cx)
            .rhs_editor()
            .read(cx)
            .selections
            .newest_anchor()
            .head();
        let snapshot = self.multibuffer.read(cx).snapshot(cx);
        let point: Point = snapshot.summary_for_anchor(&head);
        let (buffer, point) = snapshot.point_to_buffer_point(point)?;
        Some((self.buffer_paths.get(&buffer.remote_id())?.clone(), point))
    }

    /// Opens `file`: reads its two blobs (only now) and shows its diff. A file opened before the
    /// last one finished loading replaces it.
    pub fn open_file(&mut self, file: PrFile, window: &mut Window, cx: &mut Context<Self>) {
        if is_outdated_only(&file) {
            self.show_threads_only(&file.path, cx);
            return;
        }
        self.pending_thread = None;
        self.begin(&file, cx);
        let source = self.source(cx);
        self.load = cx.spawn_in(window, async move |this, cx| {
            let pair = source.blob_pair(file.clone()).await;
            let shown = match pair {
                Ok(pair) => match this.update_in(cx, |this, window, cx| {
                    this.show_pair(file, pair, window, cx)
                }) {
                    Ok(task) => task.await,
                    Err(_) => return,
                },
                Err(error) => Err(error),
            };
            if let Err(error) = shown {
                log::warn!("could not show the diff: {error:#}");
                this.update(cx, |this, cx| {
                    this.clear_excerpts(cx);
                    this.pending_thread = None;
                    this.shown =
                        Shown::Notice(format!("(could not load this file: {error})").into());
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// Points the surface at another pull request's session and clears the shown files.
    pub fn set_session(&mut self, session: Entity<PrSession>, cx: &mut Context<Self>) {
        self.session = session;
        self.source = None;
        self.load = Task::ready(());
        self.clear_excerpts(cx);
        self.notes_ui = NotesUi::default();
        self.pending_thread = None;
        self.path = None;
        self.shown = Shown::Nothing;
        cx.notify();
    }

    fn begin(&mut self, file: &PrFile, cx: &mut Context<Self>) {
        self.clear_excerpts(cx);
        self.path = Some(file.path.clone());
        self.shown = Shown::Loading;
        cx.notify();
    }

    /// Shows the threads of `path` alone: the file is no longer in the diff.
    fn show_threads_only(&mut self, path: &str, cx: &mut Context<Self>) {
        self.clear_excerpts(cx);
        self.pending_thread = None;
        self.path = Some(path.to_string());
        self.shown = Shown::ThreadsOnly;
        cx.notify();
    }

    fn clear_excerpts(&mut self, cx: &mut Context<Self>) {
        self.drop_note_blocks(cx);
        self.clear_thread_blocks(cx);
        self.hunk_headers.borrow_mut().clear();
        let ids: Vec<CustomBlockId> = self
            .hunk_row_blocks
            .drain()
            .flat_map(|(_, ids)| ids)
            .collect();
        if !ids.is_empty() {
            let editor = self.editor.read(cx).rhs_editor().clone();
            editor.update(cx, |editor, cx| {
                editor.remove_blocks(ids.into_iter().collect(), None, cx)
            });
        }
        self.diff = None;
        self.all = None;
        self.eager = Task::ready(());
        self.loads.clear();
        self.loaded.clear();
        self.buffer_paths.clear();
        for (_, key) in self.keys.drain() {
            self.editor
                .update(cx, |editor, cx| editor.remove_excerpts_for_path(key, cx));
        }
        self.style_placeholders(cx);
    }

    fn clear_thread_blocks(&mut self, cx: &mut Context<Self>) {
        self.thread_plans.clear();
        self.thread_spots.clear();
        let ids: Vec<CustomBlockId> = self
            .thread_blocks
            .drain()
            .flat_map(|(_, blocks)| blocks.into_iter().map(|(_, id)| id))
            .collect();
        if !ids.is_empty() {
            let editor = self.editor.read(cx).rhs_editor().clone();
            editor.update(cx, |editor, cx| {
                editor.remove_blocks(ids.into_iter().collect(), None, cx)
            });
        }
    }

    /// Draws the placeholder lines of collapsed and not yet loaded files as the design has them:
    /// muted text on the panel background.
    fn style_placeholders(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        let multibuffer = self.multibuffer.clone();
        let mut ranges = Vec::new();
        for loaded in self.loaded.values().filter(|loaded| loaded.placeholder) {
            let max = loaded.buffer.read(cx).max_point();
            let multibuffer = multibuffer.read(cx);
            if let (Some(start), Some(end)) = (
                multibuffer.buffer_point_to_anchor(&loaded.buffer, Point::zero(), cx),
                multibuffer.buffer_point_to_anchor(&loaded.buffer, max, cx),
            ) {
                ranges.push(start..end);
            }
        }
        let muted = HighlightStyle {
            color: Some(cx.theme().colors().text_muted),
            ..Default::default()
        };
        editor.update(cx, |editor, cx| {
            editor.clear_row_highlights::<PlaceholderRow>();
            editor.clear_highlights(HighlightKey::Editor, cx);
            for range in &ranges {
                editor.highlight_rows::<PlaceholderRow>(
                    range.clone(),
                    |cx| cx.theme().colors().panel_background,
                    RowHighlightOptions::default(),
                    cx,
                );
            }
            if !ranges.is_empty() {
                editor.highlight_text(HighlightKey::Editor, ranges, muted, cx);
            }
        });
    }

    /// Shows the diff of `file` between the sides of `pair`. The returned task finishes when the
    /// excerpts are in the editor.
    pub fn show_pair(
        &mut self,
        file: PrFile,
        pair: BlobPair,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.begin(&file, cx);
        if let Some(notice) = pair.notice() {
            self.shown = Shown::Notice(notice.into());
            return Task::ready(Ok(()));
        }
        let (SideText::Text(base), SideText::Text(head)) = (pair.base, pair.head) else {
            return Task::ready(Ok(()));
        };
        self.spawn_install(file, 0, base, head, false, FileState::Loaded, window, cx)
    }

    /// Builds the buffer and the diff of `file` and puts them in the editor as the excerpts of
    /// `index`. A placeholder shows `head` as one line.
    #[allow(clippy::too_many_arguments)]
    fn spawn_install(
        &mut self,
        file: PrFile,
        index: u64,
        base: String,
        head: String,
        placeholder: bool,
        done: FileState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let language_registry = self.project.read(cx).languages().clone();
        let worktree_id = self
            .project
            .read(cx)
            .worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).id())
            .unwrap_or_else(|| WorktreeId::from_usize(0));
        cx.spawn_in(window, async move |this, cx| {
            let rel_path = RelPath::unix(&file.path)
                .with_context(|| format!("not a relative path: {}", file.path))?;
            let blob = Arc::new(GitBlob {
                path: RepoPath::from_rel_path(rel_path),
                worktree_id,
                is_deleted: head.is_empty() && file.new_oid.chars().all(|c| c == '0'),
                is_binary: false,
                display_name: Path::new(&file.path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file.path.clone()),
            }) as Arc<dyn language::File>;
            let base_text = base.replace("\r\n", "\n");
            let buffer = build_buffer(head, blob, &language_registry, cx).await?;
            let diff = build_buffer_diff(Some(base), &buffer, &language_registry, cx).await?;
            let key = PathKey::with_sort_prefix(index, rel_path.into_arc());
            this.update_in(cx, |this, window, cx| {
                this.install(
                    file.path,
                    key,
                    buffer,
                    diff,
                    &base_text,
                    placeholder,
                    done,
                    window,
                    cx,
                );
            })?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn install(
        &mut self,
        path: String,
        key: PathKey,
        buffer: Entity<Buffer>,
        diff: Entity<BufferDiff>,
        base_text: &str,
        placeholder: bool,
        done: FileState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.all.is_none() && self.path.as_deref() != Some(path.as_str()) {
            // The open file changed while this one loaded.
            return;
        }
        let snapshot = buffer.read(cx).snapshot();
        let diff_snapshot = diff.read(cx).snapshot(cx);
        let hunks = diff_snapshot
            .hunks(&snapshot)
            .map(|hunk| {
                (
                    hunk.buffer_range.to_point(&snapshot),
                    hunk.diff_base_byte_range,
                )
            })
            .collect::<Vec<_>>();
        let ranges = if hunks.is_empty() || placeholder {
            vec![Point::zero()..snapshot.max_point()]
        } else {
            hunks.iter().map(|(range, _)| range.clone()).collect()
        };
        let summaries = if placeholder {
            Vec::new()
        } else {
            hunk_summaries(
                base_text,
                hunks.iter().map(|(range, bytes)| {
                    (
                        (range.start.row, range.start.column)..(range.end.row, range.end.column),
                        bytes.clone(),
                    )
                }),
            )
        };
        if let Some(old) = self.loaded.remove(&path) {
            self.buffer_paths.remove(&old.buffer.read(cx).remote_id());
            self.hunk_headers
                .borrow_mut()
                .remove(&old.buffer.read(cx).remote_id());
            self.editor.update(cx, |editor, cx| {
                editor.remove_excerpts_for_path(key.clone(), cx)
            });
        }
        let context_lines = multibuffer_context_lines(cx);
        self.editor.update(cx, |editor, cx| {
            editor.update_excerpts_for_path(
                key.clone(),
                buffer.clone(),
                ranges,
                context_lines,
                diff.clone(),
                cx,
            );
        });
        self.buffer_paths
            .insert(buffer.read(cx).remote_id(), path.clone());
        self.keys.insert(path.clone(), key);
        if !placeholder {
            self.diff = Some(diff.clone());
        }
        self.loaded.insert(
            path.clone(),
            Loaded {
                buffer,
                hunks: summaries,
                placeholder,
                base: base_text.to_string(),
            },
        );
        self.style_placeholders(cx);
        self.sync_hunk_rows(&path, cx);
        self.sync_thread_blocks(&path, cx);
        self.shown = Shown::Diff;
        if let Some(all) = &mut self.all {
            all.states.insert(path.clone(), done);
        }
        if self
            .pending_reveal
            .as_ref()
            .is_some_and(|target| target.file == path)
            && let Some(target) = self.pending_reveal.take()
            && !placeholder
            && let Err(error) = self.place_cursor(&target, window, cx)
        {
            log::warn!("could not reveal {path}: {error}");
        }
        self.rebuild_note_blocks(cx);
        self.take_pending_thread(&path, window, cx);
        cx.notify();
    }

    /// Makes the thread blocks of `path` again from the threads of the session and the text of
    /// the file: one block per thread, none dropped. A file that is not shown as a diff has none.
    fn sync_thread_blocks(&mut self, path: &str, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        if let Some(old) = self.thread_blocks.remove(path) {
            for (id, _) in &old {
                self.thread_plans.remove(id);
                self.thread_spots.remove(id);
            }
            let ids = old.into_iter().map(|(_, id)| id).collect();
            editor.update(cx, |editor, cx| editor.remove_blocks(ids, None, cx));
        }
        let Some(loaded) = self.loaded.get(path).filter(|loaded| !loaded.placeholder) else {
            return;
        };
        let Some(data) = self.session.read(cx).data() else {
            return;
        };
        let threads: Vec<Thread> = data
            .threads
            .iter()
            .filter(|thread| thread.path == path)
            .cloned()
            .collect();
        if threads.is_empty() {
            return;
        }
        let buffer = loaded.buffer.clone();
        let hunks = loaded.hunks.clone();
        let head = buffer.read(cx).text();
        let files: Vec<_> = data
            .files
            .iter()
            .filter(|file| file.path == path)
            .cloned()
            .collect();
        let plans = plan_blocks(&threads, &files, |_| (head.as_str(), loaded.base.as_str()));
        let now = SystemTime::now();
        let multibuffer = self.multibuffer.clone();
        let max_row = buffer.read(cx).max_point().row;
        let first_hunk_row = hunks
            .first()
            .map_or(0, |hunk| hunk.new_range.start.saturating_sub(1));
        let mut blocks = Vec::new();
        let mut planned = Vec::new();
        for (thread, plan) in threads.into_iter().zip(plans) {
            let (row, above) = match &plan.spot {
                BlockSpot::Line {
                    line,
                    side: Side::Right,
                } => (line.saturating_sub(1), false),
                BlockSpot::Line {
                    line,
                    side: Side::Left,
                } => (left_line_to_head(&hunks, *line).saturating_sub(1), true),
                BlockSpot::FileTop | BlockSpot::FileOnly => (0, true),
            };
            // A line outside every excerpt falls back to the first hunk, then to the top: the
            // thread is never left without a block.
            let anchor = [row.min(max_row), first_hunk_row.min(max_row), 0]
                .into_iter()
                .find_map(|row| {
                    multibuffer
                        .read(cx)
                        .buffer_point_to_anchor(&buffer, Point::new(row, 0), cx)
                })
                .unwrap_or_else(|| {
                    log::warn!("no place for the thread {} in {path}", plan.thread_id);
                    multi_buffer::Anchor::Min
                });
            let block_plan = plan.clone();
            let placement = if above {
                BlockPlacement::Above(anchor)
            } else {
                BlockPlacement::Below(anchor)
            };
            self.thread_spots
                .insert(plan.thread_id.clone(), placement.clone());
            blocks.push(BlockProperties {
                placement,
                height: Some(plan.rows),
                style: BlockStyle::Flex,
                render: Arc::new(move |cx| {
                    let line_height = cx.line_height;
                    render_thread_block(&thread, &block_plan, now, line_height, &*cx.app)
                }),
                priority: 0,
            });
            planned.push(plan);
        }
        let ids = editor.update(cx, |editor, cx| editor.insert_blocks(blocks, None, cx));
        let mut made = Vec::new();
        for (plan, id) in planned.into_iter().zip(ids) {
            made.push((plan.thread_id.clone(), id));
            self.thread_plans.insert(plan.thread_id.clone(), plan);
        }
        self.thread_blocks.insert(path.to_string(), made);
    }

    /// Makes the hunk rows of `path` again from the stretches the editor shows: the hunk header
    /// of the first stretch in place of the file header (one file at a time), a header row above
    /// each later stretch, and a fold row after each stretch that hides unchanged lines.
    fn sync_hunk_rows(&mut self, path: &str, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx).rhs_editor().clone();
        if let Some(old) = self.hunk_row_blocks.remove(path) {
            editor.update(cx, |editor, cx| {
                editor.remove_blocks(old.into_iter().collect(), None, cx)
            });
        }
        let Some(loaded) = self.loaded.get(path).filter(|loaded| !loaded.placeholder) else {
            return;
        };
        let buffer = loaded.buffer.clone();
        let snapshot = buffer.read(cx).snapshot();
        let buffer_id = snapshot.remote_id();
        let shown: Vec<std::ops::Range<u32>> = self
            .multibuffer
            .read(cx)
            .snapshot(cx)
            .excerpts_for_buffer(buffer_id)
            .map(|excerpt| {
                let range = excerpt.context.to_point(&snapshot);
                let end = if range.end.column == 0 && range.end.row > range.start.row {
                    range.end.row
                } else {
                    range.end.row + 1
                };
                range.start.row + 1..end + 1
            })
            .collect();
        let line_count = snapshot.max_point().row + 1;
        let rows = hunk_rows(&loaded.hunks, &shown, line_count);
        let mut headers = self.hunk_headers.borrow_mut();
        headers.remove(&buffer_id);
        // The file header names the file in the all-files diff, so it stays there.
        let replace_file_header = self.all.is_none();
        if replace_file_header && let Some(first) = rows.first() {
            headers.insert(buffer_id, first.header.clone().into());
        }
        drop(headers);
        let multibuffer = self.multibuffer.clone();
        let anchor_at = |row: u32, cx: &mut Context<Self>| {
            multibuffer
                .read(cx)
                .buffer_point_to_anchor(&buffer, Point::new(row, 0), cx)
        };
        let mut blocks = Vec::new();
        for (index, (stretch, row)) in shown.iter().zip(&rows).enumerate() {
            if index > 0 || !replace_file_header {
                if let Some(anchor) = anchor_at(stretch.start - 1, cx) {
                    let text = SharedString::from(row.header.clone());
                    blocks.push(BlockProperties {
                        placement: BlockPlacement::Above(anchor),
                        height: Some(1),
                        style: BlockStyle::Flex,
                        render: Arc::new(move |cx| {
                            let pad = cx.margins.gutter.full_width();
                            render_hunk_row(text.clone(), pad, &*cx.app)
                        }),
                        priority: 0,
                    });
                }
            }
            if row.folded_after > 0
                && let Some(anchor) = anchor_at(stretch.end.saturating_sub(2), cx)
            {
                let text = SharedString::from(fold_row_text(row.folded_after));
                blocks.push(BlockProperties {
                    placement: BlockPlacement::Below(anchor),
                    height: Some(1),
                    style: BlockStyle::Flex,
                    render: Arc::new(move |cx| {
                        let pad = cx.margins.gutter.full_width();
                        render_hunk_row(text.clone(), pad, &*cx.app)
                    }),
                    // After the thread and note blocks of the stretch's last line.
                    priority: FOLD_ROW_PRIORITY,
                });
            }
        }
        if blocks.is_empty() {
            return;
        }
        let ids = editor.update(cx, |editor, cx| editor.insert_blocks(blocks, None, cx));
        self.hunk_row_blocks.insert(path.to_string(), ids);
    }

    /// Makes the hunk rows of every shown file again, after the shown stretches grew.
    fn refresh_hunk_rows(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.loaded.keys().cloned().collect();
        for path in paths {
            self.sync_hunk_rows(&path, cx);
        }
        cx.notify();
    }

    /// Makes the thread blocks of every shown file again, after the session's threads changed.
    pub fn refresh_thread_blocks(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.loaded.keys().cloned().collect();
        for path in paths {
            self.sync_thread_blocks(&path, cx);
        }
        cx.notify();
    }

    /// Shows the thread `thread_id` of `file`: loads the file when it is not loaded (the cursor
    /// moves when it is), puts the cursor on the line of the thread's block, scrolls there and
    /// focuses the diff. A file that left the diff shows its threads alone.
    pub fn reveal_thread(
        &mut self,
        file: PrFile,
        thread_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_outdated_only(&file) {
            if self.path.as_deref() != Some(file.path.as_str()) || !self.shows_threads_only() {
                self.show_threads_only(&file.path, cx);
            }
            return;
        }
        let path = file.path.clone();
        let shown = self
            .loaded
            .get(&path)
            .is_some_and(|loaded| !loaded.placeholder);
        if shown {
            self.pending_thread = Some(thread_id.to_string());
            self.take_pending_thread(&path, window, cx);
            return;
        }
        if let Some(FileState::Notice(_)) = self.file_state(&path) {
            return;
        }
        if self.all.is_some() {
            self.load_file(&path, window, cx);
        } else if self.path.as_deref() != Some(path.as_str()) {
            // `open_file` forgets the pending thread: set it after. The load keeps it.
            self.open_file(file, window, cx);
        }
        self.pending_thread = Some(thread_id.to_string());
    }

    /// The thread waiting for its file to load.
    #[cfg(test)]
    pub(crate) fn pending_thread(&self) -> Option<&str> {
        self.pending_thread.as_deref()
    }

    /// Scrolls to the pending thread when it belongs to `path`, whose blocks are made.
    fn take_pending_thread(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self
            .pending_thread
            .as_deref()
            .and_then(|id| self.thread_plans.get(id))
            .filter(|plan| plan.path == path)
            .cloned()
        else {
            return;
        };
        self.pending_thread = None;
        let (line, side) = match plan.spot {
            BlockSpot::Line { line, side } => (Some(line), side),
            BlockSpot::FileTop | BlockSpot::FileOnly => (None, Side::Right),
        };
        let target = RevealTarget {
            file: plan.path,
            line,
            side,
            hunk: None,
        };
        if let Err(error) = self.place_cursor(&target, window, cx) {
            log::warn!("could not reveal the thread: {error}");
        }
    }

    /// Shows every file of `files`, in order, in the one editor. Each file starts as a placeholder
    /// line; the first `policy.eager_load_files` are then loaded in the background, one after the
    /// other, and a file that [`collapse_decision`] collapses stays a placeholder until
    /// [`Self::load_file`] loads it.
    pub fn show_all(
        &mut self,
        files: Vec<PrFile>,
        policy: CollapsePolicy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_excerpts(cx);
        self.pending_thread = None;
        self.load = Task::ready(());
        self.path = None;
        self.shown = Shown::Diff;
        let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let eager = policy.eager_load_files;
        self.all = Some(AllFiles {
            index: paths
                .iter()
                .enumerate()
                .map(|(index, path)| (path.clone(), index as u64))
                .collect(),
            states: paths
                .iter()
                .map(|path| (path.clone(), FileState::Unloaded))
                .collect(),
            files,
            policy,
            generated: HashSet::new(),
        });
        cx.notify();
        let source = self.source(cx);
        let attr_paths = paths.clone();
        self.eager = cx.spawn_in(window, async move |this, cx| {
            let generated = source.generated(attr_paths).await;
            let Ok(placeholders) = this.update_in(cx, |this, window, cx| {
                let Some(all) = this.all.as_mut() else {
                    return Vec::new();
                };
                all.generated = generated;
                let files = all.files.clone();
                let mut tasks = Vec::new();
                for (index, file) in files.into_iter().enumerate() {
                    let all = this.all.as_mut().expect("checked above");
                    let (text, state) = match collapse_decision(
                        &file,
                        None,
                        all.generated.contains(&file.path),
                        &all.policy,
                    ) {
                        Some(reason) => (reason.text(), FileState::Collapsed(reason)),
                        None => (NOT_LOADED_TEXT.to_string(), FileState::Unloaded),
                    };
                    tasks.push(this.spawn_install(
                        file,
                        index as u64,
                        text.clone(),
                        text,
                        true,
                        state,
                        window,
                        cx,
                    ));
                }
                tasks
            }) else {
                return;
            };
            for task in placeholders {
                if let Err(error) = task.await {
                    log::warn!("could not show a placeholder: {error:#}");
                }
            }
            for path in paths.into_iter().take(eager) {
                let Ok(task) = this.update_in(cx, |this, window, cx| {
                    this.process_file(path, false, window, cx)
                }) else {
                    return;
                };
                task.await;
                smol::future::yield_now().await;
            }
        });
    }

    /// Loads `path` in the all-files diff, whatever collapsed it. The task finishes when the
    /// diff is in the editor.
    pub fn load_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.process_file(path.to_string(), true, window, cx);
        self.loads.insert(path.to_string(), task);
    }

    /// The task that loads `path` of the all-files diff: forced by a request, else only when the
    /// file does not start collapsed.
    fn process_file(
        &mut self,
        path: String,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let Some(all) = self.all.as_mut() else {
            return Task::ready(());
        };
        let Some((index, file)) = all.file(&path) else {
            return Task::ready(());
        };
        let file = file.clone();
        match all.states.get(&path) {
            Some(FileState::Unloaded) => {}
            Some(FileState::Collapsed(_)) if force => {}
            _ => return Task::ready(()),
        }
        all.states.insert(path.clone(), FileState::Loading);
        let source = self.source(cx);
        cx.spawn_in(window, async move |this, cx| {
            let pair = source.blob_pair(file.clone()).await;
            let Ok(task) = this.update_in(cx, |this, window, cx| {
                this.finish_file(file, index, pair, force, window, cx)
            }) else {
                return;
            };
            task.await;
        })
    }

    fn finish_file(
        &mut self,
        file: PrFile,
        index: u64,
        pair: Result<BlobPair>,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let path = file.path.clone();
        let (generated, policy) = match &self.all {
            Some(all) => (all.generated.contains(&path), all.policy.clone()),
            None => return Task::ready(()),
        };
        let placeholder = |text: String, state: FileState| (text.clone(), text, true, state);
        let (base, head, is_placeholder, state) = match pair {
            Err(error) => {
                log::warn!("could not read {path}: {error:#}");
                placeholder(
                    format!("(could not load this file: {error})"),
                    FileState::Notice(error.to_string()),
                )
            }
            Ok(pair) => match (pair.notice(), pair.base, pair.head) {
                (Some(notice), _, _) => {
                    placeholder(notice.to_string(), FileState::Notice(notice.to_string()))
                }
                (None, SideText::Text(base), SideText::Text(head)) => {
                    let bytes = base.len().max(head.len()) as u64;
                    match collapse_decision(&file, (!force).then_some(bytes), generated, &policy) {
                        Some(reason) if !force => {
                            placeholder(reason.text(), FileState::Collapsed(reason))
                        }
                        _ => (base, head, false, FileState::Loaded),
                    }
                }
                _ => placeholder(String::new(), FileState::Notice(String::new())),
            },
        };
        let task = self.spawn_install(file, index, base, head, is_placeholder, state, window, cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                log::warn!("could not show {path}: {error:#}");
                this.update(cx, |this, cx| {
                    if let Some(all) = &mut this.all {
                        all.states
                            .insert(path, FileState::Notice(error.to_string()));
                    }
                    cx.notify();
                })
                .ok();
            }
        })
    }

    /// `RET` on a placeholder line: loads the file under the cursor and puts the cursor at its
    /// start.
    pub fn load_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = self.cursor(cx) else {
            return;
        };
        let collapsed = matches!(
            self.file_state(&path),
            Some(FileState::Unloaded | FileState::Collapsed(_))
        );
        if collapsed {
            self.pending_reveal = Some(RevealTarget {
                file: path.clone(),
                line: None,
                side: Side::Right,
                hunk: None,
            });
            self.load_file(&path, window, cx);
        } else if self
            .loaded
            .get(&path)
            .is_some_and(|loaded| !loaded.placeholder)
        {
            // `RET` in a shown diff shows the unchanged lines a fold row hides.
            self.expand_context(1, window, cx);
        }
    }

    /// `review: expand context`: shows more unchanged lines around the hunk under the cursor,
    /// `count` times.
    pub fn expand_context(&mut self, count: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .read(cx)
            .rhs_editor()
            .clone()
            .update(cx, |editor, cx| {
                for _ in 0..count.max(1) {
                    editor.expand_excerpts(&ExpandExcerpts::default(), window, cx);
                }
            });
        self.refresh_hunk_rows(cx);
    }

    /// Shows `file` at `target`: loads it first when it is not loaded (the cursor moves when the
    /// load is done), scrolls to the place, puts the cursor there and focuses the diff.
    pub fn reveal(
        &mut self,
        file: PrFile,
        target: RevealTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), RevealError> {
        let path = file.path.clone();
        let shown = self
            .loaded
            .get(&path)
            .is_some_and(|loaded| !loaded.placeholder);
        if shown {
            return self.place_cursor(&target, window, cx);
        }
        if let Some(FileState::Notice(_)) = self.file_state(&path) {
            return Ok(());
        }
        self.pending_reveal = Some(target);
        if self.all.is_some() {
            self.load_file(&path, window, cx);
        } else if self.path.as_deref() != Some(path.as_str()) {
            self.open_file(file, window, cx);
        }
        Ok(())
    }

    /// Puts the cursor at `target` of a file whose excerpt is in the editor (a placeholder
    /// line counts) and focuses the diff.
    pub fn place_cursor(
        &mut self,
        target: &RevealTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), RevealError> {
        let loaded = self
            .loaded
            .get(&target.file)
            .ok_or_else(|| RevealError::NoSuchFile(target.file.clone()))?;
        let line = match (target.hunk, target.line) {
            (Some(index), _) => {
                loaded
                    .hunks
                    .get(index)
                    .ok_or_else(|| RevealError::NoSuchHunk {
                        file: target.file.clone(),
                        index,
                    })?
                    .new_range
                    .start
            }
            (None, Some(line)) => match target.side {
                Side::Right => line,
                Side::Left => left_line_to_head(&loaded.hunks, line),
            },
            (None, None) => 1,
        };
        let max_row = loaded.buffer.read(cx).max_point().row;
        let point = Point::new(line.saturating_sub(1).min(max_row), 0);
        let anchor = self
            .multibuffer
            .read(cx)
            .buffer_point_to_anchor(&loaded.buffer, point, cx)
            .ok_or(RevealError::NoDiff)?;
        let editor = self.editor.read(cx).rhs_editor().clone();
        editor.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| selections.select_anchor_ranges([anchor..anchor]),
            );
        });
        let handle = editor.focus_handle(cx);
        window.focus(&handle, cx);
        Ok(())
    }

    fn render_header(&self, cx: &App) -> gpui::Div {
        let colors = cx.theme().colors();
        let title = match &self.all {
            Some(all) => format!("all files ({})", all.files.len()),
            None => self.path.clone().unwrap_or_default(),
        };
        let outdated = self.path.as_deref().map_or(0, |path| {
            self.session.read(cx).data().map_or(0, |data| {
                data.threads
                    .iter()
                    .filter(|thread| thread.path == path && thread.outdated)
                    .count()
            })
        });
        let tail = if self.shows_threads_only() {
            OUTDATED_THREADS_ONLY
        } else {
            "unified"
        };
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .bg(colors.editor_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_buffer(cx)
                    .text_color(colors.text)
                    .child(title),
            )
            .child(div().flex_1())
            .when(outdated > 0, |bar| {
                let color = cx.theme().status().warning;
                bar.child(
                    div()
                        .px(px(6.))
                        .rounded(px(9.))
                        .bg(color.opacity(0.16))
                        .text_color(color)
                        .text_xs()
                        .child(if outdated == 1 {
                            "1 outdated thread".to_string()
                        } else {
                            format!("{outdated} outdated threads")
                        }),
                )
            })
            .child(div().text_color(colors.text_muted).child(tail))
    }
}

impl DiffSurface {
    /// The threads of the open file alone, for a file that left the diff.
    fn render_threads_only(&self, cx: &App) -> gpui::Div {
        let path = self.path.clone().unwrap_or_default();
        let threads: Vec<Thread> = self
            .session
            .read(cx)
            .data()
            .map(|data| {
                data.threads
                    .iter()
                    .filter(|thread| thread.path == path)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let plans = plan_blocks(&threads, &[], |_| ("", ""));
        let now = SystemTime::now();
        let line_height = px(THREADS_ONLY_LINE_HEIGHT);
        let mut list = v_flex()
            .id("review-threads-only")
            .size_full()
            .overflow_y_scroll();
        for (thread, plan) in threads.iter().zip(&plans) {
            list = list.child(render_thread_block(thread, plan, now, line_height, cx));
        }
        div().size_full().child(list)
    }
}

/// The priority of a fold row: below the blocks of threads and notes on the same line.
const FOLD_ROW_PRIORITY: usize = 100;

/// How far the text of a hunk row is indented from the left of the editor when the gutter width
/// is not known (the file header's place): where the design's code starts.
const HUNK_ROW_INDENT: f32 = 96.0;

/// A hunk header or fold row as the design draws it: muted UI text on the panel background,
/// starting under the code.
fn render_hunk_row(text: SharedString, indent: gpui::Pixels, cx: &App) -> gpui::AnyElement {
    let colors = cx.theme().colors();
    h_flex()
        .size_full()
        .pl(indent + px(8.))
        .items_center()
        .bg(colors.panel_background)
        .text_color(colors.text_muted)
        .text_ui_sm(cx)
        .whitespace_nowrap()
        .child(text)
        .into_any_element()
}

/// Draws the first stretch's hunk header in place of the file header, in the one-file diff.
struct HunkHeaderAddon {
    headers: Rc<RefCell<HashMap<BufferId, SharedString>>>,
}

impl editor::Addon for HunkHeaderAddon {
    fn render_buffer_header(
        &self,
        excerpt: &multi_buffer::ExcerptBoundaryInfo,
        _: &language::BufferSnapshot,
        _: &Window,
        cx: &App,
    ) -> Option<gpui::AnyElement> {
        let text = self.headers.borrow().get(&excerpt.buffer_id())?.clone();
        Some(render_hunk_row(text, px(HUNK_ROW_INDENT - 8.), cx))
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Render for DiffSurface {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let body = match &self.shown {
            Shown::Nothing => div(),
            Shown::Loading => div()
                .p_3()
                .text_color(colors.text_muted)
                .child("Loading the file"),
            Shown::Notice(text) => div()
                .p_3()
                .text_color(colors.text_muted)
                .child(text.clone()),
            Shown::Diff => div().size_full().child(self.editor.clone()),
            Shown::ThreadsOnly => self.render_threads_only(cx),
        };
        let mut surface = v_flex()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &LoadFile, window, cx| {
                this.load_at_cursor(window, cx);
            }))
            .size_full()
            .bg(colors.editor_background)
            .overflow_hidden();
        if self.path.is_some() || self.all.is_some() {
            surface = surface.child(self.render_header(cx));
        }
        surface.child(body.flex_1().min_h_0())
    }
}
