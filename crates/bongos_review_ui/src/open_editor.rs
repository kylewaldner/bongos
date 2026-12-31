//! `review: open in editor`: opens the file at the cursor line in a normal editor. When the task's
//! worktree is on the pull request's head commit the file of the worktree opens; otherwise a
//! read-only buffer holds the head blob, titled `<path> @ <short sha>`. A removed line opens the
//! base blob the same way.
//!
//! The worktree's `HEAD` and the blobs are read through [`CodeSource`], so a test supplies its own.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_review_model::{PrFile, PrKey, Side};
use editor::scroll::Autoscroll;
use editor::{Editor, SelectionEffects};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use gpui::{App, AppContext as _, Context, Entity, Window};
use language::Point;
use multi_buffer::MultiBuffer;
use workspace::{OpenOptions, Workspace};

use crate::actions::show_toast;
use crate::diff::MAX_BLOB_BYTES;
use crate::view::ReviewView;
use bongos_review::objects::{Blob, ObjectStore};
use bongos_review::store::PrSession;

/// Where `review: open in editor` reads the worktree and the blobs.
pub trait CodeSource {
    /// The task's worktree, when it has one that exists.
    fn worktree(&self) -> Option<PathBuf>;
    /// The commit checked out in `dir`.
    fn worktree_head(&self, dir: PathBuf) -> LocalBoxFuture<'static, Option<String>>;
    /// The commit the left side of the diff is read at.
    fn base_commit(&self) -> LocalBoxFuture<'static, Option<String>>;
    /// The text of the blob `oid`.
    fn blob_text(&self, oid: String) -> LocalBoxFuture<'static, Result<String>>;
}

/// What opening a place gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opening {
    /// The file of the task's worktree.
    Worktree { path: PathBuf, line: u32 },
    /// A read-only buffer with the blob `oid`.
    Blob {
        title: String,
        oid: String,
        line: u32,
    },
}

/// The first seven characters of a commit.
pub fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// The title of a blob buffer: `<path> @ <short sha>`.
pub fn blob_title(path: &str, sha: &str) -> String {
    format!("{path} @ {}", short_sha(sha))
}

/// What to open for the line `line` of `side` of `file`.
pub async fn decide(
    source: &dyn CodeSource,
    file: &PrFile,
    head_oid: &str,
    side: Side,
    line: u32,
) -> Opening {
    match side {
        Side::Right => {
            if let Some(dir) = source.worktree()
                && source.worktree_head(dir.clone()).await.as_deref() == Some(head_oid)
            {
                return Opening::Worktree {
                    path: dir.join(&file.path),
                    line,
                };
            }
            Opening::Blob {
                title: blob_title(&file.path, head_oid),
                oid: file.new_oid.clone(),
                line,
            }
        }
        Side::Left => {
            let sha = source
                .base_commit()
                .await
                .unwrap_or_else(|| file.old_oid.clone());
            let path = file.old_path.as_deref().unwrap_or(&file.path);
            Opening::Blob {
                title: blob_title(path, &sha),
                oid: file.old_oid.clone(),
                line,
            }
        }
    }
}

/// The [`CodeSource`] of a review: git through the review's object store.
pub struct StoreCode {
    pub objects: ObjectStore,
    pub key: PrKey,
    pub repository: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
}

impl StoreCode {
    pub fn of_session(session: &Entity<PrSession>, cx: &App) -> Self {
        let read = session.read(cx);
        let worktree = bongos_work::WorkStore::global(cx)
            .and_then(|work| {
                let tree = work.read(cx).snapshot()?;
                let task = tree.task_by_id(read.task_id())?;
                task.file.as_ref()?.worktree.clone()
            })
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir());
        Self {
            objects: read.objects().clone(),
            key: read.key().clone(),
            repository: read.repository().cloned(),
            worktree,
        }
    }
}

impl CodeSource for StoreCode {
    fn worktree(&self) -> Option<PathBuf> {
        self.worktree.clone()
    }

