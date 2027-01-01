//! The notes file of one pull request under review, `notes.md`, kept in step with the disk.
//!
//! [`NotesFile`] reads the file, watches it and reads it again a short while
//! ([`NOTES_DEBOUNCE`]) after it changes, so notes an agent appends from outside show up in the
//! parsed [`NotesDoc`]. Every change goes through [`NotesFile::apply_edit`], which writes safely.
//! The writes of one [`NotesFile`] run one at a time, so two edits never overwrite each other.
//! Each write reads the file from disk, applies the edit to that text, writes the result to a
//! temporary file next to `notes.md`, reads the file again, and renames the temporary file over
//! it only when the file still holds the text the edit was based on. When the file changed in the
//! meantime the edit is applied again to the fresh text, up to [`WRITE_RETRIES`] times; after that
//! the write is refused and the file is left as it was. A failed read or write returns an error
//! and changes nothing, so the caller keeps the text it was editing. A crash between the temporary
//! write and the rename leaves the old file whole; the stray temporary file (`.notes.md.tmp-*`)
//! is never read.
//!
//! The compare and the rename are two steps, not one: a plain rename has no portable
//! compare-and-swap. An outside write (an agent appending a note) that lands after the last read
//! and before the rename is overwritten. The window is the length of one rename and is accepted.
//!
//! On top of the edits, [`NotesFile::relocate`] finds the notes of the changed files again after
//! the head of the pull request moved, moving the notes it finds and marking the others stale in
//! one write, then removes the `prev-head` marker. [`NotesFile::begin_posting`] and
//! [`NotesFile::finish_posting`] bracket the post of a note: `posting <time>` is written before the
//! request leaves and `posted <url>` (or `draft` again) after it. [`NotesFile::reconcile_posting`]
//! settles the notes left `posting` by a crash during a post: posted when the review host has their
//! thread, back to draft otherwise; a note whose post is still running here is left alone. A
//! deleted file is written again by the next edit, with its title line.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_review_model::{
    NoteAnchor, NoteEdit, NoteEditError, NoteRef, NoteState, NotesDoc, PrKey, Relocation, Side,
    Thread, effective_status, relocate,
};
use fs::{Fs, RemoveOptions, RenameOptions};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{Context, EventEmitter, Task};

use crate::objects::{ObjectStore, Store};
use crate::store::HeadMoved;

/// The name of the notes file in the directory of a pull request.
pub const NOTES_FILE_NAME: &str = "notes.md";
/// How long after a change on disk the notes file is read again; changes within it are read once.
pub const NOTES_DEBOUNCE: Duration = Duration::from_millis(100);
/// How many times a write is tried again when the file changed under it.
pub const WRITE_RETRIES: usize = 3;

const TEMP_MARKER: &str = ".tmp-";

/// The notes file in the directory `dir` of a pull request.
pub fn notes_path(dir: &Path) -> PathBuf {
    dir.join(NOTES_FILE_NAME)
}

/// Whether `name` is a temporary file of a notes file write (`.<name>.tmp-*`), which is never read
/// as notes.
pub fn is_notes_temp_file(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(NOTES_FILE_NAME))
        .is_some_and(|rest| rest.starts_with(TEMP_MARKER))
}

/// Why reading or writing the notes file failed; the file and the parsed notes are unchanged.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotesFileError {
    #[error("could not read {path}: {message}")]
    Read { path: String, message: String },
    #[error("could not write {path}: {message}")]
    Write { path: String, message: String },
    #[error(transparent)]
    Edit(#[from] NoteEditError),
    #[error(
        "{path} kept changing while it was written; it was tried {attempts} times and left as it was"
    )]
    KeptChanging { path: String, attempts: usize },
    #[error("the notes file was closed")]
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotesFileEvent {
    /// The parsed notes changed: read from disk or written.
    Changed,
    /// A write was renamed into place.
    Written,
    /// Reading the file failed; the last parsed notes are kept.
    ReadFailed(NotesFileError),
}

/// Removes the `prev-head` marker of a pull request once its notes were relocated.
pub trait PrevHeadMarker: Send + Sync {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>>;
}

/// The `prev-head` ref of a pull request in its object store.
pub struct ReviewRefPrevHead {
    pub objects: ObjectStore,
    pub store: Store,
    pub key: PrKey,
}

