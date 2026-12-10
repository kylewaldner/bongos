//! [`NoteCounts`]: how many notes each task and project has, kept up to date by watching their
//! directories.
//!
//! The scopes are the directories of every task of the Work tree (a project's notes live in the
//! directory of its top group). Each scope directory is watched, to see `notes/` appear, and so are
//! its `notes/` folder and every subfolder, since the Linux watcher is not recursive. A batch of
//! events that touches `notes/` asks for one recount of that scope, which reads the folder on the
//! background executor. Each request takes the next generation of its scope; a result older than
//! the newest request is dropped, so a slow recount never replaces a newer one. A failed read keeps
//! the last count. A scope whose watcher cannot start or stops is recounted every
//! [`RESCAN_INTERVAL`] instead.
//!
//! Everything runs only while `notes.enabled` is true: turning it off drops every watch, recount
//! and timer.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use bongos_notes_model::scan::TITLE_BYTES;
use bongos_notes_model::{Entry, entry_from_text, is_hidden, is_note_name, sidecar_name};
use bongos_work::{RowChipsRegistry, TaskSectionsRegistry, WorkStore, WorkStoreEvent};
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::merge;
use bongos_work_model::layout::{LINK_SUFFIX, NOTES_DIR, NOTES_MANIFEST};
use bongos_work_model::notes::NotesManifest;
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use fs::{Fs, PathEvent, PathEventKind, Watcher};
use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use settings::{Settings as _, SettingsStore};

use crate::NotesSettings;

/// How long a watcher gathers events before delivering them.
pub const WATCH_LATENCY: Duration = Duration::from_millis(200);

/// How often a scope whose watcher cannot run is recounted.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(10);

/// The notes of one scope as last counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeNotes {
    /// The notes, sorted by path: text and link notes, hidden names (the trash among them) left
    /// out.
    pub entries: Vec<Entry>,
}

/// The number of notes of a scope and how many of them are human-only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub notes: usize,
    pub human_only: usize,
}

/// What one recount read.
#[derive(Debug)]
struct Scanned {
    entries: Vec<Entry>,
    /// `notes/` and its subfolders, when `notes/` exists.
    dirs: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct ScopeState {
    notes: ScopeNotes,
    /// The generation of the newest recount asked for.
    generation: u64,
    /// The recounts still running, by generation.
    recounts: HashMap<u64, Task<()>>,
    watcher: Option<Arc<dyn Watcher>>,
    /// The folders under the scope directory added to the watcher.
    watched: BTreeSet<PathBuf>,
    /// The watch's event loop, or the rescan timer of the fallback.
    watch: Option<Task<()>>,
    fallback: bool,
    /// A recount was asked for while one was running: run one more when it ends.
    rerun: bool,
    /// The scope directory with its symlinks resolved: the path its watcher reports events under.
    canonical: Option<PathBuf>,
}

impl ScopeState {
    /// `folder`, a folder of the scope directory `dir`, as the watcher must be given it.
    fn watch_path(&self, dir: &Path, folder: &Path) -> PathBuf {
        match (&self.canonical, folder.strip_prefix(dir)) {
            (Some(canonical), Ok(rest)) => canonical.join(rest),
            _ => folder.to_path_buf(),
        }
    }
}

#[cfg(test)]
type RecountGate = Box<dyn FnMut(&Path, u64) -> Option<oneshot::Receiver<()>>>;

/// The note counts of every scope of the Work tree. A global entity; see the module docs.
pub struct NoteCounts {
    fs: Arc<dyn Fs>,
    store: Option<Entity<WorkStore>>,
    enabled: bool,
    tree: Option<Arc<WorkTree>>,
    scopes: HashMap<PathBuf, ScopeState>,
    store_subscription: Option<Subscription>,
    recounts_started: usize,
    /// Holds a recount, after its read and before its result is applied, until the returned
    /// receiver resolves.
    #[cfg(test)]
    pub(crate) recount_gate: Option<RecountGate>,
    _settings: Subscription,
}

struct GlobalNoteCounts(Entity<NoteCounts>);

impl Global for GlobalNoteCounts {}

impl NoteCounts {
    /// Counts the notes of the tree of `store` through `fs`. With no store, nothing is counted
    /// until [`Self::set_tree`] gives a tree.
    pub fn new(fs: Arc<dyn Fs>, store: Option<Entity<WorkStore>>, cx: &mut Context<Self>) -> Self {
        let settings = cx.observe_global::<SettingsStore>(|this, cx| this.sync_enabled(cx));
        let mut this = Self {
            fs,
            store,
            enabled: false,
            tree: None,
            scopes: HashMap::new(),
            store_subscription: None,
            recounts_started: 0,
            #[cfg(test)]
            recount_gate: None,
            _settings: settings,
        };
        this.sync_enabled(cx);
        this
    }

