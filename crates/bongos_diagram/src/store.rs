//! The diagram store: the global [`DiagramStore`] lists the diagrams of each task it was asked
//! about (`diagrams/*.canvas` in the task's directory), loads and parses them, watches the
//! directory and reads it again [`DEBOUNCE`] after it changes, and writes every edit with the
//! compare before rename of [`disk::write_edits`], so an edit made outside bongos is kept unless it
//! lands in the instant between that compare and the rename.
//!
//! The writes of every window go through the one store's writer, one at a time and in the order
//! they were submitted; each applies its edits to the file as it is on disk when its turn comes.
//! A process-wide lock also keeps the writes of another store, or of a note rename made without
//! one, from running at the same time. An edit that could not be written (the file kept
//! changing, or a read or write failed) is kept in memory in [`DiagramStore::pending`] with the
//! error, and the file is left as it was. A task with no `diagrams` directory lists no diagrams;
//! the directory is made by the first write.
//!
//! After each write the diagram's description in the task's `artifacts.toml` is updated through the
//! work store's writer, and only the description: visibility is changed only by
//! [`artifacts::toggle_human_only`]. Renaming a box note updates the box's `bongos.note` through a
//! registered reference rewriter.

#[path = "store_artifacts.rs"]
pub mod artifacts;
#[path = "store_disk.rs"]
pub mod disk;
#[path = "store_edit.rs"]
pub mod edit;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bongos_diagram_model::Diagram;
use bongos_notes::{ReferenceRewriter, add_reference_rewriter};
use fs::Fs;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::lock::Mutex as AsyncMutex;
use gpui::{App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global, Task};

use disk::{DiagramSummary, WriteFailure, Written};
use edit::DiagramEdit;

/// How long after a change on disk the diagrams of a task are read again; changes within it are
/// read once.
pub const DEBOUNCE: Duration = Duration::from_millis(100);

/// Held across each whole write, by every store's writer and by a rewrite made without a store,
/// so the writes of this process run one at a time. Awaited, so a waiting write holds no thread.
static WRITE_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// One write queued on a store's writer.
struct WriteJob {
    path: PathBuf,
    edits: Vec<DiagramEdit>,
    hook: Option<BeforeCompare>,
    reply: oneshot::Sender<Result<Written, WriteFailure>>,
}

/// A store's writer: one background task taking the writes in the order they were queued.
struct Writer {
    jobs: mpsc::UnboundedSender<WriteJob>,
    _task: Task<()>,
}

/// What the store tells its subscribers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagramEvent {
    /// The list, a loaded diagram or the pending edits of the task in `task_dir` changed.
    Changed { task_dir: PathBuf },
}

/// Edits that could not be written, kept so they are not lost.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingEdit {
    pub slug: String,
    pub edits: Vec<DiagramEdit>,
    pub error: WriteFailure,
}

/// The diagram the owner works on now, which `diagram: toggle human-only` acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveDiagram {
    pub task_id: String,
    pub task_dir: PathBuf,
    pub slug: String,
}

type BeforeCompare = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

struct TaskDiagrams {
    list: Vec<DiagramSummary>,
    error: Option<String>,
    loaded: HashMap<String, Arc<Diagram>>,
    pending: Vec<PendingEdit>,
    /// The proposal files next to the canvases as last seen, see [`crate::watcher`].
    proposals: Vec<crate::watcher::Stamp>,
    reload: Option<Task<()>>,
    _watch: Task<()>,
}

/// The diagrams of the tasks bongos looked at; see the module documentation.
pub struct DiagramStore {
    fs: Arc<dyn Fs>,
    tasks: HashMap<PathBuf, TaskDiagrams>,
    active: Option<ActiveDiagram>,
    /// The open tabs, oldest first, each with the diagram it shows.
    viewers: Vec<(EntityId, ActiveDiagram)>,
    state_dir: Option<PathBuf>,
    before_compare: Option<BeforeCompare>,
    writer: Option<Writer>,
    /// How many kept writes ([`Self::edit`], retries included) are in flight per task directory
    /// and slug; see [`Self::is_writing`].
    writing: HashMap<(PathBuf, String), usize>,
}

impl EventEmitter<DiagramEvent> for DiagramStore {}

struct GlobalDiagramStore(Entity<DiagramStore>);

impl Global for GlobalDiagramStore {}

impl DiagramStore {
    pub fn new(fs: Arc<dyn Fs>) -> Self {
        Self {
            fs,
            tasks: HashMap::new(),
            active: None,
            viewers: Vec::new(),
            state_dir: None,
            before_compare: None,
            writer: None,
            writing: HashMap::new(),
        }
    }