impl PrevHeadMarker for ReviewRefPrevHead {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>> {
        let objects = self.objects.clone();
        let store = self.store.clone();
        let key = self.key.clone();
        async move {
            objects
                .delete_prev_head(&store, &key)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    }
}

/// The texts notes are found again in after the head moved, for one side of the diff.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideTexts {
    /// The commit the texts are from.
    pub sha: String,
    /// The text of each file at that commit, by path; a file missing here is gone.
    pub texts: BTreeMap<String, String>,
}

/// What [`NotesFile::relocate`] searches: the new head for notes on the new side, the new merge
/// base for notes on the old side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelocationSources {
    pub head: SideTexts,
    pub base: SideTexts,
}

/// What [`NotesFile::relocate`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Relocated {
    pub moved: usize,
    pub stale: usize,
    /// Why the `prev-head` marker could not be removed, when it could not.
    pub prev_head_error: Option<String>,
}

/// What [`NotesFile::reconcile_posting`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PostingReconciled {
    pub posted: usize,
    pub back_to_draft: usize,
}

type BeforeCompare = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The notes file of one pull request: its parsed notes, kept in step with the disk.
pub struct NotesFile {
    fs: Arc<dyn Fs>,
    path: PathBuf,
    key: PrKey,
    /// The text last read or written; `None` while there is no file.
    text: Option<String>,
    doc: Arc<NotesDoc>,
    error: Option<NotesFileError>,
    /// Numbers each read and write as it finishes, so one that finished earlier never replaces one
    /// that finished later. A read that loaded the file before a write but finished after it can
    /// still show the older text, until the watcher reads the file again.
    sequence: Arc<AtomicU64>,
    /// Held across each whole write, so the writes of this file run one at a time.
    write_lock: Arc<futures::lock::Mutex<()>>,
    applied: u64,
    /// The ids of the notes whose post runs now, from the `posting` mark to the last write.
    posting: Arc<Mutex<BTreeSet<String>>>,
    pending_reload: Option<Task<()>>,
    _watch: Task<()>,
    before_compare: Option<BeforeCompare>,
}

impl EventEmitter<NotesFileEvent> for NotesFile {}