    /// The global counts, once [`init`] has run with a Work store.
    pub fn global(cx: &App) -> Option<Entity<NoteCounts>> {
        cx.try_global::<GlobalNoteCounts>()
            .map(|global| global.0.clone())
    }

    /// Makes `counts` the global counts.
    #[cfg(test)]
    pub(crate) fn set_global(counts: Entity<NoteCounts>, cx: &mut App) {
        cx.set_global(GlobalNoteCounts(counts));
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The tree the scopes come from; `None` while notes are off.
    pub fn tree(&self) -> Option<&Arc<WorkTree>> {
        self.tree.as_ref().filter(|_| self.enabled)
    }

    /// How many recounts started since this was made.
    pub fn recounts_started(&self) -> usize {
        self.recounts_started
    }

    /// The scope directories counted now.
    pub fn scope_dirs(&self) -> BTreeSet<PathBuf> {
        self.scopes.keys().cloned().collect()
    }

    /// The notes of the scope in `dir` (a task or project directory) as last counted.
    pub fn notes(&self, dir: &Path) -> Option<&ScopeNotes> {
        self.scopes.get(dir).map(|state| &state.notes)
    }

    /// Whether the scope in `dir` is on the timer instead of a watcher.
    pub fn on_fallback(&self, dir: &Path) -> bool {
        self.scopes.get(dir).is_some_and(|state| state.fallback)
    }

    /// The count of the task `task_id`'s own notes (a group counts its own only; a project's top
    /// group counts the project's). `None` while notes are off or for an unknown task.
    pub fn count(&self, task_id: &str) -> Option<Count> {
        let task = self.tree()?.task_by_id(task_id)?;
        let notes = self.notes(&task.dir)?;
        let paths: Vec<String> = notes
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        Some(Count {
            notes: paths.len(),
            human_only: human_only(task, &paths).len(),
        })
    }

    /// Replaces the tree the scopes come from. Scopes no longer in it stop being watched; new
    /// ones are watched and counted. Kept but unused while notes are off.
    pub fn set_tree(&mut self, tree: Option<Arc<WorkTree>>, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.tree, tree);
        self.sync_scopes(cx);
        self.recount_changed_notes(before.as_deref(), cx);
        cx.notify();
        notify_sources(cx);
    }

    fn sync_enabled(&mut self, cx: &mut Context<Self>) {
        let enabled = NotesSettings::get_global(cx).enabled;
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            if let Some(store) = self.store.clone() {
                self.store_subscription = Some(cx.subscribe(
                    &store,
                    |this, store, event: &WorkStoreEvent, cx| {
                        if *event == WorkStoreEvent::Changed {
                            let tree = store.read(cx).snapshot();
                            this.set_tree(tree, cx);
                        }
                    },
                ));
                self.tree = store.read(cx).snapshot();
            }
        } else {
            self.store_subscription = None;
        }
        self.sync_scopes(cx);
        notify_sources(cx);
    }

    /// Recounts the scopes whose notes the store saw change between `before` and the tree now: a
    /// watch that missed an event (the folder was made after the watch began, say) still ends up
    /// right when the store notices the files.
    fn recount_changed_notes(&mut self, before: Option<&WorkTree>, cx: &mut Context<Self>) {
        let (Some(before), Some(tree)) = (before, self.tree.clone()) else {
            return;
        };
        let notes_of = |tree: &WorkTree| -> HashMap<PathBuf, BTreeMap<PathBuf, SystemTime>> {
            tree.tasks()
                .into_iter()
                .map(|task| {
                    let notes = task
                        .files
                        .iter()
                        .filter(|(path, _)| path.starts_with(NOTES_DIR))
                        .map(|(path, time)| (path.clone(), *time))
                        .collect();
                    (task.dir.clone(), notes)
                })
                .collect()
        };
        let (old, new) = (notes_of(before), notes_of(&tree));
        let changed: Vec<PathBuf> = self
            .scopes
            .keys()
            .filter(|dir| old.get(*dir) != new.get(*dir))
            .cloned()
            .collect();
        for dir in changed {
            self.request_recount(&dir, cx);
        }
    }

