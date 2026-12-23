//! `notes: copy to other project` and `notes: move to other project`: the project note open in
//! the active editor is copied or moved to a project picked in the save modal's first session,
//! under a name asked by its name session (the note's own name is the hint).
//!
//! Once the name is answered, every editor of the note is made read-only and a note with unsaved
//! changes is saved first, so the copy or move has the text as shown. A copy is published new
//! only, read back and checked against the source's digest and given the source's modified time;
//! a move is a rename on one disk, and across disks a copy that is verified the same way before
//! the source is removed, so the note is in at least one place at every moment. A target project
//! without a notes folder gets one. A taken name is refused.
//!
//! On any failure nothing moves: the source and its tabs stay as they were, writable again, and
//! the echo area says why. After a move each tab of this window that showed the note shows it at
//! its new path, at the same index with the same cursor, and the last-opened record follows it.
//! A step that fails after the note itself moved (its sidecars, the source's default) is told as
//! a warning, and the tabs still follow. A tab left at the old path (in another window, or one
//! that could not be reopened) stays read-only, so a save cannot recreate the note there.
//!
//! A scratch note as the source is handled by `scratch_note_move`.

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use bongos_notes::{Scope, ScopeKind};
use bongos_notes_model::ops::{copy_note_as, create_named_note, move_note_as, taken_note_names};
use bongos_save_flow_model::{Destination, Flow, ProjectRef, Purpose, Setup};
use bongos_scratch_model::same_name;
use bongos_work::WorkStore;
use bongos_work::model::layout::{LINK_SUFFIX, NOTES_DIR};
use editor::Editor;
use gpui::{App, AppContext as _, AsyncWindowContext, Context, Entity, WeakEntity, Window};
use language::Buffer;
use workspace::{MinibufferMessageKind, Workspace};

use crate::{
    ALREADY_SAVING_MESSAGE, Chain, EditorLock, MoveSource, SaveGuard, ask_where, echo,
    lock_editors, project_entry, project_names, project_not_created_message, project_scopes,
    take_hooks,
};

pub mod notes {
    use gpui::actions;

    actions!(
        notes,
        [
            /// Copies the project note or scratch note of the active editor (or of the current
            /// row of `scratch: list`) to another project.
            CopyToOtherProject,
            /// Moves the project note or scratch note of the active editor (or of the current
            /// row of `scratch: list`) to another project; its tabs follow.
            MoveToOtherProject,
        ]
    );
}

/// What the echo area says when the active item shows no note.
pub const NO_NOTE_MESSAGE: &str = "No note here";

/// What the echo area says when the active editor shows a file that is not a project note.
pub const NOT_PROJECT_NOTE_MESSAGE: &str = "Not a project note or scratch note";

/// What the echo area says while a note is copied.
pub const COPYING_MESSAGE: &str = "Copying…";

/// What the echo area says while a note is moved.
pub const MOVING_MESSAGE: &str = "Moving…";

/// What the echo area says when the note's project is read-only, so the note cannot leave it.
pub fn read_only_message(project: &str) -> String {
    format!("Project {project} is read-only, so its notes cannot be moved")
}

/// What the echo area says after a copy.
pub fn copied_message(note: &str, project: &str, name: &str) -> String {
    format!("Copied {note} to {project} as {name}")
}

/// What the echo area says after a move.
pub fn moved_message(note: &str, project: &str, name: &str) -> String {
    format!("Moved {note} to {project} as {name}")
}

/// What the echo area says when the note was not copied or moved.
pub fn not_done_message(purpose: Purpose, reason: &str) -> String {
    match purpose {
        Purpose::Move => format!("Not moved: {reason}"),
        _ => format!("Not copied: {reason}"),
    }
}

/// What the echo area says when the quick project was made but the note did not reach it.
pub fn project_kept_message(purpose: Purpose, title: &str, reason: &str) -> String {
    let done = match purpose {
        Purpose::Move => "moved",
        _ => "copied",
    };
    format!("Created project {title}, but the note was not {done}: {reason}")
}

/// What the echo area says when the note moved but a tab of it could not follow; that tab stays
/// read-only at the old path.
pub fn not_reopened_message(name: &str, reason: &str) -> String {
    format!(
        "Moved the note to {name}, but a tab of it could not be reopened and stays read-only: \
         {reason}"
    )
}

