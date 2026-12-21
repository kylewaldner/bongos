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
//!
//! The hidden buffers a session restores ([`bongos_buffers::restore`]) keep their own copy of a
//! dirty file's text, with the key of the recovery file that holds the same text. The store lends
//! those keys through a [`RecoveryLink`], and when a restore brings a file's text back it is told
//! so: the recovery file of an earlier run holding that same text is then not offered again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use bongos_buffers::restore::RecoveryLink;
use editor::Editor;
use futures::channel::{mpsc, oneshot};
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity,
    WindowHandle,
};
use language::{Buffer, BufferEvent, BufferId};
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use sha2::{Digest as _, Sha256};
use workspace::{MultiWorkspace, SessionProjects};

use crate::{ServerSettings, Session};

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
        self.base().join("recovery")
    }

    /// Where the recovery files an earlier run left wait for the person's answer to the offer,
    /// apart from the files this run writes.
    pub fn offered_dir(&self) -> PathBuf {
        self.base().join("recovery-offered")
    }

    fn base(&self) -> PathBuf {
        match self {
            DataDir::App => paths::data_dir().clone(),
            DataDir::At(dir) => dir.clone(),
        }
    }
}

/// Runs between writing the temporary file and renaming it into place; an error stops the
/// rename. Only tests set it.
pub(crate) type BeforeRename = Arc<dyn Fn(&Path) -> std::io::Result<()> + Send + Sync>;

enum Op {
    Write {
        key: String,
        record: RecoveryRecord,
    },
    Remove {
        key: String,
    },
    /// Moves the files in the recovery directory to the offered directory.
    SetAside,
    Barrier(oneshot::Sender<()>),
}

pub struct RecoveryStore {
    data_dir: DataDir,
    tracked: HashMap<BufferId, Tracked>,
    ops: mpsc::UnboundedSender<Op>,
    /// Whether this process took the instance lock free, so the files an earlier run left in the
    /// recovery directory are its to set aside.
    owns_leftovers: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    before_rename: Arc<Mutex<Option<BeforeRename>>>,
    /// The texts a restore of hidden buffers brought back, by recovery key: the files an earlier
    /// run left under the key with the same text are not offered.
    restored: Vec<(String, String)>,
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
        let writer = cx.background_spawn(run_writer(
            data_dir.clone(),
            receiver,
            before_rename.clone(),
        ));
        RecoveryStore {
            data_dir,
            tracked: HashMap::default(),
            ops,
            owns_leftovers: false,
            before_rename,
            restored: Vec::new(),
            _writer: writer,
            _quit: cx.on_app_quit(RecoveryStore::flush),
        }
    });
    bongos_buffers::restore::set_recovery_link(
        Some(Rc::new(Link(store.downgrade())) as Rc<dyn RecoveryLink>),
        cx,
    );
    cx.set_global(GlobalRecoveryStore(store));
}

/// What the store lends the restore of hidden buffers.
pub(crate) struct Link(pub(crate) WeakEntity<RecoveryStore>);

impl RecoveryLink for Link {
    fn key_for(&self, path: &Path, cx: &App) -> Option<String> {
        let store = self.0.upgrade()?;
        let key = path_key(path);
        store
            .read(cx)
            .tracked
            .values()
            .any(|tracked| tracked.on_disk && tracked.key == key)
            .then_some(key)
    }

    fn restored(&self, key: &str, text: &str, cx: &mut App) {
        let Some(store) = self.0.upgrade() else {
            return;
        };
        let offered = store.update(cx, |store, _| {
            store.restored.push((key.to_string(), text.to_string()));
            store.data_dir.offered_dir()
        });
        let (key, text) = (key.to_string(), text.to_string());
        cx.background_spawn(async move { drop_restored(&offered, &key, &text) })
            .detach();
    }
}

/// Whether `file`, a leftover recovery file, is named after `key` (`<key>.json`, or a numbered
/// `<key>-N.json` that setting aside gave it).
fn named_after(file: &Path, key: &str) -> bool {
    file.file_stem()
        .map(|stem| stem.to_string_lossy())
        .is_some_and(|stem| {
            stem == key
                || stem
                    .strip_prefix(key)
                    .and_then(|rest| rest.strip_prefix('-'))
                    .is_some_and(|n| n.parse::<u32>().is_ok())
        })
}

/// Deletes the leftover files in `dir` named after `key` that hold `text`: a restore brought the
/// text back into a live buffer, which keeps it, so the offer must not open it a second time.
pub(crate) fn drop_restored(dir: &Path, key: &str, text: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.path();
        if is_record_file(&file) && named_after(&file, key) && holds_text(&file, text) {
            delete(&file);
        }
    }
}