    fn sync_scopes(&mut self, cx: &mut Context<Self>) {
        let wanted: BTreeSet<PathBuf> = match (&self.tree, self.enabled) {
            (Some(tree), true) => tree
                .tasks()
                .into_iter()
                .map(|task| task.dir.clone())
                .collect(),
            _ => BTreeSet::new(),
        };
        self.scopes.retain(|dir, _| wanted.contains(dir));
        for dir in wanted {
            if !self.scopes.contains_key(&dir) {
                self.scopes.insert(dir.clone(), ScopeState::default());
                self.start_watch(dir, cx);
            }
        }
    }

    fn start_watch(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        let watched = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            // The watcher reports events under one path per directory, whichever alias of it was
            // watched last, so the directory is watched by its resolved path.
            let canonical = canonical_dir(fs.as_ref(), &watched).await;
            let (mut events, watcher) = fs
                .watch(canonical.as_deref().unwrap_or(&watched), WATCH_LATENCY)
                .await;
            let started = this
                .update(cx, |this, cx| {
                    if let Some(state) = this.scopes.get_mut(&watched) {
                        state.canonical = canonical.clone();
                    }
                    this.watch_started(&watched, watcher, cx)
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            while let Some(batch) = events.next().await {
                if !touches_notes(&watched, canonical.as_deref(), &batch) {
                    continue;
                }
                let asked = this.update(cx, |this, cx| this.request_recount(&watched, cx));
                if asked.is_err() {
                    return;
                }
            }
            log::warn!(
                "notes: the watcher of {} stopped; its notes are recounted every {}s",
                watched.display(),
                RESCAN_INTERVAL.as_secs()
            );
            this.update(cx, |this, cx| this.fall_back(&watched, cx))
                .ok();
        });
        if let Some(state) = self.scopes.get_mut(&dir) {
            state.watch = Some(task);
        }
    }

    /// Takes the watcher of the scope `dir`, adds the folders it already knows and asks for the
    /// first count. False when the scope is gone.
    fn watch_started(
        &mut self,
        dir: &Path,
        watcher: Arc<dyn Watcher>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(state) = self.scopes.get_mut(dir) else {
            return false;
        };
        let added = state
            .watched
            .iter()
            .try_for_each(|folder| watcher.add(&state.watch_path(dir, folder)));
        state.watcher = Some(watcher);
        if let Err(error) = added {
            log::warn!("notes: cannot watch {}: {error:#}", dir.display());
            self.fall_back(dir, cx);
            return false;
        }
        state.fallback = false;
        self.request_recount(dir, cx);
        true
    }