/// What the echo area says when the note moved but a step after the move (its sidecar files or
/// the source project's default) failed.
pub fn moved_with_warning_message(note: &str, project: &str, name: &str, warning: &str) -> String {
    format!("Moved {note} to {project} as {name}, but: {warning}")
}

/// What is added to the echo after a move when tabs of the note outside this window could not
/// follow it: they stay read-only at the old path.
pub const OTHER_TABS_READ_ONLY: &str = "its tabs in other windows stay read-only at the old path";

/// A copy or move of a note: `(source project dir, path relative to its notes folder, target
/// project dir, name)` to the path written. The target project dir is the one holding `notes/`.
pub(crate) type NoteOp =
    Arc<dyn Fn(&Path, &str, &Path, &str) -> io::Result<PathBuf> + Send + Sync + 'static>;

/// A new project note `<dir>/notes/<name>.md` holding a text, with a modified time when given;
/// see [`create_named_note`].
pub(crate) type NoteCreate = Arc<
    dyn Fn(&Path, &str, &str, Option<SystemTime>) -> io::Result<PathBuf> + Send + Sync + 'static,
>;

/// Reads a written copy back, for its digest to be checked.
pub(crate) type ReadBack = Arc<dyn Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync + 'static>;

/// The disk operations of a copy and a move, through the notes store.
#[derive(Clone)]
pub(crate) struct NoteOps {
    /// Copies under a name without suffix; see [`copy_note_as`].
    pub(crate) copy: NoteOp,
    /// Moves under a file name with its suffix; see [`move_note_as`].
    pub(crate) moves: NoteOp,
    /// Writes the copy of a scratch note.
    pub(crate) create: NoteCreate,
    /// Reads the copy of a scratch note back.
    pub(crate) readback: ReadBack,
}

impl Default for NoteOps {
    fn default() -> Self {
        Self {
            copy: Arc::new(copy_note_as),
            moves: Arc::new(move_note_as),
            create: Arc::new(create_named_note),
            readback: Arc::new(|path| std::fs::read(path)),
        }
    }
}

/// The suffix of a note file: `.link.toml` for a link record, else `.md`.
fn suffix_of(rel: &str) -> &'static str {
    if rel.ends_with(LINK_SUFFIX) {
        LINK_SUFFIX
    } else {
        ".md"
    }
}

/// The name of the note at `rel`: its file name without the suffix.
fn name_of(rel: &str) -> String {
    let file_name = Path::new(rel)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    file_name
        .strip_suffix(suffix_of(rel))
        .unwrap_or(&file_name)
        .to_string()
}

/// Copies or moves the note `<src_dir>/notes/<rel>` to `<dst_dir>/notes/<name>` with its suffix,
/// through `ops`, and returns the new path. A name taken in the target (ignoring case) is refused
/// with `AlreadyExists` before anything is written. Runs on a background task.
pub(crate) fn transfer(
    ops: &NoteOps,
    purpose: Purpose,
    src_dir: &Path,
    rel: &str,
    dst_dir: &Path,
    name: &str,
) -> io::Result<PathBuf> {
    refuse_taken(dst_dir, name)?;
    match purpose {
        Purpose::Move => (ops.moves)(src_dir, rel, dst_dir, &format!("{name}{}", suffix_of(rel))),
        _ => (ops.copy)(src_dir, rel, dst_dir, name),
    }
}

/// Fails with `AlreadyExists` when a note of the project `<dst_dir>` takes `name` (ignoring case).
pub(crate) fn refuse_taken(dst_dir: &Path, name: &str) -> io::Result<()> {
    if taken_note_names(dst_dir)?
        .iter()
        .any(|taken| same_name(taken, name))
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("a note named {name} already exists"),
        ));
    }
    Ok(())
}

/// The note a copy or move starts from.
pub(crate) struct NoteSource {
    pub(crate) purpose: Purpose,
    /// The notes scope of the note's project.
    pub(crate) scope: Scope,
    /// The note's path relative to the project's notes folder.
    pub(crate) rel: String,
    pub(crate) path: PathBuf,
}

impl NoteSource {
    /// The project folder that holds `notes/`.
    fn dir(&self) -> &Path {
        self.scope
            .directory
            .parent()
            .unwrap_or(&self.scope.directory)
    }

    fn name(&self) -> String {
        name_of(&self.rel)
    }
}