/// Whether a restore of hidden buffers already brought back `record`, which `file` holds.
fn already_restored(file: &Path, record: &RecoveryRecord, restored: &[(String, String)]) -> bool {
    restored
        .iter()
        .any(|(key, text)| named_after(file, key) && *text == record.text)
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
        self.written()
    }

    /// Sets aside the files an earlier run left in the recovery directory, when this process owns
    /// them (see [`set_aside_leftovers`]). The session calls it as it turns on, before it tracks a
    /// buffer: the move is queued ahead of every write and removal of this run's buffers, so none
    /// can overwrite or remove one of those files. The files wait for the offer of the next start.
    pub(crate) fn set_aside_owned_leftovers(&self) {
        if self.owns_leftovers {
            self.send(Op::SetAside);
        }
    }

    /// The data directory the store writes under.
    pub fn data_dir(&self) -> &DataDir {
        &self.data_dir
    }

    /// Resolves once every write and removal queued so far finished (or failed, which is logged).
    pub fn written(&self) -> impl Future<Output = ()> + use<> {
        let (done, finished) = oneshot::channel();
        self.send(Op::Barrier(done));
        async move {
            finished.await.ok();
        }
    }

    /// Records that a restore of hidden buffers brought `text` back under `key`, without deleting
    /// the leftover files the way [`RecoveryLink::restored`] does, so the offer's own filter runs.
    #[cfg(test)]
    pub(crate) fn note_restored(&mut self, key: &str, text: &str) {
        self.restored.push((key.to_string(), text.to_string()));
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
    match buffer_path(buffer, cx) {
        Some(path) => path_key(&path),
        // Buffer ids start over in every run, so this key can name a file a crashed run left
        // behind for a different buffer, and tracking an untitled buffer could overwrite or
        // remove that file. In the process that took the instance lock free the files are moved
        // out of the directory before any buffer is tracked: at the start
        // ([`set_aside_leftovers`]) and whenever the session turns on later. A process without
        // the lock (a platform without one, or a dev build without its own data directory)
        // never moves them, so there the collision remains possible.
        None => hashed_key(&format!("buffer:{}", buffer.remote_id().to_proto())),
    }
}

/// The recovery key of the file at `path`, the same in every run.
pub fn path_key(path: &Path) -> String {
    hashed_key(&format!("path:{}", path.to_string_lossy()))
}

fn hashed_key(source: &str) -> String {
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
            Op::SetAside => {
                set_aside(&data_dir);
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

/// The recovery files an earlier run left behind, set aside in [`DataDir::offered_dir`] until the
/// first window offers them.
pub struct Leftovers {
    dir: PathBuf,
}

impl Leftovers {
    /// The directory the files wait in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Sets aside the recovery files an earlier run left in the store's recovery directory, which
/// only a run that crashed or was ended by a signal leaves behind, so the first window can offer
/// them. Call it once at the start, before any window opens, saying whether this process took the
/// instance lock free: only that process owns the files, since another running instance may be
/// writing them. No buffer of this run is tracked yet, so none can overwrite one of the files, and
/// once they are moved none ever can. Files an earlier offer left unanswered are offered again.
///
/// Returns `None`, and touches nothing, without the lock or while the server is off. With the lock
/// the files are also set aside whenever the session turns on later, and offered at the next start.
pub fn set_aside_leftovers(took_instance_lock: bool, cx: &mut App) -> Option<Leftovers> {
    let store = RecoveryStore::global(cx)?;
    store.update(cx, |store, _| store.owns_leftovers = took_instance_lock);
    if !took_instance_lock || !ServerSettings::get_global(cx).enabled {
        return None;
    }
    set_aside(store.read(cx).data_dir())
}

fn set_aside(data_dir: &DataDir) -> Option<Leftovers> {
    let recovery = data_dir.recovery_dir();
    let offered = data_dir.offered_dir();
    match std::fs::read_dir(&recovery) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let from = entry.path();
                if !is_record_file(&from) {
                    continue;
                }
                if let Err(error) = std::fs::create_dir_all(&offered) {
                    log::error!("could not create {offered:?}: {error}");
                    break;
                }
                let to = free_name(&offered, &entry.file_name().to_string_lossy());
                if let Err(error) = std::fs::rename(&from, &to) {
                    log::error!("could not set aside the recovery file {from:?}: {error}");
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::error!("could not read {recovery:?}: {error}"),
    }
    let waiting = std::fs::read_dir(&offered)
        .map(|entries| entries.flatten().any(|entry| is_record_file(&entry.path())))
        .unwrap_or(false);
    waiting.then_some(Leftovers { dir: offered })
}

fn is_record_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "json")
        && path.is_file()
}

/// `name` in `dir`, or a numbered variant of it when a file of that name already waits there, so a
/// file set aside never replaces one already waiting.
pub(crate) fn free_name(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = name.strip_suffix(".json").unwrap_or(name);
    (1..)
        .map(|n| dir.join(format!("{stem}-{n}.json")))
        .find(|candidate| !candidate.exists())
        .expect("an unused name")
}

/// The question the recovery offer asks.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryQuestion {
    /// One label per buffer offered: its path, or `untitled`, followed by `(file changed since)`
    /// when the file changed on disk after the copy's base was read.
    pub labels: Vec<String>,
}

