//! Open scratch notes and their autosave.
//!
//! One global [`ScratchNotes`] entity holds the note store and a registry of open notes. Every
//! view of a note, in any pane or window of the process, gets the same Markdown [`Buffer`], so
//! two windows see each other's typing at once and the note is written once.
//!
//! Each open note has an [`Autosave`] machine. Edits feed it; an executor timer fires the write
//! it asks for. The write takes a snapshot of the buffer (a cheap clone) and turns it into text, a
//! digest and a store write on a background task, with the store behind a mutex that is held for
//! that one write only. Autosave never edits the buffer, so undo and redo are as without it.
//! Flushes write at once: the last view released (then the buffer is dropped), a window
//! deactivated, an explicit [`ScratchNotes::flush`] and quitting. A note whose last view is
//! released with only whitespace in it has its file and entry removed instead.
//!
//! Another process may write the same note. A write refused because the file changed is kept as
//! a new note: the open note (its buffer, views and pending edits) moves to a new id, the other
//! text stays in the old file. A clean note whose file changed is reloaded when one of its views
//! or its window gains focus. There is no file watcher.
//!
//! Deleting a note ([`ScratchNotes::delete_note`]) marks its id in a set shared with the
//! background writes, so a write spawned before the delete neither brings the file back nor is
//! refused as a conflict; then its tabs close, then its file and entry are removed. The note
//! cannot be opened while that runs, and its buffer is kept until it is done, so a failed
//! deletion still saves what was typed into the note.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use bongos_scratch_model::autosave::Autosave;
use bongos_scratch_model::{
    DEFAULT_NAME_PREFIX, Fingerprint, NoteId, NoteMeta, NoteNameError, NoteStore, ScratchClock,
    ScratchDirs, SortChoice, WriteOutcome, next_numbered, same_name, validate_note_name,
};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Subscription, Task,
    Window, WindowId,
};
use language::{Buffer, BufferEvent, Language, LanguageRegistry};
use parking_lot::Mutex;
use settings::{Settings as _, SettingsStore};
use text::{LineEnding, Rope};
use workspace::Workspace;

use crate::ScratchSettings;

/// What a failed autosave says, followed by the error.
pub const NOT_SAVED_PREFIX: &str = "Scratch note not saved: ";

/// What a failed removal of an emptied note says, followed by the error.
pub const NOT_REMOVED_PREFIX: &str = "Scratch note not removed: ";

/// What a failed deletion says, followed by the error.
pub const NOT_DELETED_PREFIX: &str = "Scratch note not deleted: ";

/// What opening a note whose deletion is still running says.
pub const BEING_DELETED_MESSAGE: &str = "Note is being deleted.";

/// What opening a note that was deleted, and is only still open in a stale view, says.
pub const DELETED_MESSAGE: &str = "Note was deleted.";

/// What a write refused because another process changed the note says.
pub const CONFLICT_COPY_MESSAGE: &str =
    "This note changed in another window; your text is kept as a separate note.";

/// What reloading a clean note that another process changed says.
pub const RELOADED_MESSAGE: &str = "Note reloaded: it changed in another window.";

/// Events of [`ScratchNotes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScratchNotesEvent {
    /// The notes on disk changed: the store loaded, or a note was written.
    NotesChanged,
    /// An open note's write was refused because its file changed in another process, so the
    /// note was moved to a new id to be written as a separate note. Its views follow it.
    Moved { from: NoteId, to: NoteId },
    /// A note could not be saved, or an emptied note could not be removed; a failed save is sent
    /// once per streak of failures. Carries the echoed message.
    NotSaved { id: NoteId, message: SharedString },
}

/// The notes of the store as the list shows them, read under the store mutex.
#[derive(Clone, Debug)]
pub struct NoteList {
    pub notes: Vec<NoteMeta>,
    pub sort: SortChoice,
    /// The time by the injected clock when the notes were read.
    pub now: DateTime<Utc>,
}

/// A note as its file holds it, read by [`ScratchNotes::flush_and_read`] once its edits are
/// written.
#[derive(Clone, Debug)]
pub struct SavedNote {
    pub name: String,
    pub text: String,
    /// The fingerprint of the file holding `text`.
    pub fingerprint: Fingerprint,
    /// The note's modified date in the index.
    pub modified: DateTime<Utc>,
}

/// Waits for a flushed note's edits to be on disk: answered with the reason when its write fails.
type FlushWaiter = futures::channel::oneshot::Sender<Result<(), SharedString>>;

struct GlobalScratchNotes(Entity<ScratchNotes>);

impl Global for GlobalScratchNotes {}

/// Creates the global [`ScratchNotes`] over `dirs`, with `clock` for the dates written to the
/// index. The store is opened on a background task as soon as `scratch.enabled` is on.
pub fn init_notes(
    dirs: ScratchDirs,
    clock: Arc<dyn ScratchClock>,
    languages: Arc<LanguageRegistry>,
    cx: &mut App,
) -> Entity<ScratchNotes> {
    let notes = cx.new(|cx| ScratchNotes::new(dirs, clock, languages, cx));
    cx.set_global(GlobalScratchNotes(notes.clone()));
    let observed = notes.downgrade();
    cx.observe_new(move |_: &mut Workspace, window, cx| {
        if let (Some(window), Some(notes)) = (window, observed.upgrade()) {
            notes.update(cx, |notes, cx| notes.observe_window(window, cx));
        }
    })
    .detach();
    notes
}

/// The text of a note as read from disk, ready to become a buffer.
pub(crate) struct LoadedText {
    rope: Rope,
    line_ending: LineEnding,
    /// The file's fingerprint, `None` when the note has no file yet.
    print: Option<Fingerprint>,
}

impl LoadedText {
    /// Normalizes the line endings of `text` and builds its rope. Runs on a background task.
    pub(crate) fn new(mut text: String, print: Option<Fingerprint>) -> Self {
        let line_ending = LineEnding::detect(&text);
        LineEnding::normalize(&mut text);
        Self {
            rope: Rope::from(text.as_str()),
            line_ending,
            print,
        }
    }
}

/// What one background write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    Written(Fingerprint),
    /// The file already held the text, or a later write already covered this one, or the text is
    /// only whitespace and the note has no file yet: nothing was written.
    Unchanged,
    /// The file changed under this process; it was left untouched.
    Conflict,
    /// The note is being deleted: nothing was written.
    Deleted,
}

/// The notes this process is deleting or has deleted, shared with the background writes, which
/// read it while holding the store mutex. The value says whether the deletion finished. Its own
/// mutex is never held while the store mutex is taken, so the main thread may lock it.
#[derive(Clone, Default)]
struct Tombstones(Arc<Mutex<HashMap<NoteId, bool>>>);

impl Tombstones {
    fn contains(&self, id: &NoteId) -> bool {
        self.0.lock().contains_key(id)
    }

    /// Whether the note's deletion is still running.
    fn is_deleting(&self, id: &NoteId) -> bool {
        self.0.lock().get(id) == Some(&false)
    }

    fn insert(&self, id: &NoteId) {
        self.0.lock().insert(id.clone(), false);
    }

    fn remove(&self, id: &NoteId) {
        self.0.lock().remove(id);
    }

    /// Records that the note's file and entry are gone.
    fn finish(&self, id: &NoteId) {
        if let Some(done) = self.0.lock().get_mut(id) {
            *done = true;
        }
    }

    /// Forgets a finished deletion of a note that is opened again, so that what is typed into
    /// it is saved. Called under the store mutex. A deletion still running is kept, and the open
    /// that read the note is refused when it finishes.
    fn reopen(&self, id: &NoteId) {
        let mut tombstones = self.0.lock();
        if tombstones.get(id) == Some(&true) {
            tombstones.remove(id);
        }
    }
}

#[derive(Default)]
struct NameState {
    /// The name of every note in the index, `None` until the store has opened.
    known: Option<HashMap<NoteId, String>>,
    /// Names held for notes that have no entry yet, in the order they were asked for. A name is
    /// `None` while the store has not opened, and is chosen when it does.
    reserved: Vec<(NoteId, Option<String>)>,
}