/// The project note of the active editor: the editor, its buffer, the project's scope and the
/// note's path relative to the notes folder; else what to say.
fn find_source(
    workspace: &Workspace,
    cx: &App,
) -> Result<(Entity<Editor>, Entity<Buffer>, Scope, String, PathBuf), &'static str> {
    let item = workspace.active_item(cx).ok_or(NO_NOTE_MESSAGE)?;
    let editor = item.downcast::<Editor>().ok_or(NO_NOTE_MESSAGE)?;
    let buffer = editor
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .ok_or(NO_NOTE_MESSAGE)?;
    let project_path = item.project_path(cx).ok_or(NO_NOTE_MESSAGE)?;
    let path = workspace
        .project()
        .read(cx)
        .absolute_path(&project_path, cx)
        .ok_or(NO_NOTE_MESSAGE)?;
    let tree = WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .ok_or(NOT_PROJECT_NOTE_MESSAGE)?;
    bongos_notes::resolve(&tree, None, None)
        .projects
        .into_iter()
        .filter(|scope| path.starts_with(&scope.directory))
        .find_map(|scope| {
            let dir = scope.directory.parent()?.to_path_buf();
            let is_note = bongos_notes_model::scan(&dir)
                .entries
                .iter()
                .any(|entry| dir.join(&entry.path) == path);
            let rel = path
                .strip_prefix(&scope.directory)
                .ok()?
                .to_str()?
                .to_string();
            is_note.then_some((scope, rel))
        })
        .map(|(scope, rel)| (editor, buffer, scope, rel, path))
        .ok_or(NOT_PROJECT_NOTE_MESSAGE)
}

/// `notes: copy to other project` and `notes: move to other project` on `workspace`.
fn run(
    purpose: Purpose,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(found) = crate::scratch_note_move::find_source(workspace, cx) {
        return crate::scratch_note_move::run(purpose, found, workspace, window, cx);
    }
    let (editor, buffer, scope, rel, path) = match find_source(workspace, cx) {
        Ok(found) => found,
        Err(message) => {
            echo(window, cx, message, MinibufferMessageKind::Error);
            return;
        }
    };
    if purpose == Purpose::Move && !scope.writable {
        let message = read_only_message(&scope.title);
        echo(window, cx, &message, MinibufferMessageKind::Error);
        return;
    }
    if SaveGuard::in_progress(buffer.entity_id(), cx) {
        echo(
            window,
            cx,
            ALREADY_SAVING_MESSAGE,
            MinibufferMessageKind::Error,
        );
        return;
    }
    let source = Rc::new(NoteSource {
        purpose,
        scope,
        rel,
        path,
    });
    start(cx.entity().downgrade(), editor, buffer, source, window, cx);
}

/// Reads the projects and the names their notes take (in the background), then opens the first
/// session, for `source`.
pub(crate) fn start(
    workspace: WeakEntity<Workspace>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    source: Rc<NoteSource>,
    window: &mut Window,
    cx: &mut App,
) {
    let projects = project_scopes(cx);
    let (used_project_names, project_slugs) = project_names(cx);
    window
        .spawn(cx, async move |cx| {
            let scopes = projects.clone();
            let entries = cx
                .background_spawn(async move { scopes.iter().map(project_entry).collect() })
                .await;
            let setup = Setup {
                purpose: source.purpose,
                projects: entries,
                scratch_notes: Vec::new(),
                used_project_names,
                source_project: Some(ProjectRef {
                    id: source.scope.id.clone(),
                    name: source.scope.title.clone(),
                }),
                source_name: Some(source.name()),
                buffer_name: None,
            };
            let chain = Chain {
                flow: Flow::new(setup),
                workspace,
                editor,
                buffer,
                buffer_name: source.name(),
                reply: None,
                projects: Arc::new(projects),
                project_slugs: Arc::new(project_slugs),
                source: Some(MoveSource::Project(source)),
            };
            cx.update(|window, cx| ask_where(chain, window, cx)).ok();
        })
        .detach();
}

/// Where the note goes, once the name is answered.
pub(crate) enum TargetProject {
    Existing(Scope),
    /// A quick project titled so, made first.
    New(String),
}

