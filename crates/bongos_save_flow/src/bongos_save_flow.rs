//! The save modal of scratch buffers: a chain of minibuffer sessions over the save flow model
//! (where the text goes, then the note's name), and the save that follows.
//!
//! The first session lists the projects, then the fixed choices. Picking a project or
//! `Save as a scratch note` asks the note's name: the input starts empty with the default drawn as
//! its placeholder, and an invalid or taken name is refused while the session stays open.
//! Canceling any session ends the chain with nothing written.
//!
//! `Make a new project` first asks the project's name (hint `project-<n>`, refused when any
//! project's title or slug uses it, or has the slug it makes), then the note's name. The project is made only on the last
//! RET, before the note is written, so canceling on the way makes nothing. A failed create writes
//! no note; a note that fails after the project was made leaves the project, empty. Typing a
//! prefix of `Full setup` at the project name shows that row: it runs the whole `project: new`
//! flow, whose project the note name step then saves to; canceling it reopens the first session,
//! unless another session or modal took its place.
//!
//! The save never runs on the input path. On the last RET the session closes, the buffer's
//! snapshot (a cheap clone) is taken and every editor of the buffer made read-only, so nothing
//! typed after the answer is lost; the text is built and written on a background task. A written note opens in
//! the pane of the scratch buffer, at the same tab index with the cursor at the same offset, and
//! the scratch buffer is dropped, which frees its name. A failed write makes the buffer writable
//! again, keeps it a scratch buffer with its text, and the echo area says why.

mod palette;
mod project_note_move;
mod scratch_note_move;
mod write;

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use bongos_buffers::ScratchBuffers;
use bongos_buffers::save::{
    Reply, ScratchSaveRequest, ask_file_path, begin_note_write, set_scratch_save_handler,
};
use bongos_minibuffer::{Candidate, DynamicSource, Outcome, Session, Source};
use bongos_notes::{Scope, ScopeKind};
use bongos_save_flow_model::{
    Advance, Destination, Flow, FlowResult, ProjectEntry, ProjectRef, Purpose, Refusal, Row, Setup,
    Step, Target,
};
use bongos_scratch::{NoteId, ScratchNotes};
use bongos_work::model::slug::slugify;
use bongos_work::{Then, WorkStore};
use editor::{Editor, MultiBufferOffset, SelectionEffects};
use futures::channel::{mpsc, oneshot};
use gpui::{
    Action as _, App, AppContext as _, AsyncWindowContext, Context, Entity, EntityId, Global,
    SharedString, Task, WeakEntity, Window,
};
use language::Buffer;
use project::ProjectPath;
use workspace::{
    ItemHandle, MinibufferMessageKind, MinibufferRouting, MultiWorkspace, Pane, Workspace,
};

use crate::write::ProjectWriter;

/// The name the first session (where the text goes) is routed under (`minibuffer.enabled_for`).
pub const WHERE_HOST: &str = "scratch_save_where";

/// The name the note name session is routed under (`minibuffer.enabled_for`).
pub const NAME_HOST: &str = "scratch_save_name";

/// The name the quick project name session is routed under (`minibuffer.enabled_for`).
pub const PROJECT_HOST: &str = "scratch_save_project";

/// The prompt of the first session.
pub const WHERE_PROMPT: &str = "Save to: ";

/// The prompt of the note name session.
pub const NAME_PROMPT: &str = "Note name: ";

/// The prompt of the quick project name session.
pub const PROJECT_PROMPT: &str = "Project name: ";

/// The row of the quick project name session that runs the whole `project: new` flow instead.
/// It shows while the input is a prefix of it; C-j answers such an input as a project name.
pub const FULL_SETUP_LABEL: &str = "Full setup";

/// What the echo area says when the quick project could not be made, so no note was written.
pub fn project_not_created_message(title: &str, reason: &str) -> String {
    format!("Not saved: project {title} could not be created: {reason}")
}

/// What the echo area says when the quick project was made but its note could not be written.
pub fn project_kept_message(title: &str, reason: &str) -> String {
    format!("Created project {title}, but the note was not saved: {reason}")
}

/// What the echo area says while a note is written.
pub const SAVING_MESSAGE: &str = "Saving…";

/// What the echo area says when the editor does not show a scratch buffer.
pub const NOT_SCRATCH_MESSAGE: &str = "This is not a scratch buffer";

/// What the echo area says after a note was written and opened.
pub fn saved_message(name: &str) -> String {
    format!("Saved as note {name}")
}

/// What the echo area says when the note could not be written.
pub fn not_saved_message(reason: &str) -> String {
    format!("Not saved: {reason}")
}

/// What the echo area says when the note was written but could not be opened.
pub fn not_opened_message(name: &str, reason: &str) -> String {
    format!("Saved as note {name}, but it could not be opened: {reason}")
}