impl NameState {
    fn taken(&self) -> Vec<String> {
        let mut taken: Vec<String> = self
            .known
            .iter()
            .flat_map(|known| known.values().cloned())
            .collect();
        taken.extend(self.reserved.iter().filter_map(|(_, name)| name.clone()));
        taken
    }

    /// Gives every reservation without a name the lowest free `scratch-<n>`.
    fn assign_pending(&mut self) {
        if self.known.is_none() {
            return;
        }
        for index in 0..self.reserved.len() {
            if self.reserved[index].1.is_none() {
                let name = next_numbered(DEFAULT_NAME_PREFIX, &self.taken());
                self.reserved[index].1 = Some(name);
            }
        }
    }
}

/// The note names this process holds before their notes have entries, and the names of the
/// notes in the index, shared between the main thread and the background writes. The store
/// mutex is taken before this one, never after, and this one is never held while taking it.
#[derive(Clone, Default)]
struct Names(Arc<Mutex<NameState>>);

impl Names {
    /// Holds a name for the new note `id`: the lowest free `scratch-<n>`, or one chosen when
    /// the store opens. Does nothing when `id` already holds one.
    fn reserve(&self, id: &NoteId) {
        let mut state = self.0.lock();
        if !state.reserved.iter().any(|(held, _)| held == id) {
            state.reserved.push((id.clone(), None));
        }
        state.assign_pending();
    }

    fn release(&self, id: &NoteId) {
        self.0.lock().reserved.retain(|(held, _)| held != id);
    }

    /// The name of the note `id`: the one held for it, or the one in the index.
    fn name(&self, id: &NoteId) -> Option<String> {
        let state = self.0.lock();
        state
            .reserved
            .iter()
            .find(|(held, _)| held == id)
            .and_then(|(_, name)| name.clone())
            .or_else(|| state.known.as_ref()?.get(id).cloned())
    }

    /// Why `name` cannot be given to note `id` (`None` for a note with no id yet): it is not a
    /// valid name, or another note has it in the index or holds it in memory (ignoring case).
    /// The note's own name never clashes, so its case can change.
    fn check_free(&self, id: Option<&NoteId>, name: &str) -> Result<(), NoteNameError> {
        validate_note_name(name).map_err(NoteNameError::Invalid)?;
        let state = self.0.lock();
        let other = |held: &NoteId| id != Some(held);
        let in_index = state
            .known
            .iter()
            .flatten()
            .any(|(held, known)| other(held) && same_name(known, name));
        let in_memory = state.reserved.iter().any(|(held, reserved)| {
            other(held)
                && reserved
                    .as_ref()
                    .is_some_and(|reserved| same_name(reserved, name))
        });
        if in_index || in_memory {
            return Err(NoteNameError::Taken(name.to_string()));
        }
        Ok(())
    }

    /// Changes the name held for the note `id`, if it holds one.
    fn rename_reserved(&self, id: &NoteId, name: &str) -> bool {
        let mut state = self.0.lock();
        match state.reserved.iter_mut().find(|(held, _)| held == id) {
            Some((_, held)) => {
                *held = Some(name.to_string());
                true
            }
            None => false,
        }
    }

    /// The names held, for the store to treat as taken.
    fn reserved_names(&self) -> Vec<String> {
        let state = self.0.lock();
        state
            .reserved
            .iter()
            .filter_map(|(_, name)| name.clone())
            .collect()
    }

    /// Reads the names of the index. A held name that another note now has in the index is
    /// dropped and chosen again; names still waiting for the store are chosen.
    fn sync(&self, store: &NoteStore) {
        let known: HashMap<NoteId, String> = store
            .notes()
            .into_iter()
            .filter(|note| !note.name.is_empty())
            .map(|note| (note.id, note.name))
            .collect();
        let mut state = self.0.lock();
        for (id, name) in &mut state.reserved {
            let clash = name.as_ref().is_some_and(|held| {
                known
                    .iter()
                    .any(|(other, name)| other != id && same_name(name, held))
            });
            if clash {
                *name = None;
            }
        }
        state.known = Some(known);
        state.assign_pending();
    }

    /// The name to give note `id` when it gets its entry, held for it until the write is done.
    fn name_for_new(&self, id: &NoteId, store: &NoteStore) -> Option<String> {
        self.sync(store);
        self.reserve(id);
        self.name(id)
    }
}

/// Which deletions refuse a write.
#[derive(Clone, Copy)]
enum WriteGate<'a> {
    /// An autosave: no note being deleted or deleted is written.
    Autosave(&'a Tombstones),
    /// The write at quit: a note whose deletion has not finished is written, because the
    /// deletion may fail and keep the note, and a deletion that finishes later removes the file
    /// again. A note whose deletion finished is not written.
    Quit(&'a Tombstones),
}

impl WriteGate<'_> {
    fn refuses(&self, id: &NoteId) -> bool {
        match self {
            WriteGate::Autosave(tombstones) => tombstones.contains(id),
            WriteGate::Quit(tombstones) => tombstones.contains(id) && !tombstones.is_deleting(id),
        }
    }
}

/// What this process last knew of a note's file.
#[derive(Default)]
struct DiskNote {
    /// The fingerprint read or written last, `None` while the note has no file.
    print: Option<Fingerprint>,
    /// The autosave version the last successful write covered.
    written: u64,
}

/// The store and what this process knows of each note's file, behind one mutex.
struct Disk {
    dirs: ScratchDirs,
    clock: Arc<dyn ScratchClock>,
    /// `None` until the store is opened; a failed open is tried again by the next call.
    store: Option<NoteStore>,
    notes: HashMap<NoteId, DiskNote>,
    /// The names of new notes and of the index; see [`Names`].
    names: Names,
    #[cfg(test)]
    fail_writes: Option<String>,
    #[cfg(any(test, feature = "test-support"))]
    fail_deletes: Option<String>,
}