/// The project and the name a copy or move answered with `destination`; `None` for a
/// destination that is not a project note. A project that is gone is told in the echo area.
pub(crate) fn target_of(
    chain: &Chain,
    purpose: Purpose,
    destination: Destination,
    window: &mut Window,
    cx: &mut App,
) -> Option<(TargetProject, String)> {
    match destination {
        Destination::ProjectNote { project, name } => {
            match chain.projects.iter().find(|scope| scope.id == project.id) {
                Some(scope) => Some((TargetProject::Existing(scope.clone()), name)),
                None => {
                    let reason = format!("project {} is gone", project.name);
                    let message = not_done_message(purpose, &reason);
                    echo(window, cx, &message, MinibufferMessageKind::Error);
                    None
                }
            }
        }
        Destination::NewProject { title, name } => Some((TargetProject::New(title), name)),
        Destination::ScratchNote { .. } | Destination::File => None,
    }
}

/// The scope of `target`, making the quick project first when one was asked, with the title of
/// the project made; else the message to show.
pub(crate) async fn make_target(
    workspace: &Entity<Workspace>,
    target: TargetProject,
    hooks: &crate::Hooks,
    cx: &mut AsyncWindowContext,
) -> Result<(Scope, Option<String>), String> {
    match target {
        TargetProject::Existing(scope) => Ok((scope, None)),
        TargetProject::New(title) => {
            let create = hooks.create_project.clone();
            let creating = workspace.update_in(cx, |workspace, window, cx| {
                create(title.clone(), workspace, window, cx)
            });
            let created = match creating {
                Ok(creating) => creating.await,
                Err(error) => Err(error),
            };
            match created {
                Ok(project) => {
                    let scope = Scope {
                        kind: ScopeKind::Project,
                        directory: project.notes_dir,
                        id: project.slug,
                        title: project.title.clone(),
                        writable: true,
                        archived: false,
                    };
                    Ok((scope, Some(project.title)))
                }
                Err(error) => Err(project_not_created_message(&title, &format!("{error:#}"))),
            }
        }
    }
}

/// The name the echo area gives a project: its title, else its id.
pub(crate) fn project_label(scope: &Scope) -> String {
    if scope.title.is_empty() {
        scope.id.clone()
    } else {
        scope.title.clone()
    }
}

