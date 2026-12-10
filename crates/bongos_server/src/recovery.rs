//! Recovery files: a copy of every unsaved buffer the session holds, kept on disk so a crash or
//! a signal never loses an edit.
//!
//! Each dirty held buffer is written to `<data dir>/recovery/<key>.json` one second after its last
//! edit, where the key is a hash of the buffer's path (or of its id when it has no file). A file
//! is written to a temporary file in the same directory and renamed over the old one, so a reader
//! sees the old copy or the new one, never part of one. The file goes away when the buffer is
//! saved, killed or discarded. When the app quits every dirty held buffer is written at once.
//!
//! The session tells the store which buffers to watch, and only while it is active, so with the
//! server off nothing is ever written.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task, WeakEntity};
use language::{Buffer, BufferEvent, BufferId};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use workspace::SessionProjects;

/// How long after a buffer's last edit its recovery file is written.
pub const RECOVERY_DEBOUNCE: Duration = Duration::from_secs(1);

/// What a recovery file holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryRecord {
    /// The buffer's file, when it has one.
    pub path: Option<PathBuf>,
    /// The buffer's whole text.
    pub text: String,
    /// The modification time of the file when the buffer last loaded or saved it, if known.
    pub base_mtime: Option<fs::MTime>,
    /// When the copy was taken.
    pub saved_at: SystemTime,
}

/// Where the recovery directory lives.
#[derive(Clone, Debug)]
pub enum DataDir {
    /// The app's data directory (`paths::data_dir`), which follows a custom data dir override.
    App,
    /// A given directory.
    At(PathBuf),
}

impl DataDir {
    /// The recovery directory under this data directory.
    pub fn recovery_dir(&self) -> PathBuf {
        match self {
            DataDir::App => paths::data_dir().join("recovery"),
            DataDir::At(dir) => dir.join("recovery"),
        }
    }
}

/// Runs between writing the temporary file and renaming it into place; an error stops the
/// rename. Only tests set it.
pub(crate) type BeforeRename = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

enum Op {
    Write { key: String, record: RecoveryRecord },
    Remove { key: String },
    Barrier(oneshot::Sender<()>),
}

pub struct RecoveryStore {
    tracked: HashMap<BufferId, Tracked>,
    ops: mpsc::UnboundedSender<Op>,
    #[cfg_attr(not(test), allow(dead_code))]
    before_rename: Arc<Mutex<Option<BeforeRename>>>,
    _writer: Task<()>,
    _quit: Subscription,
}

struct Tracked {
    buffer: WeakEntity<Buffer>,
    key: String,
    /// Whether a write was queued since the file was last removed.
    on_disk: bool,
    pending: Option<Task<()>>,
    _subscription: Subscription,
}

struct GlobalRecoveryStore(Entity<RecoveryStore>);

impl Global for GlobalRecoveryStore {}

pub(crate) fn init(data_dir: DataDir, cx: &mut App) {
    let store = cx.new(|cx| {
        let (ops, receiver) = mpsc::unbounded();
        let before_rename = Arc::new(Mutex::new(None));
        let writer = cx.background_spawn(run_writer(data_dir, receiver, before_rename.clone()));
        RecoveryStore {
            tracked: HashMap::default(),
            ops,
            before_rename,
            _writer: writer,
            _quit: cx.on_app_quit(RecoveryStore::flush),
        }
    });
    cx.set_global(GlobalRecoveryStore(store));
}

impl RecoveryStore {
    /// The store, once [`crate::init`] has run.
    pub fn global(cx: &App) -> Option<Entity<RecoveryStore>> {
        cx.try_global::<GlobalRecoveryStore>()
            .map(|global| global.0.clone())
    }

    /// Starts keeping a recovery file for `buffer` while it has unsaved edits.
    pub fn track(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let id = buffer.read(cx).remote_id();
        if self.tracked.contains_key(&id) {
            return;
        }
        let subscription = cx.subscribe(
            buffer,
            |this, buffer, event: &BufferEvent, cx| match event {
                BufferEvent::Edited { .. }
                | BufferEvent::DirtyChanged
                | BufferEvent::Saved
                | BufferEvent::Reloaded
                | BufferEvent::FileHandleChanged => this.refresh(&buffer, cx),
                _ => {}
            },
        );
        self.tracked.insert(
            id,
            Tracked {
                buffer: buffer.downgrade(),
                key: recovery_key(buffer.read(cx), cx),
                on_disk: false,
                pending: None,
                _subscription: subscription,
            },
        );
        self.refresh(buffer, cx);
    }

    /// Stops watching `buffer` and deletes its recovery file: the buffer was killed or its edits
    /// were discarded.
    pub fn remove(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let id = buffer.read(cx).remote_id();
        if let Some(tracked) = self.tracked.remove(&id) {
            self.send(Op::Remove { key: tracked.key });
        }
    }

    /// Stops watching every buffer, deleting their recovery files.
    pub fn remove_all(&mut self) {
        for (_, tracked) in std::mem::take(&mut self.tracked) {
            self.send(Op::Remove { key: tracked.key });
        }
    }

    /// Writes `buffer`'s recovery file now, without waiting for the debounce, or deletes it when
    /// the buffer has no unsaved edits.
    pub fn write_now(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let buffer = buffer.read(cx);
        let id = buffer.remote_id();
        let Some(tracked) = self.tracked.get_mut(&id) else {
            return;
        };
        tracked.pending = None;
        if buffer.is_dirty() {
            tracked.on_disk = true;
            let op = Op::Write {
                key: tracked.key.clone(),
                record: record(buffer, cx),
            };
            self.send(op);
        } else if std::mem::take(&mut tracked.on_disk) {
            let op = Op::Remove {
                key: tracked.key.clone(),
            };
            self.send(op);
        }
    }