/// What the echo area says when a save of the buffer is already being written.
pub const ALREADY_SAVING_MESSAGE: &str = "This buffer is already being saved";

/// What the echo area says when the buffer changed while its note was written.
pub fn changed_message(name: &str) -> String {
    format!("Saved as note {name}, but the buffer changed during the save, so it was kept")
}

/// The buffers whose note is being written.
#[derive(Default)]
struct SavesInProgress(Rc<RefCell<HashSet<EntityId>>>);

impl Global for SavesInProgress {}

/// Marks a buffer as being saved until dropped, on every exit path.
struct SaveGuard {
    saving: Rc<RefCell<HashSet<EntityId>>>,
    buffer: EntityId,
}

impl SaveGuard {
    /// Marks `buffer`, or None when a save of it is already in progress.
    fn begin(buffer: EntityId, cx: &mut App) -> Option<SaveGuard> {
        if !cx.has_global::<SavesInProgress>() {
            cx.set_global(SavesInProgress::default());
        }
        let saving = cx.global::<SavesInProgress>().0.clone();
        let fresh = saving.borrow_mut().insert(buffer);
        fresh.then(|| SaveGuard { saving, buffer })
    }

    fn in_progress(buffer: EntityId, cx: &App) -> bool {
        cx.try_global::<SavesInProgress>()
            .is_some_and(|saving| saving.0.borrow().contains(&buffer))
    }
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        self.saving.borrow_mut().remove(&self.buffer);
    }
}

/// What to save.
pub struct SaveRequest {
    /// An editor of the scratch buffer to save, usually the one in the active pane.
    pub editor: Entity<Editor>,
}

pub use palette::{gated_action_types, hide_while_save_flow_off};
pub use project_note_move::{
    COPYING_MESSAGE, MOVING_MESSAGE, NO_NOTE_MESSAGE, NOT_PROJECT_NOTE_MESSAGE, copied_message,
    moved_message, not_done_message, notes,
};
pub use scratch_note_move::{EMPTY_NOTE_MESSAGE, kept_after_edit_message, not_deleted_message};

/// Routes the saves of scratch buffers (`C-x C-s`, `C-x C-w`) to the save modal while
/// `scratch_buffers.save_flow` is on, registers `notes: copy to other project` and
/// `notes: move to other project` on every workspace, and hides those two and `project: set up`
/// from the command palette while the setting is off. Call after `bongos_buffers::init`,
/// `bongos_emacs::init`, `bongos_work::init_palette` and `command_palette_hooks::init`.
pub fn init(cx: &mut App) {
    set_scratch_save_handler(
        Rc::new(|request: ScratchSaveRequest, window, cx| {
            let ScratchSaveRequest {
                editor,
                buffer,
                name,
                reply,
            } = request;
            begin(editor, buffer, name, Some(reply), window, cx);
        }),
        cx,
    );
    palette::init(cx);
    for name in [
        notes::CopyToOtherProject::name_for_type(),
        notes::MoveToOtherProject::name_for_type(),
    ] {
        bongos_emacs::prefix_arg::declare(cx, name, bongos_emacs::prefix_arg::Meaning::Ignored);
    }
    cx.observe_new(|workspace: &mut Workspace, _, _| project_note_move::register(workspace))
        .detach();
    hide_while_save_flow_off(
        &[
            TypeId::of::<notes::CopyToOtherProject>(),
            TypeId::of::<notes::MoveToOtherProject>(),
        ],
        cx,
    );
}

/// Opens the save modal for the scratch buffer of `request`. The first session opens once the
/// names already taken have been read in the background. An editor that does not show a scratch
/// buffer echoes [`NOT_SCRATCH_MESSAGE`] and opens nothing.
pub fn open_save(
    _: &mut Workspace,
    request: SaveRequest,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) {
    let editor = request.editor;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton();
    let buffer_name = buffer.as_ref().and_then(|buffer| {
        let registry = ScratchBuffers::global(cx)?;
        registry.read(cx).name_of(buffer).map(str::to_string)
    });
    let (Some(buffer), Some(buffer_name)) = (buffer, buffer_name) else {
        echo(
            window,
            cx,
            NOT_SCRATCH_MESSAGE,
            MinibufferMessageKind::Error,
        );
        return;
    };
    begin(editor, buffer, buffer_name, None, window, cx);
}

/// Starts the modal for a buffer the registry knows as `buffer_name`; `reply` is the pane's
/// answer of a save that came through the save handler.
fn begin(
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    buffer_name: String,
    reply: Option<Reply>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if SaveGuard::in_progress(buffer.entity_id(), cx) {
        echo(
            window,
            cx,
            ALREADY_SAVING_MESSAGE,
            MinibufferMessageKind::Error,
        );
        if let Some(reply) = reply {
            reply.send(None);
        }
        return;
    }
    let workspace = cx.entity().downgrade();
    start(workspace, editor, buffer, buffer_name, reply, window, cx);
}