/// The copy or move once the chain answered `destination`.
pub(crate) fn confirmed(
    chain: Chain,
    source: Rc<NoteSource>,
    destination: Destination,
    window: &mut Window,
    cx: &mut App,
) {
    let purpose = source.purpose;
    let Some((target, name)) = target_of(&chain, purpose, destination, window, cx) else {
        return;
    };
    let Some(workspace) = chain.workspace.upgrade() else {
        return;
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
    // Nothing typed from here on could reach the copy, so the note takes none until it is done.
    let locked = EditorLock::new(lock_editors(&buffer, &chain.editor, &workspace, cx), cx);
    let progress = match purpose {
        Purpose::Move => MOVING_MESSAGE,
        _ => COPYING_MESSAGE,
    };
    echo(window, cx, progress, MinibufferMessageKind::Message);
    let hooks = take_hooks(cx);
    window
        .spawn(cx, async move |cx| {
            let _guard = guard;
            let done = run_transfer(
                &workspace, &source, &buffer, target, &name, hooks, locked, cx,
            )
            .await;
            if let Err((locked, message)) = done {
                cx.update(|window, cx| {
                    locked.unlock(cx);
                    echo(window, cx, &message, MinibufferMessageKind::Error);
                })
                .ok();
            }
        })
        .detach();
}

/// Saves the source when it has unsaved changes, makes the quick project when one was asked,
/// copies or moves the note, then lets the tabs follow a move. A failure gives the lock back with
/// the message to show.
#[allow(clippy::too_many_arguments)]
async fn run_transfer(
    workspace: &Entity<Workspace>,
    source: &NoteSource,
    buffer: &Entity<Buffer>,
    target: TargetProject,
    name: &str,
    hooks: crate::Hooks,
    locked: EditorLock,
    cx: &mut AsyncWindowContext,
) -> Result<(), (EditorLock, String)> {
    let purpose = source.purpose;
    let fail = |reason: String| not_done_message(purpose, &reason);
    let saving = cx.update(|_, cx| {
        buffer.read(cx).is_dirty().then(|| {
            let project = workspace.read(cx).project().clone();
            project.update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        })
    });
    match saving {
        Ok(Some(saving)) => {
            if let Err(error) = saving.await {
                let reason = format!("{} could not be saved: {error:#}", source.name());
                return Err((locked, fail(reason)));
            }
        }
        Ok(None) => {}
        Err(error) => return Err((locked, fail(format!("{error:#}")))),
    }

    let (target, made_project) = match make_target(workspace, target, &hooks, cx).await {
        Ok(made) => made,
        Err(message) => return Err((locked, message)),
    };

    // The tabs are read while the note is still where they show it (and saved).
    let tabs = match purpose {
        Purpose::Move => cx
            .update(|_, cx| bongos_notes::clean_tabs_of(workspace, &source.path, cx))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let ops = hooks.note_ops.clone();
    let (src_dir, rel) = (source.dir().to_path_buf(), source.rel.clone());
    let dst_dir = target
        .directory
        .parent()
        .unwrap_or(&target.directory)
        .to_path_buf();
    let target_name = name.to_string();
    let expected = dst_dir
        .join(NOTES_DIR)
        .join(format!("{name}{}", suffix_of(&source.rel)));
    let written = cx
        .background_spawn(
            async move { transfer(&ops, purpose, &src_dir, &rel, &dst_dir, &target_name) },
        )
        .await;
    let mut warning = None;
    let new_path = match written {
        Ok(path) => path,
        // A step after the move itself failed (its sidecars or the source's default): the note is
        // at its new path, so its tabs and records follow it, and the error is told.
        Err(error)
            if purpose == Purpose::Move
                && source.path.symlink_metadata().is_err()
                && expected.exists() =>
        {
            warning = Some(error.to_string());
            expected
        }
        Err(error) => {
            let reason = error.to_string();
            let message = match &made_project {
                Some(title) => project_kept_message(purpose, title, &reason),
                None => fail(reason),
            };
            return Err((locked, message));
        }
    };

    let new_name = name_of(&new_path.to_string_lossy());
    let project_label = project_label(&target);
    if purpose != Purpose::Move {
        cx.update(|window, cx| {
            locked.unlock(cx);
            let message = copied_message(&source.name(), &project_label, &new_name);
            echo(window, cx, &message, MinibufferMessageKind::Message);
        })
        .ok();
        return Ok(());
    }

    // Editors of the note that no gathered tab holds (tabs in other windows) cannot follow it.
    let followed: Vec<_> = tabs.iter().map(|tab| tab.item_id()).collect();
    let stranded = locked
        .editors
        .iter()
        .any(|editor| !followed.contains(&editor.entity_id()));
    let reopening = cx.update(|window, cx| {
        let new_rel = new_path
            .strip_prefix(&target.directory)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_string)
            .unwrap_or_else(|| new_name.clone());
        bongos_notes::record_move(&source.scope, &source.rel, &target, &new_rel, cx);
        bongos_notes::rewrite_references(source.dir(), &source.path, &new_path, cx);
        bongos_notes::reopen_tabs(workspace, tabs, &new_path, window, cx)
    });
    let reopened = match reopening {
        Ok(reopening) => reopening.await,
        Err(error) => Err(error),
    };
    // The old tabs are closed; any left shows a path that is gone, so it stays read-only and a
    // save cannot make a second copy of the note there.
    locked.keep();
    cx.update(|window, cx| {
        let (mut message, mut kind) = match (reopened, warning) {
            (Err(error), _) => (
                not_reopened_message(&new_name, &format!("{error:#}")),
                MinibufferMessageKind::Error,
            ),
            (Ok(()), Some(warning)) => (
                moved_with_warning_message(&source.name(), &project_label, &new_name, &warning),
                MinibufferMessageKind::Error,
            ),
            (Ok(()), None) => (
                moved_message(&source.name(), &project_label, &new_name),
                MinibufferMessageKind::Message,
            ),
        };
        if stranded {
            message = format!("{message}; {OTHER_TABS_READ_ONLY}");
            kind = MinibufferMessageKind::Error;
        }
        echo(window, cx, &message, kind);
    })
    .ok();
    Ok(())
}

/// Registers the handlers of the two commands on `workspace`.
pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &notes::CopyToOtherProject, window, cx| {
        run(Purpose::Copy, workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &notes::MoveToOtherProject, window, cx| {
        run(Purpose::Move, workspace, window, cx)
    });
}