#[cfg(test)]
thread_local! {
    /// Called by the next write on this thread just before it takes the store mutex.
    static BEFORE_STORE_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Makes the next write on this thread call `hook` just before it takes the store mutex.
#[cfg(test)]
pub(crate) fn before_store_lock(hook: impl FnOnce() + 'static) {
    BEFORE_STORE_LOCK.set(Some(Box::new(hook)));
}

impl Disk {
    /// Opens the store if it is not open yet. Whoever locks first opens it, so a write that comes
    /// before the load waits for the load.
    fn ensure_open(&mut self) -> io::Result<()> {
        if self.store.is_none() {
            let reserved = self.names.reserved_names();
            let (store, report) =
                NoteStore::open(self.dirs.clone(), self.clock.clone(), &reserved)?;
            self.names.sync(&store);
            if let Some(error) = &report.index_error {
                log::warn!("scratch notes: saving the index failed: {error}");
            }
            if report.damaged_index.is_some() {
                log::warn!("scratch notes: the index was damaged and has been rebuilt");
            }
            self.store = Some(store);
        }
        Ok(())
    }
}

fn not_open() -> io::Error {
    io::Error::other("the scratch notes folder is not open")
}

/// Reads a note's text under the store mutex, then builds its rope outside it. A note with no
/// file yet reads as empty. Runs on a background task.
fn read_text(disk: &Mutex<Disk>, tombstones: &Tombstones, id: &NoteId) -> io::Result<LoadedText> {
    let (text, print) = {
        let mut guard = disk.lock();
        let disk = &mut *guard;
        disk.ensure_open()?;
        tombstones.reopen(id);
        let store = disk.store.as_ref().ok_or_else(not_open)?;
        let (text, print) = match store.read_note(id) {
            Ok((text, print)) => (text, Some(print)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (String::new(), None),
            Err(error) => return Err(error),
        };
        disk.notes.insert(
            id.clone(),
            DiskNote {
                print: print.clone(),
                written: 0,
            },
        );
        (text, print)
    };
    Ok(LoadedText::new(text, print))
}

/// Writes `snapshot` as version `version` of the note. The text and its digest are made before
/// the store mutex is taken, which is then held for this one write. Runs on a background task.
/// `opens_on_first_write` sets the note's opened date when this write gives it its file. A note
/// being deleted is not written, whenever the write was spawned, unless `gate` allows it.
fn write_text(
    disk: &Mutex<Disk>,
    gate: WriteGate<'_>,
    id: &NoteId,
    version: u64,
    snapshot: text::BufferSnapshot,
    edited_at: DateTime<Utc>,
    opens_on_first_write: bool,
) -> io::Result<Saved> {
    let text: String =
        text::chunks_with_line_ending(snapshot.as_rope(), snapshot.line_ending()).collect();
    let digest = Fingerprint::of(text.as_bytes(), edited_at).digest;
    #[cfg(test)]
    if let Some(hook) = BEFORE_STORE_LOCK.take() {
        hook();
    }
    let mut guard = disk.lock();
    let disk = &mut *guard;
    if gate.refuses(id) {
        return Ok(Saved::Deleted);
    }
    disk.ensure_open()?;
    let note = disk.notes.entry(id.clone()).or_default();
    // A quit flush may race the write in flight; whichever covers the later version wins.
    if version <= note.written {
        return Ok(Saved::Unchanged);
    }
    let unchanged = match &note.print {
        Some(print) => print.digest == digest,
        // A note that was never written gets its file at the first text that is not blank.
        None => text.trim().is_empty(),
    };
    if unchanged {
        note.written = version;
        return Ok(Saved::Unchanged);
    }
    #[cfg(test)]
    if let Some(error) = &disk.fail_writes {
        return Err(io::Error::other(error.clone()));
    }
    let now = disk.clock.now();
    let store = disk.store.as_mut().ok_or_else(not_open)?;
    let first = note.print.is_none();
    // A note that gets its entry now gets the name held for it.
    let name = (first && store.fingerprint(id).is_none())
        .then(|| disk.names.name_for_new(id, store))
        .flatten();
    let outcome = store.write_note(id, &text, edited_at, note.print.as_ref(), name.as_deref())?;
    if name.is_some() && !matches!(outcome, WriteOutcome::Conflict) {
        // The entry holds the name now.
        disk.names.release(id);
        disk.names.sync(store);
    }
    match outcome {
        WriteOutcome::Written(print) => {
            note.print = Some(print.clone());
            note.written = version;
            if first && opens_on_first_write {
                // The text is on disk; a failed index save is retried by the next write.
                if let Err(error) = store.set_opened(id, now) {
                    log::warn!("scratch notes: recording note {id} as opened failed: {error}");
                }
            }
            Ok(Saved::Written(print))
        }
        WriteOutcome::Unchanged => {
            note.print = store.fingerprint(id).or(note.print.take());
            note.written = version;
            Ok(Saved::Unchanged)
        }
        WriteOutcome::Conflict => Ok(Saved::Conflict),
    }
}

/// Writes `snapshot` as the new note `copy`, created now, after a write of another note was
/// refused because its file changed. Runs on a background task.
fn write_copy(
    disk: &Mutex<Disk>,
    copy: &NoteId,
    snapshot: text::BufferSnapshot,
    opened: bool,
) -> io::Result<()> {
    let text: String =
        text::chunks_with_line_ending(snapshot.as_rope(), snapshot.line_ending()).collect();
    let mut guard = disk.lock();
    let disk = &mut *guard;
    disk.ensure_open()?;
    let now = disk.clock.now();
    let store = disk.store.as_mut().ok_or_else(not_open)?;
    let name = disk.names.name_for_new(copy, store);
    let outcome = store.write_note(copy, &text, now, None, name.as_deref())?;
    if name.is_some() && !matches!(outcome, WriteOutcome::Conflict) {
        disk.names.release(copy);
        disk.names.sync(store);
    }
    match outcome {
        WriteOutcome::Conflict => Err(io::Error::other(format!(
            "a note with the copy's id {copy} already exists"
        ))),
        WriteOutcome::Written(_) | WriteOutcome::Unchanged => {
            if opened && let Err(error) = store.set_opened(copy, now) {
                log::warn!("scratch notes: recording note {copy} as opened failed: {error}");
            }
            Ok(())
        }
    }
}

/// The text of the note's file when it is no longer the one `expected` fingerprints, `None` when
/// it is the same or the file is gone. Runs on a background task.
fn read_if_changed(
    disk: &Mutex<Disk>,
    id: &NoteId,
    expected: &Fingerprint,
) -> io::Result<Option<LoadedText>> {
    let (text, print) = {
        let mut guard = disk.lock();
        let disk = &mut *guard;
        disk.ensure_open()?;
        let store = disk.store.as_ref().ok_or_else(not_open)?;
        match store.read_note(id) {
            Ok((_, print)) if print.digest == expected.digest => return Ok(None),
            Ok((text, print)) => (text, print),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    };
    Ok(Some(LoadedText::new(text, Some(print))))
}

/// Removes the file and entry of a note whose last view was released with only whitespace in
/// it, covering edits up to `version`. Returns whether there was a file or entry. Runs on a
/// background task.
fn remove_text(disk: &Mutex<Disk>, id: &NoteId, version: u64) -> io::Result<bool> {
    let mut guard = disk.lock();
    let disk = &mut *guard;
    disk.ensure_open()?;
    #[cfg(test)]
    if let Some(error) = &disk.fail_writes {
        return Err(io::Error::other(error.clone()));
    }
    let store = disk.store.as_mut().ok_or_else(not_open)?;
    let expected = disk.notes.get(id).and_then(|note| note.print.as_ref());
    let existed = match store.read_note(id) {
        Ok((text, current)) => {
            let changed = expected.is_none_or(|expected| expected.digest != current.digest);
            // Another process wrote text into the file since this one last saw it: keep it.
            if changed && !text.trim().is_empty() {
                log::warn!("scratch notes: note {id} changed on disk; its file is kept");
                return Ok(false);
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => store.fingerprint(id).is_some(),
        Err(error) => return Err(error),
    };
    let deleted = store.delete(id);
    let file_gone = matches!(
        store.read_note(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    );
    let entry_gone = store.fingerprint(id).is_none();
    if file_gone {
        // Whatever failed, the file is gone: the next write must not expect it.
        let note = disk.notes.entry(id.clone()).or_default();
        note.print = None;
        note.written = note.written.max(version);
    }
    match deleted {
        Ok(()) => Ok(existed),
        // Only the index save failed: the note is removed, and the save is retried by the next.
        Err(error) if file_gone && entry_gone => {
            log::warn!("scratch notes: saving the index after removing note {id} failed: {error}");
            Ok(existed)
        }
        Err(error) => Err(error),
    }
}

/// Deletes a note's file, then its entry, for `scratch: delete`. A note with no file or entry
/// is left as it is. On an error before the file is gone, both stay. Runs on a background task.
fn delete_text(disk: &Mutex<Disk>, tombstones: &Tombstones, id: &NoteId) -> io::Result<()> {
    let mut guard = disk.lock();
    let disk = &mut *guard;
    disk.ensure_open()?;
    #[cfg(any(test, feature = "test-support"))]
    if let Some(error) = &disk.fail_deletes {
        return Err(io::Error::other(error.clone()));
    }
    let store = disk.store.as_mut().ok_or_else(not_open)?;
    let deleted = store.delete(id);
    let file_gone = matches!(
        store.read_note(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    );
    let entry_gone = store.fingerprint(id).is_none();
    if file_gone {
        // Whatever failed, the file is gone: a later write of this id must not expect it.
        disk.notes.remove(id);
    }
    let result = match deleted {
        Ok(()) => Ok(()),
        // Only the index save failed: the note is gone, and the save is retried by the next.
        Err(error) if file_gone && entry_gone => {
            log::warn!("scratch notes: saving the index after deleting note {id} failed: {error}");
            Ok(())
        }
        Err(error) => Err(error),
    };
    if result.is_ok() {
        tombstones.finish(id);
    }
    result
}

/// The note's file as [`ScratchNotes::flush_and_read`] gives it, `None` when it has no file or
/// no entry. Runs on a background task.
fn read_saved(disk: &Mutex<Disk>, id: &NoteId) -> io::Result<Option<SavedNote>> {
    let mut guard = disk.lock();
    guard.ensure_open()?;
    let store = guard.store.as_ref().ok_or_else(not_open)?;
    let (text, fingerprint) = match store.read_note(id) {
        Ok(read) => read,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(store
        .notes()
        .into_iter()
        .find(|note| note.id == *id)
        .map(|note| SavedNote {
            name: note.name,
            text,
            fingerprint,
            modified: note.modified,
        }))
}

/// Sets the opened date of a note that has an entry. Returns false when it has none. Runs on a
/// background task.
fn record_opened(disk: &Mutex<Disk>, id: &NoteId) -> io::Result<bool> {
    let mut guard = disk.lock();
    let disk = &mut *guard;
    disk.ensure_open()?;
    let now = disk.clock.now();
    let store = disk.store.as_mut().ok_or_else(not_open)?;
    if store.fingerprint(id).is_none() {
        return Ok(false);
    }
    store.set_opened(id, now)?;
    Ok(true)
}

/// Whether `buffer` holds only whitespace. Reads the rope's chunks without copying the text.
fn is_blank(buffer: &Buffer) -> bool {
    buffer
        .as_rope()
        .chunks()
        .all(|chunk| chunk.trim().is_empty())
}

/// A note being read from disk; every view asked for meanwhile waits on the same task.
struct Loading {
    views: usize,
    task: Shared<Task<Result<Entity<Buffer>, SharedString>>>,
}

/// One open note.
struct OpenNote {
    buffer: Entity<Buffer>,
    autosave: Autosave,
    /// How many views hold the buffer.
    views: usize,
    /// The fingerprint of the note's file as last read or written, `None` while it has none.
    disk: Option<Fingerprint>,
    /// The time of the newest edit, by the injected clock: the modified date of the next write.
    edited_at: DateTime<Utc>,
    /// The timer of the next write and when it fires.
    timer: Option<Task<()>>,
    timer_at: Option<Instant>,
    /// The write in flight.
    write: Option<Task<()>>,
    /// The last write failed; the failure was echoed and is not echoed again until one succeeds.
    failing: bool,
    /// The last write was refused because the file changed under this process.
    conflicted: bool,
    /// The file is being read to see whether another process changed it.
    reloading: bool,
    /// The last view was released: the buffer is dropped once nothing is pending.
    closing: bool,
    /// The last view was released with only whitespace in the note: its file and entry are
    /// removed (once the write in flight finishes) instead of written.
    removing: bool,
    /// The note is being deleted: nothing is written or removed for it, its edits stay pending,
    /// and its buffer is kept until the deletion is done. A failed deletion clears it, and the
    /// pending edits are written.
    deleted: bool,
    _edits: Subscription,
}

/// The open scratch notes of the process and their autosave.
pub struct ScratchNotes {
    disk: Arc<Mutex<Disk>>,
    /// Notes deleted by this process, until the store closes.
    tombstones: Tombstones,
    names: Names,
    clock: Arc<dyn ScratchClock>,
    languages: Arc<LanguageRegistry>,
    /// The background task that opens the store, started once.
    load: Option<Task<()>>,
    loading: HashMap<NoteId, Loading>,
    open: HashMap<NoteId, OpenNote>,
    /// Notes made by [`ScratchNotes::new_note`] that have no file yet: the write that gives one
    /// its file also sets its opened date.
    fresh: HashSet<NoteId>,
    /// Ids of notes moved to a new id after a refused write, to the id they moved to.
    moved: HashMap<NoteId, NoteId>,
    /// Callers of [`ScratchNotes::flush_and_read`] waiting for a note's edits to be on disk.
    flush_waiters: HashMap<NoteId, Vec<FlushWaiter>>,
    windows: HashMap<WindowId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ScratchNotesEvent> for ScratchNotes {}

impl ScratchNotes {
    fn new(
        dirs: ScratchDirs,
        clock: Arc<dyn ScratchClock>,
        languages: Arc<LanguageRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let names = Names::default();
        let disk = Arc::new(Mutex::new(Disk {
            dirs,
            clock: clock.clone(),
            store: None,
            notes: HashMap::new(),
            names: names.clone(),
            #[cfg(test)]
            fail_writes: None,
            #[cfg(any(test, feature = "test-support"))]
            fail_deletes: None,
        }));
        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(|this, cx| {
                if ScratchSettings::get_global(cx).enabled {
                    this.ensure_loading(cx);
                }
            }),
            cx.on_app_quit(Self::flush_on_quit),
        ];
        let mut this = Self {
            disk,
            tombstones: Tombstones::default(),
            names,
            clock,
            languages,
            load: None,
            loading: HashMap::new(),
            open: HashMap::new(),
            fresh: HashSet::new(),
            moved: HashMap::new(),
            flush_waiters: HashMap::new(),
            windows: HashMap::new(),
            _subscriptions: subscriptions,
        };
        if ScratchSettings::get_global(cx).enabled {
            this.ensure_loading(cx);
        }
        this
    }

    /// The global registry, once [`init_notes`] has run.
    pub fn global(cx: &App) -> Option<Entity<ScratchNotes>> {
        cx.try_global::<GlobalScratchNotes>()
            .map(|global| global.0.clone())
    }

    /// Starts opening the store on a background task, once.
    fn ensure_loading(&mut self, cx: &mut Context<Self>) {
        if self.load.is_some() {
            return;
        }
        let disk = self.disk.clone();
        let open = cx.background_spawn(async move { disk.lock().ensure_open() });
        self.load = Some(cx.spawn(async move |this, cx| match open.await {
            Ok(()) => {
                this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                    .ok();
            }
            // The next read or write tries again.
            Err(error) => log::error!("scratch notes: opening the folder failed: {error}"),
        }));
    }

    /// A new note's id. Nothing is written until the note has text (a whitespace-only note
    /// never gets a file).
    pub fn new_note(&mut self, cx: &mut Context<Self>) -> NoteId {
        self.ensure_loading(cx);
        let id = self.unused_id();
        self.fresh.insert(id.clone());
        self.names.reserve(&id);
        id
    }

    /// The name of note `id`: the one reserved for a new note, or the one in the index. `None`
    /// until the store has opened.
    pub fn note_name(&self, id: &NoteId) -> Option<SharedString> {
        self.names
            .name(&self.current_id(id))
            .map(SharedString::from)
    }

    /// A new id that no open or loading note has.
    fn unused_id(&self) -> NoteId {
        let now = self.clock.now();
        loop {
            let id = NoteId::new(now, &mut rand::rng());
            if !self.open.contains_key(&id)
                && !self.loading.contains_key(&id)
                && !self.moved.contains_key(&id)
                && !self.tombstones.contains(&id)
            {
                return id;
            }
        }
    }

    /// The id the note `id` has now: a note moved to a new id after a refused write is found by
    /// its old id until a note is opened under the old id again.
    pub fn current_id(&self, id: &NoteId) -> NoteId {
        let mut id = id.clone();
        while !self.open.contains_key(&id) && !self.loading.contains_key(&id) {
            match self.moved.get(&id) {
                Some(next) => id = next.clone(),
                None => break,
            }
        }
        id
    }

    /// The note's one buffer, for one more view; give it back with [`ScratchNotes::release`].
    /// The file is read and its rope built on a background task; a note with no file opens
    /// empty. A note whose deletion is still running is not opened.
    pub fn open_buffer(
        &mut self,
        id: NoteId,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Buffer>>> {
        self.ensure_loading(cx);
        if self.tombstones.is_deleting(&id) {
            return Task::ready(Err(anyhow!(BEING_DELETED_MESSAGE)));
        }
        // A deleted note that a stale view (one the deletion could not close) keeps open is gone,
        // not being deleted.
        if self.open.get(&id).is_some_and(|note| note.deleted) {
            return Task::ready(Err(anyhow!(DELETED_MESSAGE)));
        }
        if let Some(note) = self.open.get_mut(&id) {
            note.views += 1;
            note.closing = false;
            return Task::ready(Ok(note.buffer.clone()));
        }
        if !self.loading.contains_key(&id) {
            let task = self.load_note(id.clone(), cx).shared();
            self.loading.insert(id.clone(), Loading { views: 0, task });
        }
        let Some(loading) = self.loading.get_mut(&id) else {
            return Task::ready(Err(anyhow!("scratch note {id} is not loading")));
        };
        loading.views += 1;
        let task = loading.task.clone();
        cx.spawn(async move |_, _| task.await.map_err(|error| anyhow!(error)))
    }

    fn load_note(
        &mut self,
        id: NoteId,
        cx: &mut Context<Self>,
    ) -> Task<Result<Entity<Buffer>, SharedString>> {
        let disk = self.disk.clone();
        let tombstones = self.tombstones.clone();
        let languages = self.languages.clone();
        cx.spawn(async move |this, cx| {
            let read_id = id.clone();
            let loaded = cx
                .background_spawn(async move { read_text(&disk, &tombstones, &read_id) })
                .await;
            let language = languages.language_for_name("Markdown").await.ok();
            this.update(cx, |this, cx| this.finish_open(id, loaded, language, cx))
                .map_err(|error| SharedString::from(error.to_string()))
                .and_then(|result| result)
        })
    }

    /// The foreground part of opening: wraps the text read in the background into the note's
    /// buffer and registers it.
    pub(crate) fn finish_open(
        &mut self,
        id: NoteId,
        loaded: io::Result<LoadedText>,
        language: Option<Arc<Language>>,
        cx: &mut Context<Self>,
    ) -> Result<Entity<Buffer>, SharedString> {
        let views = self.loading.remove(&id).map_or(1, |loading| loading.views);
        let loaded = loaded.map_err(|error| {
            log::error!("scratch notes: reading note {id} failed: {error}");
            SharedString::from(format!("Scratch note not opened: {error}"))
        })?;
        // The note was deleted while it was read: what was read is going or gone.
        if self.tombstones.contains(&id) {
            return Err(SharedString::new_static(BEING_DELETED_MESSAGE));
        }
        let languages = self.languages.clone();
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local_normalized(loaded.rope, loaded.line_ending, cx);
            buffer.set_language_registry(languages);
            if language.is_some() {
                buffer.set_language(language, cx);
            }
            buffer
        });
        let edits = subscribe_edits(id.clone(), &buffer, cx);
        let delay = Duration::from_millis(ScratchSettings::get_global(cx).autosave_delay);
        self.open.insert(
            id.clone(),
            OpenNote {
                buffer: buffer.clone(),
                autosave: Autosave::new(delay),
                views,
                disk: loaded.print,
                edited_at: self.clock.now(),
                timer: None,
                timer_at: None,
                write: None,
                failing: false,
                conflicted: false,
                reloading: false,
                closing: views == 0,
                removing: false,
                deleted: false,
                _edits: edits,
            },
        );
        self.close_if_done(&id);
        Ok(buffer)
    }

    /// Gives back one view of the note. When the last view goes, the note is written at once
    /// and its buffer (and so its undo history) dropped; a note with only whitespace in it has
    /// its file and entry removed instead.
    pub fn release(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let id = &self.current_id(id);
        if let Some(loading) = self.loading.get_mut(id) {
            loading.views = loading.views.saturating_sub(1);
            return;
        }
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        note.views = note.views.saturating_sub(1);
        if note.views == 0 {
            note.closing = true;
            // A note being deleted has nothing written or removed here.
            if !note.deleted {
                self.save_released(id, cx);
            }
            self.close_if_done(id);
        }
    }

    /// Writes a note with no views left at once, or removes it when it holds only whitespace.
    fn save_released(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        if is_blank(note.buffer.read(cx)) {
            note.removing = true;
            note.timer = None;
            note.timer_at = None;
            self.start_removal(id, cx);
        } else {
            note.autosave.flush();
            self.schedule(id, cx);
        }
    }

    /// Starts removing a released blank note, once no write is in flight. A note opened again
    /// or typed into since its release is written as usual instead.
    fn start_removal(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        if note.write.is_some() {
            return;
        }
        if note.deleted {
            note.removing = false;
            return;
        }
        if note.views > 0 || !is_blank(note.buffer.read(cx)) {
            note.removing = false;
            self.schedule(id, cx);
            return;
        }
        let version = note.autosave.version();
        if note.autosave.pending() {
            note.autosave.write_started(version);
        }
        let disk = self.disk.clone();
        let remove_id = id.clone();
        let removal = cx.background_spawn(async move { remove_text(&disk, &remove_id, version) });
        let id = id.clone();
        note.write = Some(cx.spawn(async move |this, cx| {
            let result = removal.await;
            this.update(cx, |this, cx| this.removal_finished(&id, result, cx))
                .ok();
        }));
    }

    fn removal_finished(&mut self, id: &NoteId, result: io::Result<bool>, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        note.write = None;
        note.removing = false;
        // The blank text is not written either way: it is gone, or the file keeps what it had.
        note.autosave.write_finished(true, now);
        let event = match result {
            Ok(removed) => {
                note.disk = None;
                note.failing = false;
                note.conflicted = false;
                removed.then_some(ScratchNotesEvent::NotesChanged)
            }
            Err(error) => {
                log::error!("scratch notes: removing emptied note {id} failed: {error}");
                let message = SharedString::from(format!("{NOT_REMOVED_PREFIX}{error}"));
                echo(message.clone(), cx);
                Some(ScratchNotesEvent::NotSaved {
                    id: id.clone(),
                    message,
                })
            }
        };
        if let Some(event) = event {
            cx.emit(event);
        }
        self.schedule(id, cx);
        self.close_if_done(id);
    }

    /// Sets the note's opened date in the index, without touching its file or modified date. A
    /// note with no entry yet is left alone.
    pub fn mark_opened(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        self.ensure_loading(cx);
        let disk = self.disk.clone();
        let record_id = id.clone();
        let record = cx.background_spawn(async move { record_opened(&disk, &record_id) });
        let id = id.clone();
        cx.spawn(async move |this, cx| match record.await {
            Ok(true) => {
                this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                    .ok();
            }
            Ok(false) => {}
            Err(error) => {
                log::error!("scratch notes: recording note {id} as opened failed: {error}")
            }
        })
        .detach();
    }

    /// Reads the notes of the store on a background task. `None` while the store is not open.
    pub fn notes(&self, cx: &mut Context<Self>) -> Task<Option<NoteList>> {
        let disk = self.disk.clone();
        let now = self.clock.now();
        cx.background_spawn(async move {
            let guard = disk.lock();
            let store = guard.store.as_ref()?;
            Some(NoteList {
                notes: store.notes(),
                sort: store.sort(),
                now,
            })
        })
    }

    /// Sets the sort of the list, saved in the index, then reports the notes as changed.
    pub fn set_sort(&mut self, sort: SortChoice, cx: &mut Context<Self>) -> Task<io::Result<()>> {
        let disk = self.disk.clone();
        let saving = cx.background_spawn(async move {
            let mut guard = disk.lock();
            guard.ensure_open()?;
            let store = guard.store.as_mut().ok_or_else(not_open)?;
            store.set_sort(sort)
        });
        cx.spawn(async move |this, cx| {
            let result = saving.await;
            this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                .ok();
            result
        })
    }

    /// Reads the folder again under the store mutex, in the background, then reports the notes
    /// as changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) -> Task<io::Result<()>> {
        let disk = self.disk.clone();
        let reading = cx.background_spawn(async move {
            let mut guard = disk.lock();
            guard.ensure_open()?;
            let guard = &mut *guard;
            let store = guard.store.as_mut().ok_or_else(not_open)?;
            let reserved = guard.names.reserved_names();
            let result = store.reconcile(&reserved).map(|_| ());
            guard.names.sync(store);
            result
        });
        cx.spawn(async move |this, cx| {
            let result = reading.await;
            this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                .ok();
            result
        })
    }

    /// Deletes note `id`, for `scratch: delete`: marks it deleted, so no write spawned before or
    /// after brings its file back; stops its autosave; closes every tab of it in every window
    /// without saving; then deletes its file and entry in the background and reads the folder
    /// again, which redraws every open list. The note cannot be opened until that is done. A
    /// failed deletion echoes the error, keeps the file and entry, which the list can open again,
    /// and writes the edits the note had not saved yet.
    pub fn delete_note(&mut self, id: NoteId, cx: &mut Context<Self>) -> Task<()> {
        self.ensure_loading(cx);
        // A deletion already running does it all: a second one would clear the mark when the
        // first fails, while it is still deleting.
        if !self.mark_deleted(&id) {
            return Task::ready(());
        }
        let disk = self.disk.clone();
        let tombstones = self.tombstones.clone();
        cx.spawn(async move |this, cx| {
            let closing = cx.update(|cx| crate::note_view::close_note_tabs(&id, cx));
            for closed in closing {
                if let Err(error) = closed.await {
                    log::warn!("scratch notes: closing a tab of note {id} failed: {error:#}");
                }
            }
            let delete_id = id.clone();
            let result = cx
                .background_spawn(async move { delete_text(&disk, &tombstones, &delete_id) })
                .await;
            this.update(cx, |this, cx| this.delete_finished(&id, result, cx))
                .ok();
        })
    }

    /// Why `name` cannot be given to note `id`, as a message: the check of the rename prompt.
    /// Reads the names held in memory, so it needs no lock of the store.
    pub fn name_check(&self, id: &NoteId) -> impl Fn(&str) -> Result<(), SharedString> + use<> {
        let names = self.names.clone();
        let id = self.current_id(id);
        move |name| {
            names
                .check_free(Some(&id), name)
                .map_err(|error| SharedString::from(error.to_string()))
        }
    }

    /// Renames note `id` to `name`: the name is checked as [`ScratchNotes::name_check`] does, then
    /// saved in the index (a note with no entry yet keeps it in memory until its first write),
    /// then the notes are reported as changed so tabs and lists show it. An open note is not
    /// touched: its buffer, views and autosave go on as they were.
    pub fn rename_note(
        &mut self,
        id: &NoteId,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), NoteNameError>> {
        self.ensure_loading(cx);
        let id = self.current_id(id);
        let disk = self.disk.clone();
        let renaming = cx.background_spawn(async move {
            let mut guard = disk.lock();
            guard.ensure_open().map_err(NoteNameError::Io)?;
            let guard = &mut *guard;
            let store = guard
                .store
                .as_mut()
                .ok_or_else(|| NoteNameError::Io(not_open()))?;
            guard.names.sync(store);
            guard.names.check_free(Some(&id), &name)?;
            if store.fingerprint(&id).is_some() {
                store.rename(&id, &name)?;
                guard.names.rename_reserved(&id, &name);
            } else if !guard.names.rename_reserved(&id, &name) {
                return Err(NoteNameError::NotFound(id));
            }
            guard.names.sync(store);
            Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = renaming.await;
            if result.is_ok() {
                this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                    .ok();
            }
            result
        })
    }

    /// Creates a note named `name` holding `text`, written once (file, then entry), and reports
    /// the notes as changed. Refuses an invalid name and one that another note has in the index
    /// or holds in memory; nothing is written then.
    pub fn create_with_text(
        &mut self,
        name: String,
        text: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<NoteId, NoteNameError>> {
        self.ensure_loading(cx);
        let id = self.unused_id();
        let disk = self.disk.clone();
        let creating = cx.background_spawn(async move {
            let mut guard = disk.lock();
            guard.ensure_open().map_err(NoteNameError::Io)?;
            let now = guard.clock.now();
            let guard = &mut *guard;
            let store = guard
                .store
                .as_mut()
                .ok_or_else(|| NoteNameError::Io(not_open()))?;
            guard.names.sync(store);
            guard.names.check_free(None, &name)?;
            store.create_named(&id, &name, &text, now)?;
            guard.names.sync(store);
            Ok(id)
        });
        cx.spawn(async move |this, cx| {
            let result = creating.await;
            if result.is_ok() {
                this.update(cx, |_, cx| cx.emit(ScratchNotesEvent::NotesChanged))
                    .ok();
            }
            result
        })
    }

    /// The fingerprint of note `id`'s file as it is now. `None` while the store is not open or
    /// the note has no file.
    pub fn note_fingerprint(
        &self,
        id: &NoteId,
        cx: &mut Context<Self>,
    ) -> Task<Option<Fingerprint>> {
        let disk = self.disk.clone();
        let id = self.current_id(id);
        cx.background_spawn(async move {
            let guard = disk.lock();
            let (_, print) = guard.store.as_ref()?.read_note(&id).ok()?;
            Some(print)
        })
    }

    /// Deletes note `id` as [`ScratchNotes::delete_note`] does, but only if its file still has
    /// the content of `fingerprint` (its digest; the time is ignored) and no typed text is
    /// waiting to be saved. Gives whether the deletion was started; a note that changed is kept.
    pub fn delete_if_unchanged(
        &mut self,
        id: NoteId,
        fingerprint: Fingerprint,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let current = self.note_fingerprint(&id, cx);
        cx.spawn(async move |this, cx| {
            let Some(current) = current.await else {
                return false;
            };
            if current.digest != fingerprint.digest {
                return false;
            }
            let Ok(deleting) = this.update(cx, |this, cx| {
                if this.pending(&this.current_id(&id)) {
                    return None;
                }
                Some(this.delete_note(this.current_id(&id), cx))
            }) else {
                return false;
            };
            match deleting {
                Some(deleting) => {
                    deleting.await;
                    true
                }
                None => false,
            }
        })
    }

    /// Marks note `id` deleted, so no write spawned before or after brings its file back, and
    /// stops its autosave. Returns false, changing nothing, when its deletion is already running.
    fn mark_deleted(&mut self, id: &NoteId) -> bool {
        if self.tombstones.is_deleting(id) {
            return false;
        }
        self.tombstones.insert(id);
        if let Some(note) = self.open.get_mut(id) {
            note.deleted = true;
            // Dropping the timer cancels the pending autosave; it holds no lock.
            note.timer = None;
            note.timer_at = None;
        }
        true
    }

    fn delete_finished(&mut self, id: &NoteId, result: io::Result<()>, cx: &mut Context<Self>) {
        if let Err(error) = result {
            // The file and entry stay, so the note can be opened and saved again.
            self.tombstones.remove(id);
            log::error!("scratch notes: deleting note {id} failed: {error}");
            echo(
                SharedString::from(format!("{NOT_DELETED_PREFIX}{error}")),
                cx,
            );
            // The note's buffer was kept: what was typed since its last write is saved now.
            if let Some(note) = self.open.get_mut(id) {
                note.deleted = false;
                if note.views == 0 {
                    self.save_released(id, cx);
                } else {
                    note.autosave.flush();
                    self.schedule(id, cx);
                }
            }
        }
        self.close_if_done(id);
        let refreshed = self.refresh(cx);
        cx.spawn(async move |_, _| {
            if let Err(error) = refreshed.await {
                log::error!("scratch notes: reading the folder after a deletion failed: {error}");
            }
        })
        .detach();
    }

    /// Writes the note's pending edits now (`save`).
    pub fn flush(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let id = &self.current_id(id);
        if let Some(note) = self.open.get_mut(id) {
            note.autosave.flush();
            self.schedule(id, cx);
        }
    }

    /// Writes the note's pending edits now, as [`ScratchNotes::flush`] does, and once they are on
    /// disk reads its file: its name, text, fingerprint and modified date. `None` when the note
    /// has no file or no entry (a new note that was never written). Fails with the reason when
    /// the write fails, the note is being deleted, or it is closed before its edits are written.
    pub fn flush_and_read(
        &mut self,
        id: &NoteId,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<SavedNote>, SharedString>> {
        self.ensure_loading(cx);
        let id = self.current_id(id);
        if self.tombstones.contains(&id) {
            return Task::ready(Err(SharedString::new_static(BEING_DELETED_MESSAGE)));
        }
        self.flush(&id, cx);
        let flushed = self.pending(&id).then(|| {
            let (sender, receiver) = futures::channel::oneshot::channel();
            self.flush_waiters
                .entry(id.clone())
                .or_default()
                .push(sender);
            receiver
        });
        let disk = self.disk.clone();
        cx.spawn(async move |_, cx| {
            if let Some(flushed) = flushed {
                flushed.await.map_err(|_| {
                    SharedString::new_static("the note was closed before its edits were saved")
                })??;
            }
            cx.background_spawn(async move { read_saved(&disk, &id) })
                .await
                .map_err(|error| SharedString::from(error.to_string()))
        })
    }

    /// Answers the callers waiting for note `id`'s edits to be on disk: with `failure` when a
    /// write failed, else once nothing of it is pending.
    fn settle_flush(&mut self, id: &NoteId, failure: Option<SharedString>) {
        if !self.flush_waiters.contains_key(id) {
            return;
        }
        let answer = match failure {
            Some(reason) => Err(reason),
            None if !self.pending(id) => Ok(()),
            None => return,
        };
        for waiter in self.flush_waiters.remove(id).unwrap_or_default() {
            waiter.send(answer.clone()).ok();
        }
    }

    /// Checks every open note against its file, as [`ScratchNotes::check_disk`] does.
    pub fn check_all_disk(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<NoteId> = self.open.keys().cloned().collect();
        for id in ids {
            self.check_disk(&id, cx);
        }
    }

    /// Reloads the note from its file when another process changed the file and the note has no
    /// unwritten edits. Called when a view of the note or its window gains focus. A note that was
    /// never written has nothing to compare and is left alone.
    pub fn check_disk(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let id = self.current_id(id);
        let Some(note) = self.open.get_mut(&id) else {
            return;
        };
        let Some(expected) = note.disk.clone() else {
            return;
        };
        if note.reloading
            || note.removing
            || note.deleted
            || note.write.is_some()
            || note.autosave.pending()
        {
            return;
        }
        note.reloading = true;
        let disk = self.disk.clone();
        let read_id = id.clone();
        let read_expected = expected.clone();
        let read =
            cx.background_spawn(async move { read_if_changed(&disk, &read_id, &read_expected) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            this.update(cx, |this, cx| {
                this.reload_finished(&id, expected, result, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Puts the changed file's text into the buffer as one edit, one undo step, unless the note
    /// was edited or written while the file was read. The edit's own write finds the same text
    /// on disk and writes nothing.
    fn reload_finished(
        &mut self,
        id: &NoteId,
        expected: Fingerprint,
        result: io::Result<Option<LoadedText>>,
        cx: &mut Context<Self>,
    ) {
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        note.reloading = false;
        let loaded = match result {
            Ok(Some(loaded)) => loaded,
            Ok(None) => return,
            Err(error) => {
                log::error!("scratch notes: reading note {id} to reload it failed: {error}");
                return;
            }
        };
        let clean = note.disk.as_ref() == Some(&expected)
            && !note.removing
            && note.write.is_none()
            && !note.autosave.pending();
        if !clean {
            return;
        }
        // The next write must expect the other process's file; a short lock on a focus change.
        self.disk.lock().notes.entry(id.clone()).or_default().print = loaded.print.clone();
        note.disk = loaded.print;
        let text = loaded.rope.to_string();
        note.buffer.update(cx, |buffer, cx| {
            buffer.finalize_last_transaction();
            if buffer.line_ending() != loaded.line_ending {
                buffer.set_line_ending(loaded.line_ending, cx);
            }
            buffer.set_text(text, cx);
            buffer.finalize_last_transaction();
        });
        echo(SharedString::new_static(RELOADED_MESSAGE), cx);
    }

    /// Writes every open note's pending edits now.
    pub fn flush_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<NoteId> = self.open.keys().cloned().collect();
        for id in ids {
            self.flush(&id, cx);
        }
    }

    /// Flushes every open note when `window` is deactivated. Every workspace window is observed
    /// by [`init_notes`]; observing a window twice does nothing.
    pub fn observe_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_id = window.window_handle().window_id();
        if self.windows.contains_key(&window_id) {
            return;
        }
        let subscription = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_all_disk(cx);
            } else {
                this.flush_all(cx);
            }
        });
        self.windows.insert(window_id, subscription);
    }

    /// The buffer of an open note.
    pub fn buffer(&self, id: &NoteId) -> Option<Entity<Buffer>> {
        self.open.get(id).map(|note| note.buffer.clone())
    }

    /// Whether the note has edits that are not on disk yet.
    pub fn pending(&self, id: &NoteId) -> bool {
        self.open
            .get(id)
            .is_some_and(|note| note.autosave.pending())
    }

    /// The `BufferEvent::Edited` handler: records the edit and sets the timer of the write.
    pub(crate) fn buffer_edited(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let edited_at = self.clock.now();
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        note.autosave.edited(now);
        note.edited_at = edited_at;
        self.schedule(id, cx);
    }

    /// Starts the write the machine asks for now, or sets a timer for when it will.
    fn schedule(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        if note.removing || note.deleted {
            note.timer = None;
            note.timer_at = None;
            return;
        }
        match note.autosave.due(now) {
            None => {
                note.timer = None;
                note.timer_at = None;
            }
            Some(at) if at <= now => {
                note.timer = None;
                note.timer_at = None;
                self.start_write(id, cx);
            }
            Some(at) => {
                if note.timer_at == Some(at) {
                    return;
                }
                note.timer_at = Some(at);
                let id = id.clone();
                note.timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(at - now).await;
                    this.update(cx, |this, cx| {
                        if let Some(note) = this.open.get_mut(&id) {
                            note.timer_at = None;
                        }
                        this.schedule(&id, cx);
                    })
                    .ok();
                }));
            }
        }
    }

    /// The timer's work: takes the buffer's snapshot and spawns its write. One write per note is
    /// in flight at a time.
    pub(crate) fn start_write(&mut self, id: &NoteId, cx: &mut Context<Self>) {
        let Some(write) = self.begin_write(id, cx) else {
            return;
        };
        let write = cx.background_spawn(async move { write() });
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        let id = id.clone();
        note.write = Some(cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| this.write_finished(&id, result, cx))
                .ok();
        }));
    }

    /// Records the start of the note's next write and returns it, to run off the main thread.
    /// `None` when a write is in flight, the note is being deleted or nothing is pending.
    fn begin_write(
        &mut self,
        id: &NoteId,
        cx: &mut Context<Self>,
    ) -> Option<impl FnOnce() -> io::Result<Saved> + Send + 'static + use<>> {
        let note = self.open.get_mut(id)?;
        if note.write.is_some() || note.deleted || !note.autosave.pending() {
            return None;
        }
        let version = note.autosave.version();
        note.autosave.write_started(version);
        let snapshot = note.buffer.read(cx).text_snapshot();
        let edited_at = note.edited_at;
        let opens = self.fresh.contains(id);
        let disk = self.disk.clone();
        let tombstones = self.tombstones.clone();
        let id = id.clone();
        Some(move || {
            let gate = WriteGate::Autosave(&tombstones);
            write_text(&disk, gate, &id, version, snapshot, edited_at, opens)
        })
    }

    fn write_finished(&mut self, id: &NoteId, result: io::Result<Saved>, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some(note) = self.open.get_mut(id) else {
            return;
        };
        note.write = None;
        let failure = match &result {
            Ok(Saved::Written(_) | Saved::Unchanged) => None,
            Ok(Saved::Deleted) => Some(SharedString::new_static(BEING_DELETED_MESSAGE)),
            Ok(Saved::Conflict) => Some(SharedString::new_static(
                "the note changed in another window",
            )),
            Err(error) => Some(SharedString::from(error.to_string())),
        };
        let mut event = None;
        match result {
            Ok(Saved::Written(print)) => {
                note.disk = Some(print);
                note.autosave.write_finished(true, now);
                note.failing = false;
                note.conflicted = false;
                self.fresh.remove(id);
                event = Some(ScratchNotesEvent::NotesChanged);
            }
            Ok(Saved::Unchanged) => {
                note.autosave.write_finished(true, now);
                note.failing = false;
                note.conflicted = false;
            }
            // The note is being deleted: nothing was written, and nothing is made of a refused
            // write either. The edits stay pending, to be written if the deletion fails.
            Ok(Saved::Deleted) => note.autosave.write_finished(false, now),
            Ok(Saved::Conflict) if note.deleted => note.autosave.write_finished(false, now),
            Ok(Saved::Conflict) => {
                // The file changed under this process: it keeps the other text, and the buffer's
                // text is written as a new note, at once.
                note.autosave.write_finished(false, now);
                if !note.removing {
                    log::warn!("scratch notes: note {id} changed on disk; keeping it separately");
                    self.settle_flush(id, failure);
                    let copy = self.move_to_copy(id, cx);
                    self.schedule(&copy, cx);
                    self.close_if_done(&copy);
                    return;
                }
                if !note.conflicted {
                    note.conflicted = true;
                    log::warn!("scratch notes: note {id} changed on disk; its edits stay unsaved");
                }
            }
            Err(error) => {
                note.autosave.write_finished(false, now);
                if !note.failing {
                    note.failing = true;
                    let message = SharedString::from(format!("{NOT_SAVED_PREFIX}{error}"));
                    log::error!("scratch notes: writing note {id} failed: {error}");
                    event = Some(ScratchNotesEvent::NotSaved {
                        id: id.clone(),
                        message,
                    });
                }
            }
        }
        if let Some(event) = event {
            if let ScratchNotesEvent::NotSaved { message, .. } = &event {
                echo(message.clone(), cx);
            }
            cx.emit(event);
        }
        self.settle_flush(id, failure);
        if self.open.get(id).is_some_and(|note| note.removing) {
            self.start_removal(id, cx);
        } else {
            self.schedule(id, cx);
        }
        self.close_if_done(id);
    }

    /// Moves the open note `id` to a new id, created now, whose first write gives it its file and
    /// entry; the old file keeps the other process's text. The buffer, its views (which follow
    /// the [`ScratchNotesEvent::Moved`] event) and its pending edits move with it, and the next
    /// write is due at once. Returns the new id.
    fn move_to_copy(&mut self, id: &NoteId, cx: &mut Context<Self>) -> NoteId {
        let copy = self.unused_id();
        let Some(mut note) = self.open.remove(id) else {
            return copy;
        };
        note._edits = subscribe_edits(copy.clone(), &note.buffer, cx);
        note.disk = None;
        note.conflicted = false;
        note.failing = false;
        note.reloading = false;
        note.timer = None;
        note.timer_at = None;
        note.edited_at = self.clock.now();
        note.autosave.flush();
        self.open.insert(copy.clone(), note);
        // The copy is open in its views: its first write sets its opened date.
        self.fresh.remove(id);
        self.names.release(id);
        self.fresh.insert(copy.clone());
        // The copy is named after the notes in the index and the names held.
        self.names.reserve(&copy);
        self.moved.insert(id.clone(), copy.clone());
        echo(SharedString::new_static(CONFLICT_COPY_MESSAGE), cx);
        cx.emit(ScratchNotesEvent::Moved {
            from: id.clone(),
            to: copy.clone(),
        });
        copy
    }

    /// Drops a released note's buffer once nothing is pending or in flight, or, for a deleted
    /// note, once its deletion is done.
    fn close_if_done(&mut self, id: &NoteId) {
        let deleting = self.tombstones.is_deleting(id);
        let done = self.open.get(id).is_some_and(|note| {
            note.closing
                && note.views == 0
                && note.write.is_none()
                && if note.deleted {
                    !deleting
                } else {
                    !note.removing && !note.autosave.pending()
                }
        });
        if done {
            self.open.remove(id);
            // Nothing of the note is written any more: a waiter left is told it was closed.
            self.flush_waiters.remove(id);
            if self.fresh.remove(id) {
                // The note never got its file: its name is free again.
                self.names.release(id);
            }
        }
    }

    /// Writes every note with pending edits before the app quits, whatever is in flight.
    fn flush_on_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let mut writes = Vec::new();
        let pending: Vec<NoteId> = self
            .open
            .iter()
            .filter(|(id, note)| {
                note.autosave.pending() && (!note.deleted || self.tombstones.is_deleting(id))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in pending {
            let Some(note) = self.open.get(&id) else {
                continue;
            };
            let version = note.autosave.version();
            let snapshot = note.buffer.read(cx).text_snapshot();
            let edited_at = note.edited_at;
            let opens = self.fresh.contains(&id);
            let disk = self.disk.clone();
            let tombstones = self.tombstones.clone();
            // The id a refused write is kept under.
            let copy = self.unused_id();
            writes.push(cx.background_spawn(async move {
                let written = write_text(
                    &disk,
                    WriteGate::Quit(&tombstones),
                    &id,
                    version,
                    snapshot.clone(),
                    edited_at,
                    opens,
                );
                match written {
                    Ok(Saved::Conflict) => {
                        log::warn!(
                            "scratch notes: note {id} changed on disk; keeping it as {copy}"
                        );
                        if let Err(error) = write_copy(&disk, &copy, snapshot, true) {
                            log::error!(
                                "scratch notes: saving note {id} as {copy} at quit failed: {error}"
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::error!("scratch notes: saving note {id} at quit failed: {error}")
                    }
                }
            }));
        }
        async move {
            futures::future::join_all(writes).await;
        }
    }

    /// Makes every write fail with `error` (or succeed again with `None`).
    #[cfg(test)]
    pub(crate) fn fail_writes(&self, error: Option<&str>) {
        self.disk.lock().fail_writes = error.map(str::to_string);
    }

    /// The synchronous part of [`ScratchNotes::delete_note`]: the note is marked deleted and its
    /// deletion counts as running, but nothing is started, so it never finishes.
    #[cfg(test)]
    pub(crate) fn mark_deleted_only(&mut self, id: &NoteId) -> bool {
        self.mark_deleted(id)
    }

    /// Makes every deletion fail with `error` (or succeed again with `None`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_deletes(&self, error: Option<&str>) {
        self.disk.lock().fail_deletes = error.map(str::to_string);
    }

    /// Starts the note's write as the autosave timer does, but returns the write to run on a
    /// thread of the test's choosing; hand its result to [`ScratchNotes::finish_write`].
    #[cfg(test)]
    pub(crate) fn start_write_elsewhere(
        &mut self,
        id: &NoteId,
        cx: &mut Context<Self>,
    ) -> impl FnOnce() -> io::Result<Saved> + Send + 'static + use<> {
        let write = self.begin_write(id, cx).expect("a write can start");
        if let Some(note) = self.open.get_mut(id) {
            note.write = Some(Task::ready(()));
        }
        write
    }

    /// The foreground continuation of a write started by
    /// [`ScratchNotes::start_write_elsewhere`].
    #[cfg(test)]
    pub(crate) fn finish_write(
        &mut self,
        id: &NoteId,
        result: io::Result<Saved>,
        cx: &mut Context<Self>,
    ) {
        self.write_finished(id, result, cx);
    }

    /// The store mutex, for a test to hold while a write waits on it.
    #[cfg(test)]
    pub(crate) fn store_mutex(&self) -> Arc<Mutex<impl Sized + use<>>> {
        self.disk.clone()
    }

    /// Whether the note is marked deleted for the background writes.
    #[cfg(test)]
    pub(crate) fn is_deleted(&self, id: &NoteId) -> bool {
        self.tombstones.contains(id)
    }

    /// Whether the note's buffer is held by the registry.
    #[cfg(test)]
    pub(crate) fn is_open(&self, id: &NoteId) -> bool {
        self.open.contains_key(id)
    }
}

/// Feeds the edits of `buffer` to the autosave of note `id`.
fn subscribe_edits(
    id: NoteId,
    buffer: &Entity<Buffer>,
    cx: &mut Context<ScratchNotes>,
) -> Subscription {
    cx.subscribe(buffer, move |this, _, event, cx| {
        if let BufferEvent::Edited { .. } = event {
            this.buffer_edited(&id, cx);
        }
    })
}

/// Echoes `message` in the active window, or the first one; with no window it is only logged.
fn echo(message: SharedString, cx: &mut App) {
    let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        return;
    };
    window
        .update(cx, |_, window, cx| {
            bongos_minibuffer::message(window, cx, message)
        })
        .ok();
}