/// Reads the projects and the names already taken (in the background), then opens the first
/// session.
fn start(
    workspace: WeakEntity<Workspace>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    buffer_name: String,
    reply: Option<Reply>,
    window: &mut Window,
    cx: &mut App,
) {
    let projects = project_scopes(cx);
    let (used_project_names, project_slugs) = project_names(cx);
    let listing =
        ScratchNotes::global(cx).map(|notes| notes.update(cx, |notes, cx| notes.notes(cx)));
    window
        .spawn(cx, async move |cx| {
            let scratch_notes = match listing {
                Some(listing) => listing
                    .await
                    .map(|list| list.notes.into_iter().map(|note| note.name).collect())
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let scopes = projects.clone();
            let entries = cx
                .background_spawn(async move { scopes.iter().map(project_entry).collect() })
                .await;
            let setup = Setup {
                purpose: Purpose::Save,
                projects: entries,
                scratch_notes,
                used_project_names,
                source_project: None,
                source_name: None,
                buffer_name: Some(buffer_name.clone()),
            };
            let chain = Chain {
                flow: Flow::new(setup),
                workspace,
                editor,
                buffer,
                buffer_name,
                reply,
                projects: Arc::new(projects),
                project_slugs: Arc::new(project_slugs),
                source: None,
            };
            cx.update(|window, cx| ask_where(chain, window, cx)).ok();
        })
        .detach();
}

/// The names a new project cannot take, from every project of the Work tree (archived and
/// read-only ones too): each title and slug, then the slugs alone, which a new name's slug is
/// checked against.
fn project_names(cx: &App) -> (Vec<String>, Vec<String>) {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return (Vec::new(), Vec::new());
    };
    let slugs: Vec<String> = tree
        .projects
        .iter()
        .map(|project| project.slug.clone())
        .collect();
    let used = tree
        .projects
        .iter()
        .flat_map(|project| {
            let title = project.file.as_ref().map(|file| file.title.clone());
            title.into_iter().chain([project.slug.clone()])
        })
        .collect();
    (used, slugs)
}

/// Submits the quick project name: the flow refuses a title or slug used as typed, and a name
/// whose slug a project has is refused too, as the create would refuse it.
fn submit_project_name(flow: &Flow, slugs: &[String], input: &str) -> Result<Advance, Refusal> {
    let advance = flow.submit(input)?;
    if let Advance::Next(next) = &advance
        && let Step::NoteName {
            target: Target::NewProject { title },
        } = next.step()
    {
        let slug = slugify(title.trim());
        if slugs.iter().any(|used| used.eq_ignore_ascii_case(&slug)) {
            return Err(Refusal::ProjectTaken {
                name: title.clone(),
            });
        }
    }
    Ok(advance)
}

/// The writable projects of the Work tree, as note scopes.
fn project_scopes(cx: &App) -> Vec<Scope> {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return Vec::new();
    };
    bongos_notes::resolve(&tree, None, None)
        .projects
        .into_iter()
        .filter(|scope| scope.writable && !scope.archived)
        .collect()
}

/// A project and the names of the notes it has. Reads the disk.
fn project_entry(scope: &Scope) -> ProjectEntry {
    let dir = scope.directory.parent().unwrap_or(&scope.directory);
    ProjectEntry {
        project: ProjectRef {
            id: scope.id.clone(),
            name: scope.title.clone(),
        },
        notes: bongos_notes_model::ops::taken_note_names(dir).unwrap_or_default(),
    }
}

/// One save modal: the flow so far and what the save needs once it is answered.
#[derive(Clone)]
struct Chain {
    flow: Flow,
    workspace: WeakEntity<Workspace>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    buffer_name: String,
    /// The pane's answer, when the save came from `C-x C-s` or `C-x C-w`; answered with the file
    /// chosen, or `None` once a note takes the text.
    reply: Option<Reply>,
    projects: Arc<Vec<Scope>>,
    /// The slug of every project of the Work tree.
    project_slugs: Arc<Vec<String>>,
    /// The note a copy or move starts from; none for a save of a scratch buffer.
    source: Option<MoveSource>,
}

/// The note a copy or move starts from.
#[derive(Clone)]
enum MoveSource {
    Project(Rc<project_note_move::NoteSource>),
    Scratch(Rc<scratch_note_move::ScratchSource>),
}

impl Chain {
    fn at(&self, flow: Flow) -> Chain {
        Chain {
            flow,
            ..self.clone()
        }
    }