    /// Puts the scope `dir` on the rescan timer: recounted now, then every [`RESCAN_INTERVAL`].
    fn fall_back(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(state) = self.scopes.get_mut(dir) else {
            return;
        };
        state.fallback = true;
        state.watcher = None;
        state.watched.clear();
        let timed = dir.to_path_buf();
        state.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let asked = this.update(cx, |this, cx| this.request_recount(&timed, cx));
                if asked.is_err() {
                    return;
                }
                cx.background_executor().timer(RESCAN_INTERVAL).await;
                // Try the watcher again; on success this timer is replaced by the watch, and on
                // failure `fall_back` starts a new timer.
                let retried = this.update(cx, |this, cx| {
                    if this.scopes.get(&timed).is_some_and(|state| state.fallback) {
                        this.start_watch(timed.clone(), cx);
                    }
                });
                if retried.is_err() {
                    return;
                }
            }
        }));
    }

    #[cfg(test)]
    fn gate(&mut self, dir: &Path, generation: u64) -> Option<oneshot::Receiver<()>> {
        self.recount_gate
            .as_mut()
            .and_then(|gate| gate(dir, generation))
    }

    #[cfg(not(test))]
    fn gate(&mut self, _dir: &Path, _generation: u64) -> Option<oneshot::Receiver<()>> {
        None
    }

    /// Recounts the scope `dir` on the background executor, as the next generation.
    fn request_recount(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if !self.enabled || !self.scopes.contains_key(dir) {
            return;
        }
        if !self.scopes[dir].recounts.is_empty() {
            // One recount at a time per scope: ask for one more when this one ends.
            self.scopes.get_mut(dir).expect("checked above").rerun = true;
            return;
        }
        let generation = self.scopes[dir].generation + 1;
        let gate = self.gate(dir, generation);
        let fs = self.fs.clone();
        let scanned_dir = dir.to_path_buf();
        let task = cx.spawn(async move |this, cx| {
            let read_dir = scanned_dir.clone();
            let result = cx
                .background_spawn(async move {
                    let result = scan_notes(fs.as_ref(), &read_dir).await;
                    if let Some(gate) = gate {
                        gate.await.ok();
                    }
                    result
                })
                .await;
            this.update(cx, |this, cx| {
                this.apply(&scanned_dir, generation, result, cx)
            })
            .ok();
        });
        self.recounts_started += 1;
        let state = self.scopes.get_mut(dir).expect("checked above");
        state.generation = generation;
        state.recounts.insert(generation, task);
    }

    fn apply(
        &mut self,
        dir: &Path,
        generation: u64,
        result: Result<Scanned>,
        cx: &mut Context<Self>,
    ) {
        self.apply_result(dir, generation, result, cx);
        let asked_again = self
            .scopes
            .get_mut(dir)
            .is_some_and(|state| state.recounts.is_empty() && std::mem::take(&mut state.rerun));
        if asked_again {
            self.request_recount(dir, cx);
        }
    }

    fn apply_result(
        &mut self,
        dir: &Path,
        generation: u64,
        result: Result<Scanned>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.scopes.get_mut(dir) else {
            return;
        };
        if let Some(task) = state.recounts.remove(&generation) {
            task.detach();
        }
        if generation != state.generation {
            return;
        }
        let scanned = match result {
            Ok(scanned) => scanned,
            Err(error) => {
                log::warn!(
                    "notes: cannot read the notes of {}: {error:#}",
                    dir.display()
                );
                return;
            }
        };
        let mut failed = None;
        let mut added_folder = false;
        if let Some(watcher) = state.watcher.clone() {
            for gone in state.watched.difference(&scanned.dirs) {
                watcher.remove(&state.watch_path(dir, gone)).ok();
            }
            for new in scanned.dirs.difference(&state.watched) {
                added_folder = true;
                if let Err(error) = watcher.add(&state.watch_path(dir, new)) {
                    failed = Some(error);
                    break;
                }
            }
            state.watched = scanned.dirs;
        }
        let notes = ScopeNotes {
            entries: scanned.entries,
        };
        let changed = state.notes != notes;
        state.notes = notes;
        if let Some(error) = failed {
            log::warn!(
                "notes: cannot watch the notes of {}: {error:#}",
                dir.display()
            );
            self.fall_back(dir, cx);
        } else if added_folder {
            // A file written into a new folder before it was watched raised no event. The folder
            // set stops growing, so these recounts end.
            self.request_recount(dir, cx);
        }
        if changed {
            cx.notify();
            notify_sources(cx);
        }
    }
}

/// Tells the Work panel and the task details that what the notes sources say changed.
fn notify_sources(cx: &mut App) {
    cx.defer(|cx| {
        RowChipsRegistry::changed(cx);
        TaskSectionsRegistry::changed(cx);
    });
}

/// `dir` with its symlinks resolved: through the deepest ancestor that exists, so a folder not
/// made yet still has the path its events will carry.
pub(crate) async fn canonical_dir(fs: &dyn Fs, dir: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut ancestor = dir;
    loop {
        if let Ok(resolved) = fs.canonicalize(ancestor).await {
            return Some(
                missing
                    .iter()
                    .rev()
                    .fold(resolved, |path, part| path.join(part)),
            );
        }
        missing.push(ancestor.file_name()?);
        ancestor = ancestor.parent()?;
    }
}

/// Whether a batch of events from the watch of the scope `dir` can change its notes.
/// `canonical` is `dir` with its symlinks resolved, when that is known.
pub(crate) fn touches_notes(dir: &Path, canonical: Option<&Path>, batch: &[PathEvent]) -> bool {
    let notes = dir.join(NOTES_DIR);
    let canonical_notes = canonical.map(|canonical| canonical.join(NOTES_DIR));
    batch.iter().any(|event| {
        event.kind == Some(PathEventKind::Rescan)
            || event.path.starts_with(&notes)
            || canonical_notes
                .as_ref()
                .is_some_and(|notes| event.path.starts_with(notes))
    })
}