impl RecoveryQuestion {
    /// The line the person answers.
    pub fn text(&self) -> String {
        let count = self.labels.len();
        let noun = if count == 1 { "buffer" } else { "buffers" };
        format!(
            "Recover {count} unsaved {noun}? [{}] ",
            self.labels.join(", ")
        )
    }
}

/// Asks the recovery question; resolves to the answer, or `None` when it was never answered (the
/// window closed).
pub type AskRecovery =
    Box<dyn FnOnce(RecoveryQuestion, &mut AsyncApp) -> LocalBoxFuture<'static, Option<bool>>>;

/// The minibuffer host of the recovery question.
const OFFER_HOST: &str = "recovery_offer";

/// One leftover file that parsed, read before the question.
struct Offered {
    file: PathBuf,
    record: RecoveryRecord,
    changed: bool,
    /// Another offered file holds a newer copy of the same path: this one opens as an untitled
    /// buffer, so neither copy replaces the other.
    older: bool,
}

/// Offers `leftovers` in the first window: the first-window hook of a start, which the app calls
/// once the restored windows are open (or, when none is open yet, once the first one opens).
/// Other offers of the first window go after this one: the returned receiver resolves once the
/// offer is over.
pub fn offer_recovery_at_first_window(
    leftovers: Leftovers,
    fs: Arc<dyn fs::Fs>,
    cx: &mut App,
) -> oneshot::Receiver<()> {
    at_first_window(
        move |window, mut cx| async move { offer_recovery(leftovers, window, fs, &mut cx).await },
        cx,
    )
}

/// Runs `run` in the active window, or in the first one to open when none is open yet. The
/// receiver resolves once `run` finished.
pub(crate) fn at_first_window<F, Fut>(run: F, cx: &mut App) -> oneshot::Receiver<()>
where
    F: FnOnce(WindowHandle<MultiWorkspace>, AsyncApp) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    let (done, finished) = oneshot::channel();
    let window = cx
        .active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<MultiWorkspace>())
        });
    if let Some(window) = window {
        cx.spawn(async move |cx| {
            run(window, cx.clone()).await;
            done.send(()).ok();
        })
        .detach();
        return finished;
    }
    let pending = Rc::new(RefCell::new(Some((run, done))));
    cx.observe_new(move |_: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
            return;
        };
        if let Some((run, done)) = pending.borrow_mut().take() {
            cx.spawn(async move |_, cx| {
                run(handle, cx.clone()).await;
                done.send(()).ok();
            })
            .detach();
        }
    })
    .detach();
    finished
}

/// Offers `leftovers` in `window` with the minibuffer's yes-or-no question.
pub async fn offer_recovery(
    leftovers: Leftovers,
    window: WindowHandle<MultiWorkspace>,
    fs: Arc<dyn fs::Fs>,
    cx: &mut AsyncApp,
) {
    offer_recovery_with(leftovers, window, fs, ask_in_minibuffer(window), cx).await
}

/// Asks in the active workspace of `window`. RET and C-g answer yes, which loses nothing.
fn ask_in_minibuffer(window: WindowHandle<MultiWorkspace>) -> AskRecovery {
    Box::new(move |question, cx| {
        let (answer, answered) = oneshot::channel();
        let asked = window.update(cx, |multi_workspace, window, cx| {
            multi_workspace.workspace().update(cx, |workspace, cx| {
                bongos_minibuffer::yes_or_no(
                    workspace,
                    OFFER_HOST,
                    question.text(),
                    true,
                    move |yes, _, _| {
                        answer.send(yes).ok();
                    },
                    window,
                    cx,
                );
            });
        });
        if let Err(error) = asked {
            log::error!("could not ask about the recovery files: {error:#}");
        }
        async move { answered.await.ok() }.boxed_local()
    })
}