    /// The global store, once [`Self::install`] has run.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalDiagramStore>()
            .map(|global| global.0.clone())
    }

    /// Makes the global store, watching with `fs`, or returns the one already made.
    pub fn install(fs: Arc<dyn Fs>, cx: &mut App) -> Entity<Self> {
        if let Some(store) = Self::global(cx) {
            return store;
        }
        let store = cx.new(|_| Self::new(fs));
        cx.set_global(GlobalDiagramStore(store.clone()));
        store
    }

    /// The file system the store watches with.
    pub fn fs(&self) -> Arc<dyn Fs> {
        self.fs.clone()
    }

    /// The diagrams of the task in `task_dir`, by slug, as last read. Empty until
    /// [`Self::open_task`] read them.
    pub fn diagrams(&self, task_dir: &Path) -> &[DiagramSummary] {
        self.tasks
            .get(task_dir)
            .map_or(&[], |task| task.list.as_slice())
    }

    /// Why the last listing of the task in `task_dir` failed, until one succeeds.
    pub fn list_error(&self, task_dir: &Path) -> Option<&str> {
        self.tasks.get(task_dir)?.error.as_deref()
    }

    /// The diagram `slug` of the task in `task_dir` as last loaded or written.
    pub fn diagram(&self, task_dir: &Path, slug: &str) -> Option<Arc<Diagram>> {
        self.tasks.get(task_dir)?.loaded.get(slug).cloned()
    }

    /// The edits of the task in `task_dir` that could not be written, oldest first.
    pub fn pending(&self, task_dir: &Path) -> &[PendingEdit] {
        self.tasks
            .get(task_dir)
            .map_or(&[], |task| task.pending.as_slice())
    }

    /// Whether an edit of the diagram `slug` of the task in `task_dir` that is kept on a failure
    /// ([`Self::edit`], or a retry of a pending one) is being written. Such a write may still fail
    /// and come back in [`Self::pending`], so an undo waits for it.
    pub fn is_writing(&self, task_dir: &Path, slug: &str) -> bool {
        self.writing
            .contains_key(&(task_dir.to_path_buf(), slug.to_string()))
    }

    pub fn active(&self) -> Option<&ActiveDiagram> {
        self.active.as_ref()
    }

    pub fn set_active(&mut self, active: Option<ActiveDiagram>) {
        self.active = active;
    }

    /// Notes that the tab `view` shows `active`, and makes it the active diagram.
    pub fn attach_view(&mut self, view: EntityId, active: ActiveDiagram) {
        self.viewers.retain(|(id, _)| *id != view);
        self.viewers.push((view, active.clone()));
        self.active = Some(active);
    }

    /// Notes that the tab `view` closed. The active diagram stays while another tab shows it;
    /// when none does, the diagram of the newest tab left is active, else none is.
    pub fn detach_view(&mut self, view: EntityId) {
        let Some(position) = self.viewers.iter().position(|(id, _)| *id == view) else {
            return;
        };
        let (_, closed) = self.viewers.remove(position);
        if self.active.as_ref() == Some(&closed)
            && !self.viewers.iter().any(|(_, shown)| *shown == closed)
        {
            self.active = self.viewers.last().map(|(_, shown)| shown.clone());
        }
    }

    /// The directory of the per-user view state files.
    pub fn state_dir(&self) -> PathBuf {
        self.state_dir
            .clone()
            .unwrap_or_else(crate::view_state::default_state_dir)
    }

    /// Keeps the view state files in `dir` instead of the data directory.
    pub fn set_state_dir(&mut self, dir: PathBuf) {
        self.state_dir = Some(dir);
    }

    /// Runs `hook` with the canvas path after each temporary write and before the compare, so a
    /// test can change the file in between or fail the write there.
    #[cfg(test)]
    pub(crate) fn set_before_compare(&mut self, hook: Option<BeforeCompare>) {
        self.before_compare = hook;
    }

    /// Starts listing and watching the diagrams of the task in `task_dir`, once. The listing
    /// happens once the watch started, so no change falls between the two.
    pub fn open_task(&mut self, task_dir: &Path, cx: &mut Context<Self>) {
        if self.tasks.contains_key(task_dir) {
            return;
        }
        let watch = self.watch(task_dir.to_path_buf(), cx);
        self.tasks.insert(
            task_dir.to_path_buf(),
            TaskDiagrams {
                list: Vec::new(),
                error: None,
                loaded: HashMap::new(),
                pending: Vec::new(),
                proposals: Vec::new(),
                reload: None,
                _watch: watch,
            },
        );
    }

    /// Watches the task's directory, for the `diagrams` directory to appear, and the `diagrams`
    /// directory once it is there.
    fn watch(&self, task_dir: PathBuf, cx: &mut Context<Self>) -> Task<()> {
        let fs = self.fs.clone();
        cx.spawn(async move |this, cx| {
            let diagrams = disk::diagrams_dir(&task_dir);
            let (mut events, watcher) = fs.watch(&task_dir, DEBOUNCE).await;
            let mut watching_diagrams = diagrams.is_dir() && watcher.add(&diagrams).is_ok();
            let reload = |cx: &mut gpui::AsyncApp| {
                this.update(cx, |this, cx| this.reload(&task_dir, cx).detach())
                    .is_ok()
            };
            if !reload(cx) {
                return;
            }
            while let Some(batch) = events.next().await {
                if !batch.iter().any(|event| event.path.starts_with(&diagrams)) {
                    continue;
                }
                if !watching_diagrams && diagrams.is_dir() {
                    watching_diagrams = watcher.add(&diagrams).is_ok();
                }
                if this
                    .update(cx, |this, cx| this.schedule_reload(&task_dir, cx))
                    .is_err()
                {
                    return;
                }
            }
            log::warn!("the diagram watcher of {} stopped", task_dir.display());
        })
    }

    fn schedule_reload(&mut self, task_dir: &Path, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.get_mut(task_dir) else {
            return;
        };
        let dir = task_dir.to_path_buf();
        task.reload = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            if let Ok(reload) = this.update(cx, |this, cx| this.reload(&dir, cx)) {
                reload.await;
            }
        }));
    }

    /// Lists the diagrams of the task in `task_dir` again and reads every loaded one again.
    /// Emits [`DiagramEvent::Changed`] when anything differs.
    pub fn reload(&mut self, task_dir: &Path, cx: &mut Context<Self>) -> Task<()> {
        let dir = task_dir.to_path_buf();
        let slugs: Vec<String> = self
            .tasks
            .get(task_dir)
            .map(|task| task.loaded.keys().cloned().collect())
            .unwrap_or_default();
        let read = cx.background_spawn({
            let dir = dir.clone();
            async move {
                let list = disk::list(&dir);
                let proposals = crate::watcher::stamps(&dir);
                let loaded: Vec<(String, Result<Option<Diagram>, WriteFailure>)> = slugs
                    .into_iter()
                    .map(|slug| {
                        let diagram = disk::load(&disk::canvas_path(&dir, &slug));
                        (slug, diagram)
                    })
                    .collect();
                (list, loaded, proposals)
            }
        });
        cx.spawn(async move |this, cx| {
            let (list, loaded, proposals) = read.await;
            this.update(cx, |this, cx| {
                let Some(task) = this.tasks.get_mut(&dir) else {
                    return;
                };
                let mut changed = task.proposals != proposals;
                task.proposals = proposals;
                match list {
                    Ok(list) => {
                        changed |= task.list != list || task.error.is_some();
                        task.list = list;
                        task.error = None;
                    }
                    Err(error) => {
                        let error = format!("could not list {}: {error}", dir.display());
                        log::warn!("{error}");
                        changed |= task.error.as_ref() != Some(&error);
                        task.error = Some(error);
                    }
                }
                for (slug, diagram) in loaded {
                    match diagram {
                        Ok(Some(diagram)) => {
                            if task.loaded.get(&slug).is_none_or(|old| **old != diagram) {
                                task.loaded.insert(slug, Arc::new(diagram));
                                changed = true;
                            }
                        }
                        Ok(None) => changed |= task.loaded.remove(&slug).is_some(),
                        // A file that cannot be read now keeps the diagram last read.
                        Err(error) => log::warn!("{error}"),
                    }
                }
                if changed {
                    cx.emit(DiagramEvent::Changed { task_dir: dir });
                    cx.notify();
                }
            })
            .ok();
        })
    }

    /// Reads and parses the diagram `slug` of the task in `task_dir`; a diagram with no file yet is
    /// empty. Starts watching the task when it was not.
    pub fn load(
        &mut self,
        task_dir: &Path,
        slug: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<Diagram>, WriteFailure>> {
        self.open_task(task_dir, cx);
        let dir = task_dir.to_path_buf();
        let slug = slug.to_string();
        let path = disk::canvas_path(&dir, &slug);
        let read = cx.background_spawn(async move { disk::load(&path) });
        cx.spawn(async move |this, cx| {
            let diagram = Arc::new(read.await?.unwrap_or_default());
            this.update(cx, |this, cx| {
                if let Some(task) = this.tasks.get_mut(&dir) {
                    task.loaded.insert(slug, diagram.clone());
                    cx.emit(DiagramEvent::Changed { task_dir: dir });
                    cx.notify();
                }
            })
            .ok();
            Ok(diagram)
        })
    }

    /// Applies `edits` to the diagram `slug` of the task in `task_dir` and writes it, after every
    /// write queued before it on this store, in the order they were queued. On a failure the edits
    /// are kept in [`Self::pending`], unless they do not apply to the file ([`WriteFailure::Edit`]),
    /// which no retry would change: those are dropped.
    pub fn edit(
        &mut self,
        task_dir: &Path,
        slug: &str,
        edits: Vec<DiagramEdit>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<Diagram>, WriteFailure>> {
        self.write_edits(task_dir, slug, edits, true, cx)
    }

    /// [`Self::edit`] for edits that are not kept when their write fails: the caller tries them
    /// again itself, or not at all (an undo moves the history only once its write went through).
    pub fn edit_once(
        &mut self,
        task_dir: &Path,
        slug: &str,
        edits: Vec<DiagramEdit>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<Diagram>, WriteFailure>> {
        self.write_edits(task_dir, slug, edits, false, cx)
    }

    fn write_edits(
        &mut self,
        task_dir: &Path,
        slug: &str,
        edits: Vec<DiagramEdit>,
        keep: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Arc<Diagram>, WriteFailure>> {
        self.open_task(task_dir, cx);
        let dir = task_dir.to_path_buf();
        let slug = slug.to_string();
        if keep {
            *self.writing.entry((dir.clone(), slug.clone())).or_default() += 1;
        }
        let (reply, written) = oneshot::channel();
        let job = WriteJob {
            path: disk::canvas_path(&dir, &slug),
            edits: edits.clone(),
            hook: self.before_compare.clone(),
            reply,
        };
        // A send fails only when the writer stopped; the dropped reply then reports it below.
        self.writer(cx).jobs.unbounded_send(job).ok();
        cx.spawn(async move |this, cx| {
            let written = written.await.unwrap_or_else(|_| {
                Err(WriteFailure::Write(
                    "the diagram writer stopped".to_string(),
                ))
            });
            let result = this.update(cx, |this, cx| {
                this.finish_edit(&dir, slug, edits, written, keep, cx)
            });
            result.unwrap_or(Err(WriteFailure::Write(
                "the diagram store closed".to_string(),
            )))
        })
    }

    /// The store's writer, started on the first write.
    fn writer(&mut self, cx: &mut Context<Self>) -> &Writer {
        self.writer.get_or_insert_with(|| {
            let (jobs, mut queue) = mpsc::unbounded::<WriteJob>();
            let task = cx.background_spawn(async move {
                while let Some(job) = queue.next().await {
                    let written = write_locked(&job.path, &job.edits, job.hook.as_ref()).await;
                    job.reply.send(written).ok();
                }
            });
            Writer { jobs, _task: task }
        })
    }

    fn finish_edit(
        &mut self,
        dir: &Path,
        slug: String,
        edits: Vec<DiagramEdit>,
        written: Result<Written, WriteFailure>,
        keep: bool,
        cx: &mut Context<Self>,
    ) -> Result<Arc<Diagram>, WriteFailure> {
        if keep {
            let key = (dir.to_path_buf(), slug.clone());
            if let Some(count) = self.writing.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    self.writing.remove(&key);
                }
            }
        }
        let task = self.tasks.get_mut(dir);
        let result = match written {
            Ok(written) => {
                let diagram = Arc::new(written.diagram);
                if let Some(task) = task {
                    task.loaded.insert(slug.clone(), diagram.clone());
                }
                if written.wrote {
                    artifacts::describe(dir, &slug, diagram.nodes.len(), cx);
                }
                Ok(diagram)
            }
            Err(error) => {
                log::warn!("could not write the diagram {slug}: {error}");
                // Edits that do not fit the file (their box is gone) would fail on every retry.
                if let Some(task) = task
                    && keep
                    && !matches!(error, WriteFailure::Edit(_))
                {
                    task.pending.push(PendingEdit {
                        slug,
                        edits,
                        error: error.clone(),
                    });
                }
                Err(error)
            }
        };
        cx.emit(DiagramEvent::Changed {
            task_dir: dir.to_path_buf(),
        });
        cx.notify();
        self.reload(dir, cx).detach();
        result
    }

    /// Tries the pending edits of the task in `task_dir` again, oldest first. An edit that fails
    /// again is pending again.
    pub fn retry_pending(
        &mut self,
        task_dir: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Vec<Result<Arc<Diagram>, WriteFailure>>> {
        let pending = self
            .tasks
            .get_mut(task_dir)
            .map(|task| std::mem::take(&mut task.pending))
            .unwrap_or_default();
        let writes: Vec<_> = pending
            .into_iter()
            .map(|pending| self.edit(task_dir, &pending.slug, pending.edits, cx))
            .collect();
        cx.background_spawn(futures::future::join_all(writes))
    }

    /// Gives every box of the task's diagrams whose note is `old` the note `new` (both relative to
    /// `task_dir`). Diagrams without such a box are not written.
    pub fn rename_note(
        &mut self,
        task_dir: &Path,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let dir = task_dir.to_path_buf();
        let (old, new) = (old.to_string(), new.to_string());
        let find = cx.background_spawn({
            let (dir, old) = (dir.clone(), old.clone());
            async move { slugs_with_note(&dir, &old) }
        });
        cx.spawn(async move |this, cx| {
            let slugs = find.await;
            for slug in slugs {
                let edit = DiagramEdit::RenameNote {
                    old: old.clone(),
                    new: new.clone(),
                };
                let Ok(write) = this.update(cx, |this, cx| this.edit(&dir, &slug, vec![edit], cx))
                else {
                    return;
                };
                write.await.ok();
            }
        })
    }
}

/// [`disk::write_edits`] under the process-wide write lock.
async fn write_locked(
    path: &Path,
    edits: &[DiagramEdit],
    hook: Option<&BeforeCompare>,
) -> Result<Written, WriteFailure> {
    let _guard = WRITE_LOCK.lock().await;
    disk::write_edits(path, edits, &|| match hook {
        Some(hook) => hook(path),
        None => Ok(()),
    })
}

/// The slugs of the diagrams of `task_dir` with a box whose note is `note`.
fn slugs_with_note(task_dir: &Path, note: &str) -> Vec<String> {
    let Ok(list) = disk::list(task_dir) else {
        return Vec::new();
    };
    list.into_iter()
        .filter(|summary| {
            disk::load(&summary.path)
                .ok()
                .flatten()
                .is_some_and(|diagram| {
                    diagram.nodes.iter().any(|node| {
                        node.bongos
                            .as_ref()
                            .is_some_and(|meta| meta.note.as_deref() == Some(note))
                    })
                })
        })
        .map(|summary| summary.slug)
        .collect()
}

/// The path of `path` relative to `dir` as a note path is written in a canvas, with `/` between
/// names; `None` when it is not under `dir` or not valid text.
fn relative_note(dir: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(dir).ok()?;
    let names: Option<Vec<&str>> = relative
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect();
    Some(names?.join("/"))
}

/// Keeps the `bongos.note` of the boxes of a task's diagrams pointing at a note that moved.
struct CanvasNoteRewriter;

impl ReferenceRewriter for CanvasNoteRewriter {
    fn rewrite(&self, scope_dir: &Path, old: &Path, new: &Path, cx: &mut App) {
        let (Some(old), Some(new)) = (relative_note(scope_dir, old), relative_note(scope_dir, new))
        else {
            // A note moved to another task: its path cannot be written relative to this one.
            return;
        };
        if let Some(store) = DiagramStore::global(cx) {
            store.update(cx, |store, cx| {
                store.rename_note(scope_dir, &old, &new, cx).detach()
            });
            return;
        }
        let dir = scope_dir.to_path_buf();
        cx.background_spawn(async move {
            for slug in slugs_with_note(&dir, &old) {
                let edit = DiagramEdit::RenameNote {
                    old: old.clone(),
                    new: new.clone(),
                };
                if let Err(error) =
                    write_locked(&disk::canvas_path(&dir, &slug), &[edit], None).await
                {
                    log::warn!("could not update the notes of the diagram {slug}: {error}");
                }
            }
        })
        .detach();
    }
}

/// Registers this part of diagrams: the rewriter that keeps box notes linked when they move.
pub fn register(cx: &mut App) {
    add_reference_rewriter(Arc::new(CanvasNoteRewriter), cx);
}

#[cfg(test)]
#[path = "store_artifacts_tests.rs"]
mod artifacts_tests;
#[cfg(test)]
#[path = "store_disk_tests.rs"]
mod disk_tests;
#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