    /// The chain at the note name step for `project`, which the full `project: new` flow made.
    /// The projects are read again so the save finds the new one.
    fn with_created_project(&self, project: bongos_work::ProjectRef, cx: &App) -> Chain {
        let mut scopes = project_scopes(cx);
        let scope = match scopes
            .iter()
            .find(|scope| scope.directory == project.notes_dir)
        {
            Some(scope) => scope.clone(),
            None => {
                let scope = Scope {
                    kind: ScopeKind::Project,
                    directory: project.notes_dir,
                    id: project.slug,
                    title: project.title,
                    writable: true,
                    archived: false,
                };
                scopes.push(scope.clone());
                scope
            }
        };
        let flow = self.flow.project_created(ProjectRef {
            id: scope.id,
            name: scope.title,
        });
        Chain {
            flow,
            projects: Arc::new(scopes),
            ..self.clone()
        }
    }

    fn open(&self, session: Session, window: &mut Window, cx: &mut App) {
        let opened = self.workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx)
        });
        #[cfg(test)]
        if let Ok(handle) = opened {
            cx.set_global(LastSession(handle));
        }
        #[cfg(not(test))]
        drop(opened);
    }
}

/// The session the chain opened last, for tests to read its rows.
#[cfg(test)]
struct LastSession(bongos_minibuffer::SessionHandle);

#[cfg(test)]
impl gpui::Global for LastSession {}

/// The default the quick project name session opened with last, for tests to read.
#[cfg(test)]
struct LastProjectHint(String);

#[cfg(test)]
impl gpui::Global for LastProjectHint {}

/// The first session: the rows of the flow for the typed text, projects first.
fn ask_where(chain: Chain, window: &mut Window, cx: &mut App) {
    let flow = chain.flow.clone();
    let source: DynamicSource = Box::new(move |query, _, _| {
        let rows = flow
            .rows(&query)
            .into_iter()
            .map(|row| Candidate::new(row.label().to_string(), row))
            .collect();
        let (mut sender, receiver) = mpsc::channel(1);
        sender.try_send(rows).ok();
        receiver
    });
    let next = chain.clone();
    let session = Session::completing_read(WHERE_HOST, WHERE_PROMPT)
        .source(Source::Dynamic(source))
        .no_history()
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(row) = value.downcast_ref::<Row>()
            {
                chose(next, row, window, cx);
            }
        });
    chain.open(session, window, cx);
}

fn chose(chain: Chain, row: &Row, window: &mut Window, cx: &mut App) {
    match chain.flow.choose(row) {
        Advance::Next(flow) if matches!(flow.step(), Step::NoteName { .. }) => {
            ask_name(chain.at(flow), window, cx)
        }
        Advance::Next(flow) if matches!(flow.step(), Step::NewProjectName) => {
            ask_project_name(chain.at(flow), window, cx)
        }
        Advance::Done(FlowResult::Destination(Destination::File)) => ask_file(chain, window, cx),
        _ => {}
    }
}

/// `Save as a file`: the file name is asked as `C-x C-w` asks it, and the pane writes the file
/// and turns the buffer into a file buffer. Without the pane's reply (the modal opened by
/// [`open_save`]) there is nobody to write it.
fn ask_file(chain: Chain, window: &mut Window, cx: &mut App) {
    let Some(reply) = chain.reply.clone() else {
        return;
    };
    let name = chain.buffer_name.clone();
    let asked = chain.workspace.update(cx, |workspace, cx| {
        ask_file_path(reply.clone(), &name, workspace, window, cx)
    });
    if asked.is_err() {
        reply.send(None);
    }
}

/// The value of the `Full setup` row.
struct FullSetupRow;

/// Whether the project name session shows the `Full setup` row for `query`: a prefix of it.
fn shows_full_setup(query: &str) -> bool {
    let query = query.trim_start().to_lowercase();
    !query.is_empty() && FULL_SETUP_LABEL.to_lowercase().starts_with(&query)
}

/// The quick project name session: the input is empty and shows the default (`project-<n>`); a
/// name a project's title or slug uses is refused and keeps the session open. Nothing is made
/// here: the project is created on the note name step's RET.
fn ask_project_name(chain: Chain, window: &mut Window, cx: &mut App) {
    let hint = chain.flow.hint();
    #[cfg(test)]
    cx.set_global(LastProjectHint(hint.clone()));
    let source: DynamicSource = Box::new(move |query, _, _| {
        let rows = if shows_full_setup(&query) {
            vec![Candidate::new(FULL_SETUP_LABEL, FullSetupRow)]
        } else {
            Vec::new()
        };
        let (mut sender, receiver) = mpsc::channel(1);
        sender.try_send(rows).ok();
        receiver
    });
    let check_flow = chain.flow.clone();
    let check_slugs = chain.project_slugs.clone();
    let next = chain.clone();
    let session = Session::completing_read(PROJECT_HOST, PROJECT_PROMPT)
        .source(Source::Dynamic(source))
        .free_input(true)
        .default(hint)
        .default_as_placeholder()
        .no_history()
        .check(move |input| {
            submit_project_name(&check_flow, &check_slugs, input)
                .map(|_| ())
                .map_err(|refusal| SharedString::from(refusal.message()))
        })
        .on_confirm(move |outcome, window, cx| match outcome {
            Outcome::Candidate(value) if value.downcast_ref::<FullSetupRow>().is_some() => {
                if next.flow.full_setup().is_some() {
                    full_setup(next, window, cx);
                }
            }
            Outcome::Candidate(_) => {}
            Outcome::Input(input) => {
                match submit_project_name(&next.flow, &next.project_slugs, &input) {
                    Ok(Advance::Next(flow)) if matches!(flow.step(), Step::NoteName { .. }) => {
                        ask_name(next.at(flow), window, cx)
                    }
                    Ok(_) => {}
                    Err(refusal) => {
                        echo(window, cx, &refusal.message(), MinibufferMessageKind::Error)
                    }
                }
            }
        });
    chain.open(session, window, cx);
}