/// Offers every leftover file that parses. Yes opens each one's text as an unsaved buffer in the
/// active workspace of `window` and deletes the file once the buffer's own recovery file holds the
/// text on disk; no deletes them. When several files hold copies of one path, the newest opens in
/// that path's buffer and each older one in an untitled buffer. A file is only deleted after the
/// answer, so a crash or quit before it leaves every file for the next start, and a file that
/// cannot be read, does not parse or does not open stays where it is, as does one whose text the
/// session could not keep a recovery file of (a failed write, or the server off).
pub(crate) async fn offer_recovery_with(
    leftovers: Leftovers,
    window: WindowHandle<MultiWorkspace>,
    fs: Arc<dyn fs::Fs>,
    ask: AskRecovery,
    cx: &mut AsyncApp,
) {
    let dir = leftovers.dir;
    let records = cx
        .background_spawn(async move { read_leftovers(&dir) })
        .await;
    // A text a restore of hidden buffers already brought back is not offered a second time.
    let restored = restored_texts(cx);
    let records = records
        .into_iter()
        .filter(|(file, record)| {
            let again = already_restored(file, record, &restored);
            if again {
                delete(file);
            }
            !again
        })
        .collect::<Vec<_>>();
    if records.is_empty() {
        return;
    }
    let older = older_copies(&records);
    let mut offered = Vec::with_capacity(records.len());
    for ((file, record), older) in records.into_iter().zip(older) {
        let changed = !older && changed_since(&record, fs.as_ref()).await;
        offered.push(Offered {
            file,
            record,
            changed,
            older,
        });
    }
    let question = RecoveryQuestion {
        labels: offered.iter().map(label).collect(),
    };
    match ask(question, cx).await {
        None => {}
        Some(false) => {
            for offered in &offered {
                delete(&offered.file);
            }
        }
        Some(true) => {
            for offered in &offered {
                if already_restored(&offered.file, &offered.record, &restored_texts(cx)) {
                    delete(&offered.file);
                    continue;
                }
                match restore(&offered.record, offered.older, window, cx).await {
                    Ok(Protection::Clean) => delete(&offered.file),
                    Ok(Protection::Written {
                        written,
                        file,
                        text,
                    }) => {
                        written.await;
                        let kept = cx
                            .background_spawn(async move { holds_text(&file, &text) })
                            .await;
                        if kept {
                            delete(&offered.file);
                        } else {
                            log::error!(
                                "the recovered {:?} has no recovery file of its own, kept for the \
                                 next start",
                                offered.file
                            );
                        }
                    }
                    Ok(Protection::Unprotected) => {
                        log::warn!(
                            "the server holds no buffers, {:?} is kept for the next start",
                            offered.file
                        );
                    }
                    Err(error) => {
                        log::error!(
                            "could not recover {:?}, kept for the next start: {error:#}",
                            offered.file
                        );
                    }
                }
            }
        }
    }
}

/// The texts a restore of hidden buffers brought back, by recovery key.
fn restored_texts(cx: &mut AsyncApp) -> Vec<(String, String)> {
    cx.update(|cx| {
        RecoveryStore::global(cx)
            .map(|store| store.read(cx).restored.clone())
            .unwrap_or_default()
    })
}

/// The records of the leftover files in `dir`, oldest name first. A file that cannot be read or
/// does not parse is logged and left alone.
fn read_leftovers(dir: &Path) -> Vec<(PathBuf, RecoveryRecord)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::error!("could not read {dir:?}: {error}");
            }
            return Vec::new();
        }
    };
    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_record_file(path))
        .collect::<Vec<_>>();
    files.sort();
    files
        .into_iter()
        .filter_map(|file| {
            let contents = std::fs::read(&file)
                .inspect_err(|error| log::error!("could not read {file:?}: {error}"))
                .ok()?;
            let record = serde_json::from_slice::<RecoveryRecord>(&contents)
                .inspect_err(|error| log::error!("skipping the unreadable {file:?}: {error}"))
                .ok()?;
            Some((file, record))
        })
        .collect()
}