impl NotesFile {
    /// Opens the notes file at `path` of the pull request `key`, reads it and watches it. The
    /// directory is made when it is missing, so the file can be watched before it exists.
    pub fn new(fs: Arc<dyn Fs>, path: PathBuf, key: PrKey, cx: &mut Context<Self>) -> Self {
        let watch = cx.spawn({
            let fs = fs.clone();
            let path = path.clone();
            async move |this, cx| {
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                if let Err(error) = fs.create_dir(&dir).await {
                    log::warn!(
                        "could not make the notes directory {}: {error:#}",
                        dir.display()
                    );
                }
                let (mut events, _watcher) = fs.watch(&dir, NOTES_DEBOUNCE).await;
                // Read only once the watch started, so no change falls between the two.
                if this
                    .update(cx, |this, cx| this.reload(cx).detach())
                    .is_err()
                {
                    return;
                }
                let name = path.file_name().map(|name| name.to_os_string());
                while let Some(batch) = events.next().await {
                    let touches = batch
                        .iter()
                        .any(|event| event.path.file_name() == name.as_deref());
                    if touches
                        && this
                            .update(cx, |this, cx| this.schedule_reload(cx))
                            .is_err()
                    {
                        return;
                    }
                }
                log::warn!("the watcher of {} stopped", path.display());
            }
        });
        Self {
            fs,
            doc: Arc::new(NotesDoc::parse("").with_title(key.clone())),
            path,
            key,
            text: None,
            error: None,
            sequence: Arc::new(AtomicU64::new(0)),
            write_lock: Arc::new(futures::lock::Mutex::new(())),
            applied: 0,
            posting: Arc::default(),
            pending_reload: None,
            _watch: watch,
            before_compare: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn key(&self) -> &PrKey {
        &self.key
    }

    /// The parsed notes as last read or written.
    pub fn doc(&self) -> Arc<NotesDoc> {
        self.doc.clone()
    }

    /// The file's text as last read or written; `None` while there is no file.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Why the last read failed, until a read or write succeeds.
    pub fn error(&self) -> Option<&NotesFileError> {
        self.error.as_ref()
    }

    /// Runs `hook` after each temporary write and before the compare, so a test can change the
    /// file in between.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_before_compare(&mut self, hook: BeforeCompare) {
        self.before_compare = Some(hook);
    }

    fn schedule_reload(&mut self, cx: &mut Context<Self>) {
        self.pending_reload = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTES_DEBOUNCE).await;
            if let Ok(task) = this.update(cx, |this, cx| this.reload(cx)) {
                task.await.ok();
            }
        }));
    }

    /// Reads the file now. A failed read keeps the parsed notes and is reported as
    /// [`NotesFileEvent::ReadFailed`].
    pub fn reload(&mut self, cx: &mut Context<Self>) -> Task<Result<(), NotesFileError>> {
        let fs = self.fs.clone();
        let path = self.path.clone();
        let sequence = self.sequence.clone();
        cx.spawn(async move |this, cx| {
            let read = read_text(fs.as_ref(), &path).await;
            let number = sequence.fetch_add(1, Ordering::SeqCst) + 1;
            this.update(cx, |this, cx| match read {
                Ok(text) => {
                    this.error = None;
                    this.set_text(number, text, cx);
                    Ok(())
                }
                Err(error) => {
                    log::warn!("{error}");
                    this.error = Some(error.clone());
                    cx.emit(NotesFileEvent::ReadFailed(error.clone()));
                    Err(error)
                }
            })
            .unwrap_or(Err(NotesFileError::Closed))
        })
    }

    fn set_text(&mut self, number: u64, text: Option<String>, cx: &mut Context<Self>) {
        if number <= self.applied {
            return;
        }
        self.applied = number;
        if text == self.text {
            return;
        }
        self.doc =
            Arc::new(NotesDoc::parse(text.as_deref().unwrap_or("")).with_title(self.key.clone()));
        self.text = text;
        cx.emit(NotesFileEvent::Changed);
        cx.notify();
    }

    /// Applies `edit` to the notes and writes the result safely (see the module docs). The write
    /// waits for the earlier writes of this file and then reads the file from disk, so `edit`
    /// sees every write before it. `edit` may run more than once, each time on fresh text, and its
    /// last result is returned. An edit that changes nothing writes nothing. On an error nothing
    /// was written and the parsed notes are unchanged.
    pub fn apply_edit<T: Send + 'static>(
        &mut self,
        edit: impl Fn(&mut NotesDoc) -> Result<T, NoteEditError> + Send + Sync + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T, NotesFileError>> {
        let fs = self.fs.clone();
        let path = self.path.clone();
        let key = self.key.clone();
        let sequence = self.sequence.clone();
        let write_lock = self.write_lock.clone();
        let before_compare = self.before_compare.clone();
        cx.spawn(async move |this, cx| {
            let _writing = write_lock.lock().await;
            let based_on = read_text(fs.as_ref(), &path).await?;
            let outcome =
                write_with_retries(fs, &path, &key, based_on, &edit, before_compare).await?;
            if let Some(text) = outcome.written {
                let number = sequence.fetch_add(1, Ordering::SeqCst) + 1;
                this.update(cx, |this, cx| {
                    this.error = None;
                    this.set_text(number, Some(text), cx);
                    cx.emit(NotesFileEvent::Written);
                })
                .map_err(|_| NotesFileError::Closed)?;
            }
            Ok(outcome.value)
        })
    }

    /// Applies one [`NoteEdit`]; see [`Self::apply_edit`].
    pub fn apply(
        &mut self,
        edit: NoteEdit,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), NotesFileError>> {
        self.apply_edit(move |doc| doc.apply(edit.clone()), cx)
    }

    /// Writes `anchor` as the anchor of the note `target` and returns the note to draft, in one
    /// write: what re-anchoring a stale note and converting it to a pull request note do.
    pub fn move_note(
        &mut self,
        target: NoteRef,
        anchor: NoteAnchor,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), NotesFileError>> {
        self.apply_edit(
            move |doc| {
                doc.apply(NoteEdit::SetAnchor {
                    target: target.clone(),
                    anchor: anchor.clone(),
                })?;
                let moved = doc
                    .note_ref(target.index)
                    .ok_or(NoteEditError::NoSuchNote {
                        index: target.index,
                    })?;
                doc.apply(NoteEdit::SetState {
                    target: moved,
                    state: NoteState::Draft,
                })
            },
            cx,
        )
    }

    /// Removes every discarded note in one write and gives how many there were. Nothing is
    /// written when there are none.
    pub fn prune_discarded(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize, NotesFileError>> {
        self.apply_edit(
            |doc| {
                let mut removed = 0;
                for index in (0..doc.notes().len()).rev() {
                    let discarded = doc
                        .note(index)
                        .is_some_and(|note| effective_status(note).is_discarded());
                    if !discarded {
                        continue;
                    }
                    let target = doc
                        .note_ref(index)
                        .ok_or(NoteEditError::NoSuchNote { index })?;
                    doc.apply(NoteEdit::Remove { target })?;
                    removed += 1;
                }
                Ok(removed)
            },
            cx,
        )
    }

    /// Finds the notes on the files the head move changed again in `sources`: a draft or checked
    /// note whose snippet is found once is moved there, any other such note is marked stale, all
    /// in one write. Once that write succeeded (or nothing needed writing) `prev_head` is removed;
    /// after a failed write it is kept, so the move can be tried again.
    pub fn relocate(
        &mut self,
        moved: &HeadMoved,
        sources: RelocationSources,
        prev_head: Arc<dyn PrevHeadMarker>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Relocated, NotesFileError>> {
        let changed: BTreeSet<String> = moved.changed_files.iter().cloned().collect();
        let written = self.apply_edit(move |doc| relocate_notes(doc, &changed, &sources), cx);
        cx.spawn(async move |_, _| {
            let (moved, stale) = written.await?;
            let prev_head_error = prev_head.remove().await.err();
            if let Some(error) = &prev_head_error {
                log::warn!("could not remove the prev-head marker: {error}");
            }
            Ok(Relocated {
                moved,
                stale,
                prev_head_error,
            })
        })
    }

    /// Settles every `posting` note against the review threads of a refresh: posted, at its
    /// comment's address, when a thread on its file and side starts with a comment of the viewer
    /// whose text is the note's body; back to draft otherwise. A pull request note has no thread,
    /// so it goes back to draft. A note whose post is still running (between
    /// [`Self::begin_posting`] and [`Self::finish_posting`]) is left as it is. No note is dropped.
    pub fn reconcile_posting(
        &mut self,
        threads: Vec<Thread>,
        cx: &mut Context<Self>,
    ) -> Task<Result<PostingReconciled, NotesFileError>> {
        let posting = self.posting.clone();
        self.apply_edit(
            move |doc| {
                let running = lock(&posting).clone();
                reconcile_notes(doc, &threads, &running)
            },
            cx,
        )
    }

    /// Marks the notes `targets` `posted <url>` in one write, after a review that carried their
    /// text was submitted at `url`, and gives how many were marked. A note changed or removed
    /// since it was read is left as it is.
    pub fn mark_posted(
        &mut self,
        targets: Vec<NoteRef>,
        url: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize, NotesFileError>> {
        self.apply_edit(
            move |doc| {
                let mut marked = 0;
                for target in &targets {
                    let edit = NoteEdit::SetState {
                        target: target.clone(),
                        state: NoteState::Posted(url.clone()),
                    };
                    match doc.apply(edit) {
                        Ok(()) => marked += 1,
                        Err(
                            NoteEditError::TargetMismatch { .. } | NoteEditError::NoSuchNote { .. },
                        ) => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(marked)
            },
            cx,
        )
    }

    /// Whether the post of the note with id `id` runs now.
    pub fn is_posting(&self, id: &str) -> bool {
        lock(&self.posting).contains(id)
    }

    /// Marks the note `target` `posting <time>` before its post, giving it an id when it has none,
    /// and gives that id. The note must be the one `target` was taken from, unchanged; otherwise
    /// nothing is written. Until [`Self::finish_posting`], a refresh leaves the note alone.
    pub fn begin_posting(
        &mut self,
        target: NoteRef,
        time: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, NotesFileError>> {
        let posting = self.posting.clone();
        // The ids an attempt registered, so the ids of attempts that were not kept are removed.
        let registered: Arc<Mutex<Vec<String>>> = Arc::default();
        let written = self.apply_edit(
            {
                let posting = posting.clone();
                let registered = registered.clone();
                move |doc| {
                    doc.apply(NoteEdit::SetState {
                        target: target.clone(),
                        state: NoteState::Posting(time.clone()),
                    })?;
                    let id = doc
                        .note(target.index)
                        .and_then(|note| note.id())
                        .ok_or(NoteEditError::NoSuchNote {
                            index: target.index,
                        })?
                        .to_string();
                    // Registered before the write is renamed into place, so no reconcile that
                    // runs after it can see the mark without seeing the post running.
                    lock(&posting).insert(id.clone());
                    lock(&registered).push(id.clone());
                    Ok(id)
                }
            },
            cx,
        );
        cx.spawn(async move |_, _| {
            let result = written.await;
            let kept = result.as_ref().ok();
            let mut running = lock(&posting);
            for id in lock(&registered).drain(..) {
                if Some(&id) != kept {
                    running.remove(&id);
                }
            }
            drop(running);
            result
        })
    }

    /// Ends the post of the note `id` begun at `time`: writes `state` (`posted <url>`, or `draft`
    /// after a failure). Gives whether the note was found. A note no longer `posting <time>` is
    /// left as it is, except that a post that succeeded is recorded on the note with that id
    /// whatever its state, unless it is already posted. Afterwards a refresh treats the note like
    /// any other, also when this write failed.
    pub fn finish_posting(
        &mut self,
        id: String,
        time: String,
        state: NoteState,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool, NotesFileError>> {
        let posting = self.posting.clone();
        let done = id.clone();
        let written = self.apply_edit(move |doc| settle_post(doc, &id, &time, &state), cx);
        cx.spawn(async move |_, _| {
            let result = written.await;
            lock(&posting).remove(&done);
            result
        })
    }
}

/// The file's text, `None` when there is no file.
async fn read_text(fs: &dyn Fs, path: &Path) -> Result<Option<String>, NotesFileError> {
    match fs.load(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) => match fs.metadata(path).await {
            Ok(None) => Ok(None),
            _ => Err(NotesFileError::Read {
                path: path.display().to_string(),
                message: format!("{error:#}"),
            }),
        },
    }
}

fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| NOTES_FILE_NAME.to_string());
    path.with_file_name(format!(
        ".{name}{TEMP_MARKER}{}-{unique}",
        std::process::id()
    ))
}

async fn remove_temp(fs: &dyn Fs, temporary: &Path) {
    let options = RemoveOptions {
        recursive: false,
        ignore_if_not_exists: true,
    };
    if let Err(error) = fs.remove_file(temporary, options).await {
        log::warn!("could not remove {}: {error:#}", temporary.display());
    }
}

struct WriteOutcome<T> {
    value: T,
    /// The text renamed into place; `None` when the edit changed nothing.
    written: Option<String>,
}

async fn write_with_retries<T>(
    fs: Arc<dyn Fs>,
    path: &Path,
    key: &PrKey,
    mut based_on: Option<String>,
    edit: &(dyn Fn(&mut NotesDoc) -> Result<T, NoteEditError> + Send + Sync),
    before_compare: Option<BeforeCompare>,
) -> Result<WriteOutcome<T>, NotesFileError> {
    let write_error = |error: &dyn std::fmt::Display| NotesFileError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    };
    for _ in 0..=WRITE_RETRIES {
        let base = based_on.as_deref().unwrap_or("");
        let mut doc = NotesDoc::parse(base).with_title(key.clone());
        let value = edit(&mut doc)?;
        let text = doc.render();
        if text == base {
            return Ok(WriteOutcome {
                value,
                written: None,
            });
        }
        let temporary = temp_path(path);
        if let Err(error) = fs.write(&temporary, text.as_bytes()).await {
            remove_temp(fs.as_ref(), &temporary).await;
            return Err(write_error(&format!("{error:#}")));
        }
        if let Some(hook) = &before_compare {
            hook().await;
        }
        let current = match read_text(fs.as_ref(), path).await {
            Ok(current) => current,
            Err(error) => {
                remove_temp(fs.as_ref(), &temporary).await;
                return Err(error);
            }
        };
        if current == based_on {
            let options = RenameOptions {
                overwrite: true,
                ..RenameOptions::default()
            };
            return match fs.rename(&temporary, path, options).await {
                Ok(()) => Ok(WriteOutcome {
                    value,
                    written: Some(text),
                }),
                Err(error) => {
                    remove_temp(fs.as_ref(), &temporary).await;
                    Err(write_error(&format!("{error:#}")))
                }
            };
        }
        remove_temp(fs.as_ref(), &temporary).await;
        based_on = current;
    }
    Err(NotesFileError::KeptChanging {
        path: path.display().to_string(),
        attempts: WRITE_RETRIES + 1,
    })
}

/// Relocates the notes of `doc` on the files in `changed`; gives how many moved and went stale.
fn relocate_notes(
    doc: &mut NotesDoc,
    changed: &BTreeSet<String>,
    sources: &RelocationSources,
) -> Result<(usize, usize), NoteEditError> {
    let (mut moved, mut stale) = (0, 0);
    for index in 0..doc.notes().len() {
        let Some(note) = doc.note(index) else {
            continue;
        };
        let anchor = note.anchor().clone();
        let NoteAnchor::Line { path, side, .. } = &anchor else {
            continue;
        };
        if !changed.contains(path) {
            continue;
        }
        let source = match side {
            Side::Right => &sources.head,
            Side::Left => &sources.base,
        };
        let status = effective_status(note);
        // A note already stale (or posted, posting, discarded) is left as it is: not counted and
        // not edited, so a relocation that finds nothing new writes nothing.
        if !status.is_relocatable() {
            continue;
        }
        let text = source.texts.get(path).map(String::as_str).unwrap_or("");
        let snippet = note.snippet().unwrap_or_default();
        let found = relocate(&anchor, &status, snippet, text, &source.sha);
        let target = doc
            .note_ref(index)
            .ok_or(NoteEditError::NoSuchNote { index })?;
        match found {
            Relocation::NotRelocated => {}
            Relocation::Moved(new_anchor) => {
                if new_anchor != anchor {
                    doc.apply(NoteEdit::SetAnchor {
                        target,
                        anchor: new_anchor,
                    })?;
                    moved += 1;
                }
            }
            Relocation::Stale => {
                let state = status
                    .mark_stale()
                    .map(|status| status.stored())
                    .unwrap_or(NoteState::Stale);
                doc.apply(NoteEdit::SetState { target, state })?;
                stale += 1;
            }
        }
    }
    Ok((moved, stale))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Writes the end of the post of the note `id` begun at `time`; see [`NotesFile::finish_posting`].
fn settle_post(
    doc: &mut NotesDoc,
    id: &str,
    time: &str,
    state: &NoteState,
) -> Result<bool, NoteEditError> {
    let marked = NoteState::Posting(time.to_string());
    let found = doc
        .notes()
        .iter()
        .position(|note| note.id() == Some(id) && note.state() == Some(&marked))
        .or_else(|| {
            matches!(state, NoteState::Posted(_))
                .then(|| {
                    doc.notes().iter().position(|note| {
                        note.id() == Some(id) && !matches!(note.state(), Some(NoteState::Posted(_)))
                    })
                })
                .flatten()
        });
    let Some(index) = found else {
        return Ok(false);
    };
    let target = doc
        .note_ref(index)
        .ok_or(NoteEditError::NoSuchNote { index })?;
    doc.apply(NoteEdit::SetState {
        target,
        state: state.clone(),
    })?;
    Ok(true)
}

/// The address of the comment a `posting` note was posted as, when the threads have it: the
/// first comment of a thread on its file and side, by the viewer, whose text is the note's body
/// (line endings and surrounding blank space aside). A pull request note has none.
pub fn posted_url(anchor: &NoteAnchor, body: &str, threads: &[Thread]) -> Option<String> {
    let NoteAnchor::Line { path, side, .. } = anchor else {
        return None;
    };
    let body = body.replace("\r\n", "\n");
    let body = body.trim();
    threads
        .iter()
        .filter(|thread| thread.path == *path && thread.side == *side)
        .filter_map(|thread| thread.comments.first())
        .find(|comment| comment.by_viewer && comment.body.replace("\r\n", "\n").trim() == body)
        .map(|comment| comment.url.clone())
}

fn reconcile_notes(
    doc: &mut NotesDoc,
    threads: &[Thread],
    running: &BTreeSet<String>,
) -> Result<PostingReconciled, NoteEditError> {
    let mut reconciled = PostingReconciled::default();
    for index in 0..doc.notes().len() {
        let Some(note) = doc.note(index) else {
            continue;
        };
        if !matches!(note.state(), Some(NoteState::Posting(_)))
            || note.id().is_some_and(|id| running.contains(id))
        {
            continue;
        }
        let state = match posted_url(note.anchor(), note.body(), threads) {
            Some(url) => {
                reconciled.posted += 1;
                NoteState::Posted(url)
            }
            None => {
                reconciled.back_to_draft += 1;
                NoteState::Draft
            }
        };
        let target = doc
            .note_ref(index)
            .ok_or(NoteEditError::NoSuchNote { index })?;
        doc.apply(NoteEdit::SetState { target, state })?;
    }
    Ok(reconciled)
}