    /// Writes every watched buffer with unsaved edits at once. The returned future resolves once
    /// every write queued so far finished (or failed, which is logged).
    ///
    /// The unsaved buffers the shared projects keep for closed windows are watched first: the
    /// session holds them too, though no editor tab of one buffer handed them over (a multibuffer
    /// tab showed them, for one).
    pub fn flush(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        for buffer in SessionProjects::dirty_kept_buffers(cx) {
            self.track(&buffer, cx);
        }
        let buffers = self
            .tracked
            .values()
            .filter_map(|tracked| tracked.buffer.upgrade())
            .collect::<Vec<_>>();
        for buffer in buffers {
            self.write_now(&buffer, cx);
        }
        let (done, finished) = oneshot::channel();
        self.send(Op::Barrier(done));
        async move {
            finished.await.ok();
        }
    }

    #[cfg(test)]
    pub(crate) fn set_before_rename(&self, hook: Option<BeforeRename>) {
        *self.before_rename.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Follows an event of a watched buffer: a new path moves the file, an edit restarts the
    /// debounce, and a buffer without unsaved edits loses its file.
    fn refresh(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let snapshot = buffer.read(cx);
        let id = snapshot.remote_id();
        let key = recovery_key(snapshot, cx);
        let dirty = snapshot.is_dirty();
        let Some(tracked) = self.tracked.get_mut(&id) else {
            return;
        };
        let mut ops = Vec::new();
        if tracked.key != key {
            let old = std::mem::replace(&mut tracked.key, key);
            if std::mem::take(&mut tracked.on_disk) {
                ops.push(Op::Remove { key: old });
            }
        }
        if dirty {
            let weak = buffer.downgrade();
            tracked.pending = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RECOVERY_DEBOUNCE).await;
                write_after_debounce(this, weak, cx);
            }));
        } else {
            tracked.pending = None;
            if std::mem::take(&mut tracked.on_disk) {
                ops.push(Op::Remove {
                    key: tracked.key.clone(),
                });
            }
        }
        for op in ops {
            self.send(op);
        }
    }

    fn send(&self, op: Op) {
        if self.ops.unbounded_send(op).is_err() {
            log::error!("the recovery file writer stopped");
        }
    }
}

fn write_after_debounce(
    this: WeakEntity<RecoveryStore>,
    buffer: WeakEntity<Buffer>,
    cx: &mut gpui::AsyncApp,
) {
    let Some(buffer) = buffer.upgrade() else {
        return;
    };
    this.update(cx, |this, cx| this.write_now(&buffer, cx)).ok();
}

/// The file name (without `.json`) of a buffer's recovery file: a hash of its path, or of its id
/// when it has no file.
fn recovery_key(buffer: &Buffer, cx: &App) -> String {
    let source = match buffer_path(buffer, cx) {
        Some(path) => format!("path:{}", path.to_string_lossy()),
        // Buffer ids start over in every run, so this key can name a file a crashed run left
        // behind for a different buffer. Restoring recovery files must run before any buffer is
        // tracked, or tracking an untitled buffer can overwrite or remove that file.
        None => format!("buffer:{}", buffer.remote_id().to_proto()),
    };
    let digest = Sha256::digest(source.as_bytes());
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn buffer_path(buffer: &Buffer, cx: &App) -> Option<PathBuf> {
    let file = buffer.file()?;
    Some(match file.as_local() {
        Some(local) => local.abs_path(cx),
        None => file.full_path(cx),
    })
}

fn record(buffer: &Buffer, cx: &App) -> RecoveryRecord {
    RecoveryRecord {
        path: buffer_path(buffer, cx),
        text: buffer.text(),
        base_mtime: buffer.saved_mtime(),
        saved_at: SystemTime::now(),
    }
}

/// The path of the recovery file for `key` in `dir`.
pub fn recovery_file(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.json"))
}

/// Applies the queued operations one at a time, so a later write or removal of a file always
/// lands after an earlier one.
async fn run_writer(
    data_dir: DataDir,
    mut ops: mpsc::UnboundedReceiver<Op>,
    before_rename: Arc<Mutex<Option<BeforeRename>>>,
) {
    while let Some(op) = ops.next().await {
        match op {
            Op::Write { key, record } => {
                let hook = before_rename
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let dir = data_dir.recovery_dir();
                if let Err(error) = write_file(&dir, &key, &record, hook.as_ref()) {
                    log::error!("could not write the recovery file {key}: {error:#}");
                }
            }
            Op::Remove { key } => {
                let file = recovery_file(&data_dir.recovery_dir(), &key);
                match std::fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        log::error!("could not remove the recovery file {file:?}: {error}");
                    }
                }
            }
            Op::Barrier(done) => {
                done.send(()).ok();
            }
        }
    }
}

/// Writes `record` to a temporary file in `dir` and renames it over the recovery file, creating
/// `dir` when needed.
fn write_file(
    dir: &Path,
    key: &str,
    record: &RecoveryRecord,
    before_rename: Option<&BeforeRename>,
) -> Result<()> {
    let contents = serde_json::to_vec(record).context("serializing the buffer")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {dir:?}"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".")
        .suffix(".tmp")
        .tempfile_in(dir)
        .with_context(|| format!("creating a temporary file in {dir:?}"))?;
    temp.write_all(&contents)?;
    temp.as_file().sync_all()?;
    if let Some(hook) = before_rename {
        hook(temp.path())?;
    }
    temp.persist(recovery_file(dir, key))
        .context("renaming the temporary file")?;
    // The rename lasts through a power loss only once the directory is synced.
    #[cfg(unix)]
    if let Err(error) = std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        log::warn!("could not sync the recovery directory {dir:?}: {error}");
    }
    Ok(())
}