/// For each record, whether another one holds a newer copy of the same path: a later `saved_at`,
/// or the same one and a later name.
/// Paths compare by where they resolve to, so two spellings of one file (through a symlink) count
/// as one; a path that does not resolve compares as written.
pub(crate) fn older_copies(records: &[(PathBuf, RecoveryRecord)]) -> Vec<bool> {
    let resolved = records
        .iter()
        .map(|(_, record)| {
            record
                .path
                .as_ref()
                .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        })
        .collect::<Vec<_>>();
    records
        .iter()
        .enumerate()
        .map(|(index, (_, record))| {
            resolved[index].as_ref().is_some_and(|path| {
                records.iter().enumerate().any(|(other_index, (_, other))| {
                    resolved[other_index].as_ref() == Some(path)
                        && (other.saved_at, other_index) > (record.saved_at, index)
                })
            })
        })
        .collect()
}

/// Whether `file` is a recovery file holding `text`.
pub(crate) fn holds_text(file: &Path, text: &str) -> bool {
    std::fs::read(file)
        .ok()
        .and_then(|contents| serde_json::from_slice::<RecoveryRecord>(&contents).ok())
        .is_some_and(|record| record.text == text)
}

/// Whether the record's file changed on disk after the copy's base was read.
async fn changed_since(record: &RecoveryRecord, fs: &dyn fs::Fs) -> bool {
    let (Some(path), Some(base)) = (&record.path, record.base_mtime) else {
        return false;
    };
    match fs.metadata(path).await {
        Ok(Some(metadata)) => metadata.mtime != base,
        _ => false,
    }
}

fn label(offered: &Offered) -> String {
    let name = match &offered.record.path {
        Some(path) => path.to_string_lossy().into_owned(),
        None => "untitled".to_string(),
    };
    if offered.older {
        format!("{name} (older copy, opens untitled)")
    } else if offered.changed {
        format!("{name} (file changed since)")
    } else {
        name
    }
}

fn delete(file: &Path) {
    match std::fs::remove_file(file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::error!("could not delete the recovery file {file:?}: {error}"),
    }
}

/// How a restored buffer's text is kept safe once its leftover file goes.
enum Protection {
    /// The buffer has no unsaved edits: its text is its file's.
    Clean,
    /// The buffer's recovery file was queued; once `written` resolves, `file` holds `text` unless
    /// the write failed.
    Written {
        written: LocalBoxFuture<'static, ()>,
        file: PathBuf,
        text: String,
    },
    /// The server is off, so the session keeps no recovery file.
    Unprotected,
}

/// Opens `record`'s text as an unsaved buffer in an editor tab of the active workspace of
/// `window`: its file with the text in place of the file's, or an untitled buffer when it has no
/// path or `untitled` is set.
async fn restore(
    record: &RecoveryRecord,
    untitled: bool,
    window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> Result<Protection> {
    let (workspace, project) = window.read_with(cx, |multi_workspace, cx| {
        let workspace = multi_workspace.workspace().clone();
        let project = workspace.read(cx).project().clone();
        (workspace, project)
    })?;
    let path = record.path.as_ref().filter(|_| !untitled);
    let buffer = match path {
        Some(path) => {
            project
                .update(cx, |project, cx| project.open_local_buffer(path, cx))
                .await?
        }
        None => project.update(cx, |project, cx| {
            anyhow::ensure!(
                project.is_local(),
                "an untitled buffer needs a local project"
            );
            Ok(project.create_local_buffer("", None, true, cx))
        })?,
    };
    let text = record.text.clone();
    buffer.update(cx, |buffer, cx| {
        buffer.set_text(text, cx);
    });
    window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            let pane = workspace.active_pane().clone();
            workspace.open_project_item::<Editor>(
                pane,
                buffer.clone(),
                true,
                true,
                false,
                false,
                window,
                cx,
            );
        });
    })?;
    let protection = cx.update(|cx| {
        let enabled = Session::global(cx).is_some_and(|session| session.read(cx).is_enabled());
        match RecoveryStore::global(cx) {
            Some(store) if enabled => store.update(cx, |store, cx| {
                let snapshot = buffer.read(cx);
                if !snapshot.is_dirty() {
                    // A read-only buffer is never dirty, so its text is not the file's.
                    return if snapshot.read_only() {
                        Protection::Unprotected
                    } else {
                        Protection::Clean
                    };
                }
                let file =
                    recovery_file(&store.data_dir.recovery_dir(), &recovery_key(snapshot, cx));
                let text = snapshot.text();
                store.track(&buffer, cx);
                store.write_now(&buffer, cx);
                Protection::Written {
                    written: store.written().boxed_local(),
                    file,
                    text,
                }
            }),
            _ => Protection::Unprotected,
        }
    });
    Ok(protection)
}
