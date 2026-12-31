//! The session of a Review tab: its view state and the notes of its pull request. It has no
//! window and no `Render`, so notes are added and relocated the same with or without a tab on
//! screen; [`crate::view::ReviewView`] holds an entity of it and draws from it.

use std::path::PathBuf;
use std::sync::Arc;

use bongos_review::ReviewSettings;
use bongos_review::notes_file::{NotesFile, NotesFileError};
use bongos_review::notes_relocation::Relocator;
use bongos_review::state::{ViewState, ViewStateStore};
use bongos_review::store::HeadMoved;
use bongos_review_model::{NewNote, NoteEdit, PrFile, PrKey};
use fs::Fs;
use gpui::{App, AppContext as _, Context, Entity, Task};
use settings::Settings as _;

pub struct ReviewSession {
    pub(crate) task_id: String,
    pub(crate) state: ViewState,
    pub(crate) state_store: ViewStateStore,
    /// Where the notes of the pull request are kept, when the work store knows the task.
    notes_path: Option<PathBuf>,
    /// The notes of the pull request, once a file system is known.
    pub(crate) notes: Option<Entity<NotesFile>>,
    fs: Option<Arc<dyn Fs>>,
    relocator: Option<Arc<dyn Relocator>>,
    relocation: Task<()>,
}

impl ReviewSession {
    pub fn new(
        task_id: String,
        state: ViewState,
        state_store: ViewStateStore,
        notes_path: Option<PathBuf>,
    ) -> Self {
        Self {
            task_id,
            state,
            state_store,
            notes_path,
            notes: None,
            fs: None,
            relocator: None,
            relocation: Task::ready(()),
        }
    }

    pub fn notes(&self) -> Option<&Entity<NotesFile>> {
        self.notes.as_ref()
    }

    pub fn has_fs(&self) -> bool {
        self.fs.is_some()
    }

    pub fn fs(&self) -> Option<Arc<dyn Fs>> {
        self.fs.clone()
    }

    /// Gives the session the file system its notes file is read and written through. Does
    /// nothing when it has one already; returns whether it was taken.
    pub fn set_fs(&mut self, fs: Arc<dyn Fs>) -> bool {
        if self.fs.is_some() {
            return false;
        }
        self.fs = Some(fs);
        true
    }

    /// The session now follows another pull request, whose notes are in `notes_path`.
    pub fn switch_pr(&mut self, key: PrKey, notes_path: Option<PathBuf>) {
        self.notes_path = notes_path;
        self.notes = None;
        self.relocator = None;
        self.relocation = Task::ready(());
        self.state.open_pr = Some(key);
    }

    /// Makes the notes file of the pull request `key` when the file system and the path are
    /// known and it was not made yet; returns it when made now.
    pub fn start_notes(&mut self, key: PrKey, cx: &mut Context<Self>) -> Option<Entity<NotesFile>> {
        let (Some(fs), Some(path)) = (self.fs.clone(), self.notes_path.clone()) else {
            return None;
        };
        if self.notes.is_some() {
            return None;
        }
        let notes = cx.new(|cx| NotesFile::new(fs, path, key, cx));
        self.notes = Some(notes.clone());
        Some(notes)
    }

    /// Adds `note` to the notes file. Fails with `Closed` while there is no notes file.
    pub fn add_note(
        &mut self,
        note: NewNote,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), NotesFileError>> {
        let Some(notes) = self.notes.clone() else {
            return Task::ready(Err(NotesFileError::Closed));
        };
        notes.update(cx, |notes, cx| notes.apply(NoteEdit::Add(note), cx))
    }

    /// Replaces what reads the blobs for the notes after the head moved; a test supplies its own.
    pub fn set_relocator(&mut self, relocator: Arc<dyn Relocator>) {
        self.relocator = Some(relocator);
    }

    /// The head of the pull request moved: finds the notes of the changed files again in the new
    /// head (and merge base), moves them or marks them stale in one write, then removes the
    /// `prev-head` marker. `fallback` reads the blobs unless a relocator was set.
    pub fn relocate_notes(
        &mut self,
        moved: HeadMoved,
        files: Vec<PrFile>,
        fallback: Arc<dyn Relocator>,
        cx: &mut Context<Self>,
    ) {
        let Some(notes) = self.notes.clone() else {
            return;
        };
        let relocator = self.relocator.clone().unwrap_or(fallback);
        self.relocation = cx.spawn(async move |_, cx| {
            let (sources, marker) = match relocator.prepare(moved.clone(), files).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    log::warn!("could not read the files the notes move in: {error}");
                    return;
                }
            };
            let relocated =
                notes.update(cx, |notes, cx| notes.relocate(&moved, sources, marker, cx));
            if let Err(error) = relocated.await {
                log::warn!("could not move the notes to the new head: {error}");
            }
        });
    }

    /// Applies `change` to the state of the session and to the saved state, which the files
    /// column writes too.
    pub fn update_state(&mut self, cx: &App, change: impl Fn(&mut ViewState)) {
        change(&mut self.state);
        self.save_with(cx, change);
    }

    /// Applies `change` to the saved state only: the session's own state was changed already.
    pub fn save_with(&self, cx: &App, change: impl Fn(&mut ViewState)) {
        // Read the state again: the files column keeps its own marks in the same file.
        let mut saved = self
            .state_store
            .load(&self.task_id, ReviewSettings::get_global(cx));
        change(&mut saved);
        if let Err(error) = self.state_store.save(&self.task_id, &saved) {
            log::warn!(
                "could not save the review view state of {}: {error}",
                self.task_id
            );
        }
    }
}