/// Hands the chain to the whole `project: new` flow. The project it makes is saved to from the
/// note name step; when it ends without one (canceled, or failed with its own message), the
/// first session opens again, over the projects and names read again (a create that failed late
/// may have made its project).
///
/// The flow calls nothing when it ends without a project, so its end is seen as the drop of the
/// continuation it was given. That drop also comes when something else replaced its question (a
/// new minibuffer session or modal cancels the open one), so the first session reopens only when
/// no modal is open by then: one the user opened is never replaced.
fn full_setup(chain: Chain, window: &mut Window, cx: &mut App) {
    let (sender, receiver) = oneshot::channel::<bongos_work::ProjectRef>();
    let on_done: Then<bongos_work::ProjectRef> = Box::new(move |project, _, _, _| {
        sender.send(project).ok();
    });
    let started = chain.workspace.update(cx, |workspace, cx| {
        bongos_work::new_project_then(on_done, workspace, window, cx)
    });
    if started.is_err() {
        return;
    }
    window
        .spawn(cx, async move |cx| {
            let made = receiver.await;
            cx.update(|window, cx| match made {
                Ok(project) => {
                    let chain = chain.with_created_project(project, cx);
                    ask_name(chain, window, cx)
                }
                Err(_) => {
                    let busy = chain
                        .workspace
                        .update(cx, |workspace, cx| workspace.has_active_modal(window, cx))
                        .unwrap_or(true);
                    if busy {
                        return;
                    }
                    match chain.source.clone() {
                        Some(MoveSource::Project(source)) => project_note_move::start(
                            chain.workspace,
                            chain.editor,
                            chain.buffer,
                            source,
                            window,
                            cx,
                        ),
                        Some(MoveSource::Scratch(source)) => scratch_note_move::start(
                            chain.workspace,
                            chain.editor,
                            chain.buffer,
                            source,
                            window,
                            cx,
                        ),
                        None => start(
                            chain.workspace,
                            chain.editor,
                            chain.buffer,
                            chain.buffer_name,
                            chain.reply,
                            window,
                            cx,
                        ),
                    }
                }
            })
            .ok();
        })
        .detach();
}

/// The note name session: the input is empty and shows the default; the check refuses an invalid
/// or taken name and keeps the session open.
fn ask_name(chain: Chain, window: &mut Window, cx: &mut App) {
    let hint = chain.flow.hint();
    let held_names = match chain.flow.step() {
        Step::NoteName {
            target: Target::Scratch,
        } => ScratchNotes::global(cx).map(|notes| {
            let check = notes.read(cx).name_check(&unsaved_note_id());
            Box::new(check) as Box<dyn Fn(&str) -> Result<(), SharedString>>
        }),
        _ => None,
    };
    let check_flow = chain.flow.clone();
    let next = chain.clone();
    let session = Session::string(NAME_HOST, NAME_PROMPT)
        .default(hint)
        .default_as_placeholder()
        .no_history()
        .check(move |input| {
            check_flow
                .submit(input)
                .map_err(|refusal| SharedString::from(refusal.message()))?;
            match &held_names {
                Some(check) => check(input.trim()),
                None => Ok(()),
            }
        })
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(input) = outcome else {
                return;
            };
            match next.flow.submit(&input) {
                Ok(Advance::Done(FlowResult::Destination(destination))) => {
                    save(next, destination, window, cx)
                }
                Ok(_) => {}
                Err(refusal) => echo(window, cx, &refusal.message(), MinibufferMessageKind::Error),
            }
        });
    chain.open(session, window, cx);
}

/// The scratch store's name check skips the note it is given, for a rename. A new note has no id
/// yet, so it is checked as a note that cannot exist: generated ids start with a date and a file
/// stem never starts with a control character.
fn unsaved_note_id() -> NoteId {
    NoteId::parse("\u{1}unsaved").expect("a valid note id")
}