/// The paths among `paths` (each `notes/...`) that are human-only in `task`: by its artifacts
/// manifest, or its default visibility for a note the manifest does not list.
pub fn human_only(task: &WorkTask, paths: &[String]) -> BTreeSet<String> {
    let default = task
        .file
        .as_ref()
        .map_or(Visibility::HumanOnly, |file| file.default_visibility);
    merge(paths, task.artifacts.as_ref(), default)
        .artifacts
        .into_iter()
        .filter(|artifact| artifact.visibility == Some(Visibility::HumanOnly))
        .map(|artifact| artifact.path)
        .collect()
}

/// Reads the notes of the scope directory `dir` through `fs`, by the rules of the list: text and
/// link notes, hidden names skipped, unreadable notes skipped. A missing `notes/` is no notes. A
/// folder that cannot be read is an error.
async fn scan_notes(fs: &dyn Fs, dir: &Path) -> Result<Scanned> {
    let notes = dir.join(NOTES_DIR);
    let mut scanned = Scanned {
        entries: Vec::new(),
        dirs: BTreeSet::new(),
    };
    match fs.metadata(&notes).await? {
        Some(metadata) if metadata.is_dir => {}
        _ => return Ok(scanned),
    }
    let mut pending = vec![notes.clone()];
    while let Some(folder) = pending.pop() {
        scanned.dirs.insert(folder.clone());
        let mut children = fs.read_dir(&folder).await?;
        while let Some(child) = children.next().await {
            let child = child?;
            let Some(name) = child.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if is_hidden(name) {
                continue;
            }
            let Ok(Some(metadata)) = fs.metadata(&child).await else {
                continue;
            };
            if metadata.is_dir {
                pending.push(child);
                continue;
            }
            if !is_note_name(name) {
                continue;
            }
            let Ok(relative) = child.strip_prefix(&notes) else {
                continue;
            };
            if let Some(entry) = read_note(fs, &child, relative, name, metadata.mtime).await {
                scanned.entries.push(entry);
            }
        }
    }
    let default = default_note_on(fs, dir).await;
    for entry in &mut scanned.entries {
        entry.is_default = default
            .as_ref()
            .is_some_and(|path| path == &dir.join(&entry.path));
    }
    scanned.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(scanned)
}

async fn read_note(
    fs: &dyn Fs,
    path: &Path,
    relative: &Path,
    name: &str,
    mtime: fs::MTime,
) -> Option<Entry> {
    let bytes = fs.load_bytes(path).await.ok()?;
    let (window, sidecar) = if name.ends_with(LINK_SUFFIX) {
        (&bytes[..], None)
    } else {
        let sidecar = fs.load(&path.with_file_name(sidecar_name(name))).await.ok();
        (&bytes[..bytes.len().min(TITLE_BYTES)], sidecar)
    };
    entry_from_text(
        relative,
        name,
        &String::from_utf8_lossy(window),
        mtime.timestamp_for_user(),
        sidecar.as_deref(),
    )
}

/// Creates the global [`NoteCounts`] over the global Work store, reading through the store's
/// file system. Does nothing before `bongos_work::init`.
pub fn init(cx: &mut App) {
    let Some(store) = WorkStore::global(cx) else {
        return;
    };
    let fs = store.read(cx).fs();
    let counts = cx.new(|cx| NoteCounts::new(fs, Some(store), cx));
    cx.set_global(GlobalNoteCounts(counts));
}

/// The default note of `dir` read through `fs`: the manifest's `default` when that file is listed,
/// none when the manifest says `""`, otherwise `task.md`, then `project.md`.
async fn default_note_on(fs: &dyn Fs, dir: &Path) -> Option<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    let manifest = fs
        .load(&notes.join(NOTES_MANIFEST))
        .await
        .ok()
        .and_then(|text| NotesManifest::parse(&text).ok());
    if let Some(name) = manifest.and_then(|manifest| manifest.default) {
        if name.is_empty() {
            return None;
        }
        let relative = Path::new(&name);
        let safe = relative.components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        });
        if safe {
            let path = notes.join(relative);
            if fs.is_file(&path).await {
                return Some(path);
            }
        }
    }
    for name in ["task.md", "project.md"] {
        let path = notes.join(name);
        if fs.is_file(&path).await {
            return Some(path);
        }
    }
    None
}