    fn worktree_head(&self, dir: PathBuf) -> LocalBoxFuture<'static, Option<String>> {
        let objects = self.objects.clone();
        async move { objects.worktree_head(&dir).await.ok().flatten() }.boxed_local()
    }

    fn base_commit(&self) -> LocalBoxFuture<'static, Option<String>> {
        let objects = self.objects.clone();
        let key = self.key.clone();
        let repository = self.repository.clone();
        async move {
            let store = objects.resolve_store(&key, repository).await.ok()?;
            objects.merge_base_oid(&store, &key).await.ok().flatten()
        }
        .boxed_local()
    }

    fn blob_text(&self, oid: String) -> LocalBoxFuture<'static, Result<String>> {
        let objects = self.objects.clone();
        let key = self.key.clone();
        let repository = self.repository.clone();
        async move {
            let store = objects.resolve_store(&key, repository).await?;
            let mut reader = objects.blob_reader(&store)?;
            match reader.read(&oid, MAX_BLOB_BYTES).await? {
                Blob::Data(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
                Blob::Missing => anyhow::bail!("the file is not in the review's copy"),
                Blob::TooLarge { .. } => anyhow::bail!("the file is too large to open"),
            }
        }
        .boxed_local()
    }
}

/// Puts the cursor of `editor` on the line `line` (from 1) and scrolls there.
fn go_to_line(editor: &mut Editor, line: u32, window: &mut Window, cx: &mut Context<Editor>) {
    let max_row = editor.buffer().read(cx).snapshot(cx).max_point().row;
    let point = Point::new(line.saturating_sub(1).min(max_row), 0);
    editor.change_selections(
        SelectionEffects::scroll(Autoscroll::center()),
        window,
        cx,
        |selections| selections.select_ranges([point..point]),
    );
}

impl ReviewView {
    /// Replaces what reads the worktree and the blobs for `review: open in editor`.
    pub fn set_code_source(&mut self, source: Rc<dyn CodeSource>) {
        self.code_source = Some(source);
    }

    /// `review: open in editor`.
    pub fn open_in_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(diff) = self.diff().cloned() else {
            return;
        };
        let Some((path, side, line)) = diff.update(cx, |diff, cx| diff.cursor_place(cx)) else {
            return;
        };
        let Some(file) = self.pr_files(cx).into_iter().find(|file| file.path == path) else {
            return;
        };
        let Some(head_oid) = self
            .session
            .read(cx)
            .data()
            .map(|data| data.pr.head_oid.clone())
        else {
            return;
        };
        let source: Rc<dyn CodeSource> = match &self.code_source {
            Some(source) => source.clone(),
            None => Rc::new(StoreCode::of_session(&self.session, cx)),
        };
        let workspace = diff.read(cx).workspace.clone();
        let languages = diff.read(cx).project().read(cx).languages().clone();
        self.nav = cx.spawn_in(window, async move |_, cx| {
            let opening = decide(source.as_ref(), &file, &head_oid, side, line).await;
            let result: Result<()> = async {
                match opening {
                    Opening::Worktree { path, line } => {
                        let task = workspace.update_in(cx, |workspace, window, cx| {
                            workspace.open_abs_path(path, OpenOptions::default(), window, cx)
                        })?;
                        let item = task.await?;
                        let editor = item
                            .downcast::<Editor>()
                            .context("the file did not open in an editor")?;
                        editor.update_in(cx, |editor, window, cx| {
                            go_to_line(editor, line, window, cx)
                        })?;
                    }
                    Opening::Blob { title, oid, line } => {
                        let text = source.blob_text(oid).await?;
                        let language = languages
                            .load_language_for_file_path(Path::new(&file.path))
                            .await
                            .ok();
                        workspace.update_in(cx, |workspace, window, cx| {
                            open_blob(workspace, title, &text, language, line, window, cx)
                        })?;
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = result {
                let message = format!("Could not open the file: {error:#}");
                workspace
                    .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                    .ok();
            }
        });
    }
}

/// Opens a read-only editor on `text` titled `title` in the active pane.
fn open_blob(
    workspace: &mut Workspace,
    title: String,
    text: &str,
    language: Option<std::sync::Arc<language::Language>>,
    line: u32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let buffer = project.update(cx, |project, cx| {
        project.create_local_buffer(text, language, false, cx)
    });
    let multibuffer = cx.new(|cx| {
        let mut multibuffer = MultiBuffer::singleton(buffer, cx);
        multibuffer.set_title(title, cx);
        multibuffer
    });
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_multibuffer(multibuffer, Some(project), window, cx);
        editor.set_read_only(true);
        go_to_line(&mut editor, line, window, cx);
        editor
    });
    workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
}