/// Where a confirmed save writes.
enum Write {
    /// A new file `<notes>/<name>.md`, `notes` being the project's notes folder.
    Project {
        notes: std::path::PathBuf,
        name: String,
    },
    /// A note in a quick project titled `title`, which is created first.
    NewProject {
        title: String,
        name: String,
    },
    Scratch {
        name: String,
    },
}

/// Makes the quick project titled `title` and resolves once the Work tree shows it.
type ProjectCreator = Rc<
    dyn Fn(
        String,
        &mut Workspace,
        &Window,
        &mut Context<Workspace>,
    ) -> Task<Result<bongos_work::ProjectRef>>,
>;

/// What a successful write made.
enum Written {
    Project(std::path::PathBuf),
    Scratch(NoteId),
}

/// The tab the scratch buffer had, which the note takes over.
struct Place {
    pane: Entity<Pane>,
    index: Option<usize>,
    cursor: MultiBufferOffset,
}

fn save(chain: Chain, destination: Destination, window: &mut Window, cx: &mut App) {
    match chain.source.clone() {
        Some(MoveSource::Project(source)) => {
            return project_note_move::confirmed(chain, source, destination, window, cx);
        }
        Some(MoveSource::Scratch(source)) => {
            return scratch_note_move::confirmed(chain, source, destination, window, cx);
        }
        None => {}
    }
    let write = match destination {
        Destination::ProjectNote { project, name } => {
            let Some(scope) = chain.projects.iter().find(|scope| scope.id == project.id) else {
                let reason = format!("project {} is gone", project.name);
                echo(
                    window,
                    cx,
                    &not_saved_message(&reason),
                    MinibufferMessageKind::Error,
                );
                return;
            };
            Write::Project {
                notes: scope.directory.clone(),
                name,
            }
        }
        Destination::ScratchNote { name } => Write::Scratch { name },
        Destination::NewProject { title, name } => Write::NewProject { title, name },
        Destination::File => return ask_file(chain, window, cx),
    };
    // A note is written here, so the pane has nothing to do.
    if let Some(reply) = &chain.reply {
        reply.send(None);
    }
    let Some(workspace) = chain.workspace.upgrade() else {
        return;
    };
    let pane = workspace
        .read(cx)
        .pane_for(&chain.editor)
        .unwrap_or_else(|| workspace.read(cx).active_pane().clone());
    let index = pane.read(cx).index_for_item(&chain.editor);
    let cursor = chain.editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .head()
    });
    let place = Place {
        pane,
        index,
        cursor,
    };
    let buffer = chain.buffer.clone();
    let Some(guard) = SaveGuard::begin(buffer.entity_id(), cx) else {
        echo(
            window,
            cx,
            ALREADY_SAVING_MESSAGE,
            MinibufferMessageKind::Error,
        );
        return;
    };
    // The save that asked waits for the note; dropping this says the note did not replace it.
    let note_write = chain.reply.as_ref().map(|_| begin_note_write(&buffer, cx));
    let snapshot = buffer.read(cx).snapshot();
    let saved_version = snapshot.version().clone();
    // Typing after the answer would not reach the note, so the buffer takes none until the
    // write is done.
    let locked = lock_editors(&buffer, &chain.editor, &workspace, cx);
    let locked = EditorLock::new(locked, cx);
    echo(window, cx, SAVING_MESSAGE, MinibufferMessageKind::Message);
    let hooks = take_hooks(cx);
    let notes = ScratchNotes::global(cx);
    let name = match &write {
        Write::Project { name, .. } | Write::NewProject { name, .. } | Write::Scratch { name } => {
            name.clone()
        }
    };
    let workspace = chain.workspace.clone();
    window
        .spawn(cx, async move |cx| {
            let _guard = guard;
            let note_write = note_write;
            // A quick project is made before its note, and only here, on the last answer.
            let (write, made_project) = match write {
                Write::NewProject { title, name } => {
                    let create = hooks.create_project.clone();
                    let creating = workspace.update_in(cx, |workspace, window, cx| {
                        create(title.clone(), workspace, window, cx)
                    });
                    let created = match creating {
                        Ok(creating) => creating.await,
                        Err(error) => Err(error),
                    };
                    match created {
                        Ok(project) => (
                            Write::Project {
                                notes: project.notes_dir,
                                name,
                            },
                            Some(project.title),
                        ),
                        Err(error) => {
                            cx.update(|window, cx| {
                                locked.unlock(cx);
                                let message =
                                    project_not_created_message(&title, &format!("{error:#}"));
                                echo(window, cx, &message, MinibufferMessageKind::Error);
                            })
                            .ok();
                            return;
                        }
                    }
                }
                write => (write, None),
            };
            let gate = hooks.gate;
            let text = cx
                .background_spawn(async move {
                    if let Some(gate) = gate {
                        gate.await.ok();
                    }
                    write::text_of(&snapshot)
                })
                .await;
            let written = match write_note(write, text, hooks.project_writer, notes, cx).await {
                Ok(written) => written,
                Err(error) => {
                    cx.update(|window, cx| {
                        locked.unlock(cx);
                        let reason = format!("{error:#}");
                        // The quick project is real and stays, empty; the message names it.
                        let message = match &made_project {
                            Some(title) => project_kept_message(title, &reason),
                            None => not_saved_message(&reason),
                        };
                        echo(window, cx, &message, MinibufferMessageKind::Error);
                    })
                    .ok();
                    return;
                }
            };
            let opened = open_written(&workspace, &place.pane, written, cx).await;
            cx.update(|window, cx| match opened {
                Ok(item) => {
                    if buffer.read(cx).version() == saved_version {
                        locked.keep();
                        replace_scratch(item, &place, &buffer, &name, window, cx);
                        if let Some(note_write) = note_write {
                            note_write.finish(true);
                        }
                    } else {
                        // Text reached the buffer after the snapshot, so it is not in the note.
                        locked.unlock(cx);
                        echo(
                            window,
                            cx,
                            &changed_message(&name),
                            MinibufferMessageKind::Error,
                        );
                    }
                }
                Err(error) => {
                    locked.unlock(cx);
                    let message = not_opened_message(&name, &format!("{error:#}"));
                    echo(window, cx, &message, MinibufferMessageKind::Error);
                }
            })
            .ok();
        })
        .detach();
}

