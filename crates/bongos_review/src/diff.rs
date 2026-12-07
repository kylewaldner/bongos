//! The diff of the Review tab: the file being reviewed as a unified diff in a read-only editor.
//!
//! A file's blobs are read only when the file is opened: [`load_blob_pair`] reads the base and the
//! head blob of a [`PrFile`] through one `git cat-file --batch` reader (two reads, nothing else)
//! and is tested without a window. [`DiffSurface`] turns the pair into a buffer of the head text
//! and a buffer diff against the base text, and shows one excerpt per hunk in a
//! [`SplittableEditor`] that is never split. A binary file or one too large to load shows a
//! notice in place of the editor.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_review_model::PrFile;
use buffer_diff::BufferDiff;
use editor::{MultiBuffer, SplittableEditor, multibuffer_context_lines};
use git::repository::{RepoPath, is_binary_content};
use git_ui::blob_diff::{GitBlob, build_buffer, build_buffer_diff};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Task, Window, div, px,
};
use language::{Capability, OffsetRangeExt as _};
use multi_buffer::PathKey;
use project::{Project, WorktreeId};
use settings::DiffViewStyle;
use theme::ActiveTheme as _;
use ui::{StyledTypography as _, h_flex, v_flex};
use util::rel_path::RelPath;
use workspace::Workspace;

use crate::diff_notes::NotesUi;
use crate::objects::{Blob, ObjectStore, ObjectsError, Store};
use crate::store::PrSession;

/// The key context of the diff: the keys that act on the diff are bound under it, not under
/// `ReviewInput`, the context of the editors that are typed in.
pub const KEY_CONTEXT: &str = "ReviewDiff";

/// The largest blob the diff loads, in bytes. A larger one shows a notice.
pub const MAX_BLOB_BYTES: u64 = 5 * 1024 * 1024;

/// The height of the file header, in pixels.
pub const HEADER_HEIGHT: f32 = 34.0;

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

/// What the centre region shows.
pub(crate) enum Shown {
    Nothing,
    Loading,
    Notice(SharedString),
    Diff,
}

/// The diff of the open file.
pub struct DiffSurface {
    pub(crate) session: Entity<PrSession>,
    pub(crate) editor: Entity<SplittableEditor>,
    pub(crate) multibuffer: Entity<MultiBuffer>,
    project: Entity<Project>,
    pub(crate) path: Option<String>,
    pub(crate) shown: Shown,
    diff: Option<Entity<BufferDiff>>,
    shown_key: Option<PathKey>,
    load: Task<()>,
    pub(crate) notes_ui: NotesUi,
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
            });
            editor
        });
        let subscription = cx.observe(&editor, |_, _, cx| cx.notify());
        Self {
            session,
            editor,
            multibuffer,
            project,
            path: None,
            shown: Shown::Nothing,
            diff: None,
            shown_key: None,
            load: Task::ready(()),
            notes_ui: NotesUi::default(),
            _editor_subscription: subscription,
        }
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

    /// Opens `file`: reads its two blobs (only now) and shows its diff. A file opened before the
    /// last one finished loading replaces it.
    pub fn open_file(&mut self, file: PrFile, window: &mut Window, cx: &mut Context<Self>) {
        self.begin(&file, cx);
        let (objects, key, repository) = {
            let session = self.session.read(cx);
            (
                session.objects().clone(),
                session.key().clone(),
                session.repository().cloned(),
            )
        };
        self.load = cx.spawn_in(window, async move |this, cx| {
            let pair = async {
                let store = objects.resolve_store(&key, repository).await?;
                load_blob_pair(&objects, &store, &file).await
            }
            .await;
            let shown = match pair {
                Ok(pair) => match this.update_in(cx, |this, window, cx| {
                    this.show_pair(file, pair, window, cx)
                }) {
                    Ok(task) => task.await,
                    Err(_) => return,
                },
                Err(error) => Err(error.into()),
            };
            if let Err(error) = shown {
                log::warn!("could not show the diff: {error:#}");
                this.update(cx, |this, cx| {
                    this.clear_excerpts(cx);
                    this.shown =
                        Shown::Notice(format!("(could not load this file: {error})").into());
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// Points the surface at another pull request's session and clears the shown file.
    pub fn set_session(&mut self, session: Entity<PrSession>, cx: &mut Context<Self>) {
        self.session = session;
        self.load = Task::ready(());
        self.clear_excerpts(cx);
        self.notes_ui = NotesUi::default();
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

    fn clear_excerpts(&mut self, cx: &mut Context<Self>) {
        self.drop_note_blocks(cx);
        self.diff = None;
        if let Some(key) = self.shown_key.take() {
            self.editor
                .update(cx, |editor, cx| editor.remove_excerpts_for_path(key, cx));
        }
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
            let buffer = build_buffer(head, blob, &language_registry, cx).await?;
            let diff = build_buffer_diff(Some(base), &buffer, &language_registry, cx).await?;
            this.update_in(cx, |this, _, cx| {
                let snapshot = buffer.read(cx).snapshot();
                let key = PathKey::with_sort_prefix(0, rel_path.into_arc());
                let diff_snapshot = diff.read(cx).snapshot(cx);
                let mut hunks = diff_snapshot.hunks(&snapshot).peekable();
                let ranges = if hunks.peek().is_none() {
                    vec![language::Point::zero()..snapshot.max_point()]
                } else {
                    hunks
                        .map(|hunk| hunk.buffer_range.to_point(&snapshot))
                        .collect::<Vec<_>>()
                };
                this.editor.update(cx, |editor, cx| {
                    editor.update_excerpts_for_path(
                        key.clone(),
                        buffer.clone(),
                        ranges,
                        multibuffer_context_lines(cx),
                        diff.clone(),
                        cx,
                    );
                });
                this.shown_key = Some(key);
                this.diff = Some(diff);
                this.shown = Shown::Diff;
                this.rebuild_note_blocks(cx);
                cx.notify();
            })?;
            Ok(())
        })
    }

    fn render_header(&self, cx: &App) -> gpui::Div {
        let colors = cx.theme().colors();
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
                    .child(self.path.clone().unwrap_or_default()),
            )
            .child(div().flex_1())
            .child(div().text_color(colors.text_muted).child("unified"))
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
        };
        let mut surface = v_flex()
            .key_context(KEY_CONTEXT)
            .size_full()
            .bg(colors.editor_background)
            .overflow_hidden();
        if self.path.is_some() {
            surface = surface.child(self.render_header(cx));
        }
        surface.child(body.flex_1().min_h_0())
    }
}