/// Makes every editor of `buffer` read-only (the scratch registry's held editor, `editor`, and
/// the editors of it in the panes of every window) and returns the ones that were writable.
///
/// The editors are locked rather than the buffer's capability: an editor checks typed text
/// against its multibuffer's copy of the buffer's state, which a capability change does not
/// refresh, so a buffer made writable again could keep refusing typing.
fn lock_editors(
    buffer: &Entity<Buffer>,
    editor: &Entity<Editor>,
    workspace: &Entity<Workspace>,
    cx: &mut App,
) -> Vec<Entity<Editor>> {
    let mut editors = vec![editor.clone()];
    if let Some(registry) = ScratchBuffers::global(cx) {
        let registry = registry.read(cx);
        if let Some(entry) = registry.name_of(buffer).and_then(|name| registry.get(name)) {
            editors.push(entry.editor.clone());
        }
    }
    // The window being updated cannot be read through its handle, so its workspace is named.
    let mut workspaces = vec![workspace.clone()];
    workspaces.extend(
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .filter_map(|window| window.read(cx).ok())
            .flat_map(|multi_workspace| multi_workspace.workspaces().cloned().collect::<Vec<_>>()),
    );
    workspaces.dedup();
    for workspace in workspaces {
        for pane in workspace.read(cx).panes() {
            for item in pane.read(cx).items() {
                if let Some(shown) = item.act_as::<Editor>(cx)
                    && shown.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer)
                {
                    editors.push(shown);
                }
            }
        }
    }
    editors.sort_by_key(|editor| editor.entity_id());
    editors.dedup();
    editors.retain(|editor| !editor.read(cx).read_only(cx));
    for editor in &editors {
        editor.update(cx, |editor, cx| {
            editor.set_read_only(true);
            cx.notify();
        });
    }
    editors
}

/// Makes the editors [`lock_editors`] locked writable again.
fn unlock_editors(editors: &[Entity<Editor>], cx: &mut App) {
    for editor in editors {
        editor.update(cx, |editor, cx| {
            editor.set_read_only(false);
            cx.notify();
        });
    }
}

/// The editors a save locked. They are made writable again by [`EditorLock::unlock`], or, when
/// the save is dropped before it ends (its task dropped), on the next turn of the app, since a
/// drop may come while the app is being updated. A saved note keeps them, through
/// [`EditorLock::keep`].
struct EditorLock {
    editors: Vec<Entity<Editor>>,
    cx: gpui::AsyncApp,
}

impl EditorLock {
    fn new(editors: Vec<Entity<Editor>>, cx: &mut App) -> Self {
        Self {
            editors,
            cx: cx.to_async(),
        }
    }

    fn unlock(mut self, cx: &mut App) {
        unlock_editors(&std::mem::take(&mut self.editors), cx);
    }

    /// Leaves the editors read-only: the buffer they show was replaced by its note.
    fn keep(mut self) {
        self.editors.clear();
    }
}

impl Drop for EditorLock {
    fn drop(&mut self) {
        let editors = std::mem::take(&mut self.editors);
        if editors.is_empty() {
            return;
        }
        let cx = self.cx.clone();
        self.cx
            .foreground_executor()
            .spawn(async move { cx.update(|cx| unlock_editors(&editors, cx)) })
            .detach();
    }
}

/// Writes the note in the background: a project note through the notes store, a scratch note
/// through the scratch store.
async fn write_note(
    write: Write,
    text: String,
    project_writer: ProjectWriter,
    notes: Option<Entity<ScratchNotes>>,
    cx: &mut AsyncWindowContext,
) -> Result<Written> {
    match write {
        Write::Project { notes, name } => {
            let path = cx
                .background_spawn(async move {
                    write::write_project_note(&notes, &name, &text, &project_writer)
                })
                .await?;
            Ok(Written::Project(path))
        }
        Write::NewProject { .. } => Err(anyhow!("the project is not created yet")),
        Write::Scratch { name } => {
            let notes = notes.ok_or_else(|| anyhow!("scratch notes are not set up"))?;
            let creating = cx.update(|_, cx| {
                notes.update(cx, |notes, cx| notes.create_with_text(name, text, cx))
            })?;
            let id = creating.await.map_err(|error| anyhow!("{error}"))?;
            Ok(Written::Scratch(id))
        }
    }
}

/// Opens the written note in `pane`.
async fn open_written(
    workspace: &WeakEntity<Workspace>,
    pane: &Entity<Pane>,
    written: Written,
    cx: &mut AsyncWindowContext,
) -> Result<Box<dyn ItemHandle>> {
    match written {
        Written::Project(path) => {
            let found = workspace.update(cx, |workspace, cx| {
                workspace.project().update(cx, |project, cx| {
                    project.find_or_create_worktree(&path, false, cx)
                })
            })?;
            let (worktree, path) = found.await?;
            let worktree_id = cx.update(|_, cx| worktree.read(cx).id())?;
            let pane = pane.downgrade();
            let opened = workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_path(
                    ProjectPath { worktree_id, path },
                    Some(pane),
                    true,
                    window,
                    cx,
                )
            })?;
            opened.await
        }
        Written::Scratch(id) => {
            let pane = pane.clone();
            let opened = workspace.update_in(cx, |workspace, window, cx| {
                bongos_scratch::open_note(workspace, pane, id, window, cx)
            })?;
            let view = opened.await?;
            Ok(Box::new(view))
        }
    }
}

/// Puts the opened note where the scratch buffer's tab was, with the cursor where it was, then
/// drops the scratch buffer, which closes its tabs and frees its name.
fn replace_scratch(
    item: Box<dyn ItemHandle>,
    place: &Place,
    buffer: &Entity<Buffer>,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    put_in_place(&*item, place, window, cx);
    let scratch = ScratchBuffers::global(cx)
        .and_then(|registry| registry.read(cx).name_of(buffer).map(str::to_string));
    if let Some(scratch) = scratch {
        ScratchBuffers::kill(&scratch, cx);
    }
    echo(
        window,
        cx,
        &saved_message(name),
        MinibufferMessageKind::Message,
    );
}

/// Puts `item` (opened in `place`'s pane) at the place's tab index, with the cursor at its offset.
fn put_in_place(item: &dyn ItemHandle, place: &Place, window: &mut Window, cx: &mut App) {
    if let Some(index) = place.index {
        place.pane.update(cx, |pane, cx| {
            pane.add_item(item.boxed_clone(), true, true, Some(index), window, cx)
        });
    }
    if let Some(editor) = item.act_as::<Editor>(cx) {
        let cursor = place.cursor;
        editor.update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                selections.select_ranges([cursor..cursor])
            })
        });
    }
}

fn echo(window: &mut Window, cx: &mut App, text: &str, kind: MinibufferMessageKind) {
    MinibufferRouting::message(window, cx, text, kind);
}

/// What a save takes from its surroundings: a gate the background task waits on before it builds
/// the text, after a quick project was made (for a scratch note's copy or move: after the copy is
/// verified, before the note is removed; none outside tests), the project note writer, the quick
/// project create, and the disk operations of a copy or move.
struct Hooks {
    gate: Option<oneshot::Receiver<()>>,
    project_writer: ProjectWriter,
    create_project: ProjectCreator,
    note_ops: project_note_move::NoteOps,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            gate: None,
            project_writer: Arc::new(write::create_project_note),
            create_project: Rc::new(|title, workspace, window, cx| {
                bongos_work::create_quick(title, workspace, window, cx)
            }),
            note_ops: project_note_move::NoteOps::default(),
        }
    }
}

#[cfg(test)]
struct TestHooks(Hooks);

#[cfg(test)]
impl gpui::Global for TestHooks {}

/// The hooks for the next save: the ones a test set, once, else the defaults.
#[cfg(test)]
fn take_hooks(cx: &mut App) -> Hooks {
    if cx.has_global::<TestHooks>() {
        cx.remove_global::<TestHooks>().0
    } else {
        Hooks::default()
    }
}

#[cfg(not(test))]
fn take_hooks(_: &mut App) -> Hooks {
    Hooks::default()
}

#[cfg(test)]
mod save_flow_tests;
