//! `notes: new`, `notes: add link` and `notes: open default`. Notes are written as file
//! operations of the Work store's writer, so a note that was just created is already an
//! artifact of its task before any file watcher reports it. Nothing is ever written under a
//! repository: a note lives in the notes folder of a task or project.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_emacs::prefix_arg;
use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_minibuffer::{Candidate, Outcome, Session, SessionHandle, Source, Value};
use bongos_notes_model::{
    LinkKind, NoteLink, add_link, create_note, infer_kind, replace_url_title,
};
use bongos_work::model::PersonAtKeyboard;
use bongos_work::model::commands::Context as WorkContext;
use bongos_work::{WorkStore, WriteError};
use bongos_work_model::notes::default_note;
use bongos_work_model::store::WorkTree;
use futures::channel::mpsc;
use gpui::{App, Context, Entity, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::NotesSettings;
use crate::actions::OFF_MESSAGE;
use crate::notion::notion_bridge;
use crate::scope::{Scope, ScopeKind, resolve};

/// The name the note title prompts (a new note, a link) are routed by.
pub const TITLE_HOST: &str = "notes_title";

/// The name the link url prompt is routed by.
pub const URL_HOST: &str = "notes_url";

/// The name the picker of the scope a new note or link goes in is routed by.
pub const SCOPE_HOST: &str = "notes_scope";

/// The name the picker of the scope whose default note opens is routed by.
pub const DEFAULT_HOST: &str = "notes_default";

/// What a command says when the folder of the task it writes in is not on disk yet.
pub const NO_FOLDER_MESSAGE: &str =
    "This task's folder does not exist yet; try again once it has landed.";

/// What a command says when its task has a change waiting to land (a move between projects, say),
/// where a note written now could be left behind.
pub const PENDING_MESSAGE: &str = "This task has changes waiting to land; try again in a moment.";

/// What a command says when there is no task or project to work on.
pub const NO_SCOPE_MESSAGE: &str = "There is no task or project for notes.";

/// What is said instead of opening a link whose url is not http or https.
pub const BAD_URL_MESSAGE: &str = "Only http and https links can be opened";

/// Whether `url` is one a link note may open: only http and https, the same check the add link
/// prompt makes.
pub fn is_openable_url(url: &str) -> bool {
    infer_kind(url.trim()).is_some()
}

/// The status of the link title prompt while the title is being fetched.
pub const FETCHING_STATUS: &str = "Fetching title…";

/// The status of the link title prompt when the fetch failed.
pub const FETCH_FAILED_STATUS: &str = "Could not fetch the title";

/// What `notes: open default` says when a scope has no default note.
pub fn no_default_message(scope: &Scope) -> String {
    format!(
        "{} has no default note; C-c n n creates one.",
        scope_label(scope)
    )
}

fn scope_label(scope: &Scope) -> &str {
    if scope.title.is_empty() {
        &scope.id
    } else {
        &scope.title
    }
}

/// Where a command writes: a scope whose folder exists and whose task accepts writes.
#[derive(Clone, Debug)]
struct Target {
    scope: Scope,
    /// The scope's task or project directory, the parent of its notes folder.
    dir: PathBuf,
    /// The id of the task whose files the writer is asked to change.
    task_id: String,
}

fn current_tree(cx: &App) -> Option<Arc<WorkTree>> {
    WorkStore::global(cx)?.read(cx).snapshot()
}

fn scope_dir(scope: &Scope) -> &Path {
    scope.directory.parent().unwrap_or(&scope.directory)
}

/// The target for `scope`, or what to say about why it cannot be written to.
fn target_of(scope: &Scope, cx: &App) -> Result<Target, String> {
    let dir = scope_dir(scope).to_path_buf();
    let tree = current_tree(cx).ok_or_else(|| WriteError::Off.to_string())?;
    let task = tree
        .task_by_dir(&dir)
        .ok_or_else(|| NO_FOLDER_MESSAGE.to_string())?;
    if !dir.is_dir() {
        return Err(NO_FOLDER_MESSAGE.to_string());
    }
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    if task.pending.is_some() {
        return Err(PENDING_MESSAGE.to_string());
    }
    let task_id = task
        .id()
        .ok_or_else(|| "This task has no id.".to_string())?
        .to_string();
    Ok(Target {
        scope: scope.clone(),
        dir,
        task_id,
    })
}

/// The names of the files of `target`'s notes folder that the store already knows, which a new
/// note must not take.
fn taken_names(target: &Target, cx: &App) -> Vec<String> {
    let Some(tree) = current_tree(cx) else {
        return Vec::new();
    };
    let Some(task) = tree.task_by_dir(&target.dir) else {
        return Vec::new();
    };
    crate::move_commands::taken_names(task)
}

fn notes_enabled(window: &mut Window, cx: &mut App) -> bool {
    let enabled = NotesSettings::get_global(cx).enabled;
    if !enabled {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
    }
    enabled
}

fn open_session(session: Session, window: &mut Window, cx: &mut App) -> Option<SessionHandle> {
    let workspace = Workspace::for_window(window, cx)?;
    Some(workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx)
    }))
}

/// Opens `path` in the active pane, where any file opens by default.
fn open_file(path: PathBuf, window: &mut Window, cx: &mut App) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    crate::open::open_note(path, &workspace, window, cx);
}

type WithScope = Box<dyn FnOnce(Scope, &mut Window, &mut App)>;

/// Finds the scope `prefix` picks and passes it to `then`; with several, asks which, in the
/// picker routed by `host`. Says why when there is none.
fn with_scope(
    workspace: &mut Workspace,
    prefix: Option<PrefixArg>,
    host: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: WithScope,
) {
    let Some(tree) = bongos_work::ready(workspace, cx) else {
        return;
    };
    let focus = bongos_work::focused(&tree, cx);
    let scopes = resolve(&tree, focus.as_deref(), prefix);
    if let Some(error) = scopes.error {
        bongos_minibuffer::message(window, cx, error);
        return;
    }
    let mut chosen = scopes.chosen;
    match chosen.len() {
        0 => bongos_minibuffer::message(window, cx, NO_SCOPE_MESSAGE),
        1 => {
            // Deferred, because the continuation opens a session on the workspace, which this
            // action is still updating.
            if let Some(scope) = chosen.pop() {
                window.defer(cx, move |window, cx| then(scope, window, cx));
            }
        }
        _ => {
            let candidates = chosen
                .into_iter()
                .map(|scope| {
                    let secondary = if scope.archived {
                        "archived"
                    } else {
                        "project"
                    };
                    Candidate::new(scope_label(&scope).to_string(), scope).secondary(secondary)
                })
                .collect();
            let session = Session::completing_read(host, "Scope: ")
                .source(Source::Fixed(candidates))
                .on_confirm(move |outcome, window, cx| {
                    if let Outcome::Candidate(value) = outcome
                        && let Some(scope) = value.downcast_ref::<Scope>()
                    {
                        then(scope.clone(), window, cx);
                    }
                });
            bongos_minibuffer::open(workspace, session, window, cx);
        }
    }
}

fn keyboard_context(window: &Window, cx: &App) -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
}

/// Runs `op` on the files of `target`'s task on the store's writer, then `done` with its result.
fn write_files<T: Send + 'static>(
    target: &Target,
    op: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
    done: impl FnOnce(Result<T, WriteError>, &mut Window, &mut App) + 'static,
) {
    let Some(store) = WorkStore::global(cx) else {
        bongos_minibuffer::error(window, cx, WriteError::Off.to_string());
        return;
    };
    let context = keyboard_context(window, cx);
    let task_id = target.task_id.clone();
    let task = store.update(cx, |store, cx| {
        store.write_files(
            context,
            &task_id,
            move || op().map_err(|error| WriteError::Failed(error.to_string())),
            cx,
        )
    });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            cx.update(|window, cx| done(result, window, cx)).ok();
        })
        .detach();
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `notes: new`.
pub(crate) fn new(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !notes_enabled(window, cx) {
        return;
    }
    let prefix = prefix_arg::take(window, cx);
    new_with_prefix(workspace, prefix, window, cx);
}

pub(crate) fn new_with_prefix(
    workspace: &mut Workspace,
    prefix: Option<PrefixArg>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_scope(
        workspace,
        prefix,
        SCOPE_HOST,
        window,
        cx,
        Box::new(|scope, window, cx| {
            let owner = current_tree(cx).and_then(|tree| {
                tree.task_by_dir(scope_dir(&scope))
                    .and_then(|t| t.id().map(str::to_string))
            });
            match (owner, Workspace::for_window(window, cx)) {
                (Some(owner), Some(workspace)) => new_note_for(&owner, &workspace, window, cx),
                // No task to name: let the target check say why, as it always has.
                _ => match target_of(&scope, cx) {
                    Err(message) => bongos_minibuffer::message(window, cx, message),
                    Ok(_) => {}
                },
            }
        }),
    );
}

/// Starts a new note in the notes folder of the task `owner_task_id` (a project's top group
/// stands for its project): asks for the note's title in the minibuffer of `workspace`, then
/// creates the note and opens it. It is `notes: new` for a task named by id instead of the one at
/// the cursor, and the command runs it too.
///
/// A task with a change waiting to land echoes `PENDING_MESSAGE` and opens no prompt; a task
/// that is unknown, not on disk or not writable echoes why. `workspace` is updated, so call this
/// outside an update of that workspace (defer it with `Window::defer` when in one).
pub fn new_note_for(
    owner_task_id: &str,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let scope = current_tree(cx).and_then(|tree| {
        tree.task_by_id(owner_task_id)
            .map(|task| crate::scope::scope_of(task, &tree))
    });
    let Some(scope) = scope else {
        bongos_minibuffer::message(window, cx, NO_SCOPE_MESSAGE);
        return;
    };
    ask_note_title(scope, workspace, window, cx);
}

fn ask_note_title(scope: Scope, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let target = match target_of(&scope, cx) {
        Ok(target) => target,
        Err(message) => {
            bongos_minibuffer::message(window, cx, message);
            return;
        }
    };
    let session = Session::string(TITLE_HOST, "Note title: ")
        .inline()
        .accept(|title| !title.trim().is_empty(), "A note needs a title")
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Input(title) = outcome {
                create(target, title, window, cx);
            }
        });
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx)
    });
}

fn create(target: Target, title: String, window: &mut Window, cx: &mut App) {
    let taken = taken_names(&target, cx);
    let dir = target.dir.clone();
    let is_project = target.scope.kind == ScopeKind::Project;
    write_files(
        &target,
        move || {
            if !dir.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    NO_FOLDER_MESSAGE,
                ));
            }
            let path = create_note(&dir, &title, &taken, is_project)?;
            let is_default = default_note(&dir).is_some_and(|default| default == path);
            Ok((path, is_default))
        },
        window,
        cx,
        |result, window, cx| match result {
            Ok((path, is_default)) => {
                let name = file_name(&path);
                open_file(path, window, cx);
                let message = if is_default {
                    format!("Created {name} (default note)")
                } else {
                    format!("Created {name}")
                };
                bongos_minibuffer::message(window, cx, message);
            }
            Err(error) => bongos_minibuffer::error(window, cx, error.to_string()),
        },
    );
}

/// `notes: open default`.
pub(crate) fn open_default(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !notes_enabled(window, cx) {
        return;
    }
    let prefix = prefix_arg::take(window, cx);
    open_default_with_prefix(workspace, prefix, window, cx);
}

pub(crate) fn open_default_with_prefix(
    workspace: &mut Workspace,
    prefix: Option<PrefixArg>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_scope(
        workspace,
        prefix,
        DEFAULT_HOST,
        window,
        cx,
        Box::new(|scope, window, cx| match default_note(scope_dir(&scope)) {
            Some(path) => open_file(path, window, cx),
            None => bongos_minibuffer::message(window, cx, no_default_message(&scope)),
        }),
    );
}

/// What the link prompts share while the title may still be coming from the bridge.
struct LinkState {
    target: Target,
    url: String,
    /// The title prompt, once it is open.
    handle: Option<SessionHandle>,
    /// The fetch's result, until it has been used.
    fetched: Option<Result<String, String>>,
    /// Whether the user typed something in the title prompt.
    typed: bool,
    /// The text the fetch put in the title prompt.
    filled: Option<String>,
    /// Whether the title prompt was answered; the fetch may still be running.
    confirmed: bool,
    cancelled: bool,
    /// The record, once it is written.
    saved: Option<PathBuf>,
}

type SharedLink = Rc<RefCell<LinkState>>;

/// What a title candidate stands for: the text typed.
struct TitleChoice(String);

/// `notes: add link`.
pub(crate) fn add_link_command(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !notes_enabled(window, cx) {
        return;
    }
    let prefix = prefix_arg::take(window, cx);
    add_link_with_prefix(workspace, prefix, window, cx);
}

pub(crate) fn add_link_with_prefix(
    workspace: &mut Workspace,
    prefix: Option<PrefixArg>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_scope(
        workspace,
        prefix,
        SCOPE_HOST,
        window,
        cx,
        Box::new(|scope, window, cx| ask_link_url(scope, window, cx)),
    );
}

fn is_notion(url: &str) -> bool {
    matches!(infer_kind(url), Some(LinkKind::Page | LinkKind::Database))
}

fn ask_link_url(scope: Scope, window: &mut Window, cx: &mut App) {
    let target = match target_of(&scope, cx) {
        Ok(target) => target,
        Err(message) => {
            bongos_minibuffer::message(window, cx, message);
            return;
        }
    };
    let clipboard = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .map(|text| text.trim().to_string())
        .filter(|text| is_notion(text));
    let mut session = Session::string(URL_HOST, "Link URL: ")
        .inline()
        .accept(is_openable_url, "Only http and https links can be added")
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Input(url) = outcome {
                ask_link_title(target, url.trim().to_string(), window, cx);
            }
        });
    if let Some(clipboard) = clipboard {
        session = session.initial_input(clipboard).select_initial_input();
    }
    open_session(session, window, cx);
}

fn kind_label(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Page => "page",
        LinkKind::Database => "database",
        LinkKind::Link => "link",
    }
}

fn ask_link_title(target: Target, url: String, window: &mut Window, cx: &mut App) {
    let inferred = infer_kind(&url).unwrap_or(LinkKind::Link);
    let state: SharedLink = Rc::new(RefCell::new(LinkState {
        target,
        url: url.clone(),
        handle: None,
        fetched: None,
        typed: false,
        filled: None,
        confirmed: false,
        cancelled: false,
        saved: None,
    }));
    let fetching = start_fetch(&state, &url, inferred, window, cx);

    let shown_url = url.clone();
    let mut session = Session::completing_read(TITLE_HOST, "Link title: ")
        .inline()
        .free_input(true)
        .source(Source::Dynamic(Box::new(move |query, _, _| {
            let (mut sender, receiver) = mpsc::channel(1);
            let candidate = if query.trim().is_empty() {
                Candidate::new(shown_url.clone(), TitleChoice(String::new()))
                    .secondary("the url is the title for now")
                    .dimmed()
            } else {
                Candidate::new(query.clone(), TitleChoice(query))
            };
            sender.try_send(vec![candidate]).ok();
            receiver
        })));
    session = session.on_input({
        let state = state.clone();
        move |text, _, _, _| {
            let mut state = state.borrow_mut();
            let own = state.filled.as_deref() == Some(text);
            if !own && (!text.is_empty() || state.filled.is_some()) {
                state.typed = true;
            }
        }
    });
    session = session.on_confirm({
        let state = state.clone();
        move |outcome, window, cx| {
            let title = match outcome {
                Outcome::Candidate(value) => value
                    .downcast_ref::<TitleChoice>()
                    .map(|choice| choice.0.clone())
                    .unwrap_or_default(),
                Outcome::Input(text) => text,
            };
            save_link(&state, title, inferred, window, cx);
        }
    });
    session = session.on_cancel({
        let state = state.clone();
        move |_, _| state.borrow_mut().cancelled = true
    });
    for kind in [LinkKind::Page, LinkKind::Database, LinkKind::Link] {
        let label = if kind == inferred {
            format!("{} (inferred)", kind_label(kind))
        } else {
            kind_label(kind).to_string()
        };
        let state = state.clone();
        session = session.action(label, None, move |value: Value, window, cx| {
            let title = value
                .downcast_ref::<TitleChoice>()
                .map(|choice| choice.0.clone())
                .unwrap_or_default();
            save_link(&state, title, kind, window, cx);
        });
    }
    let Some(handle) = open_session(session, window, cx) else {
        return;
    };
    if fetching {
        handle.set_status(FETCHING_STATUS, cx);
    }
    state.borrow_mut().handle = Some(handle);
    settle(&state, window, cx);
}

/// Starts fetching the title of `url` when a bridge with a token is installed and the url is a
/// Notion one. Returns whether it started.
fn start_fetch(
    state: &SharedLink,
    url: &str,
    inferred: LinkKind,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(bridge) = notion_bridge(cx) else {
        return false;
    };
    if inferred == LinkKind::Link || !bridge.has_token(cx) {
        return false;
    }
    let task = bridge.fetch_title(url, cx);
    let state = state.clone();
    window
        .spawn(cx, async move |cx| {
            let result = task.await.map_err(|error| error.to_string());
            cx.update(|window, cx| {
                state.borrow_mut().fetched = Some(result);
                settle(&state, window, cx);
            })
            .ok();
        })
        .detach();
    true
}

/// Uses the fetched title when there is one and something can take it: the title prompt, while
/// the user has typed nothing, or the written record, while its title is still the url.
fn settle(state: &SharedLink, window: &mut Window, cx: &mut App) {
    let (result, saved, handle, target) = {
        let mut state = state.borrow_mut();
        if state.fetched.is_none() || state.cancelled {
            return;
        }
        let takes_it = state.saved.is_some() || (state.handle.is_some() && !state.confirmed);
        if !takes_it {
            return;
        }
        let result = state.fetched.take();
        (
            result,
            state.saved.clone(),
            state.handle.clone(),
            state.target.clone(),
        )
    };
    let Some(result) = result else {
        return;
    };
    if let Some(path) = saved {
        if let Ok(title) = result {
            write_files(
                &target,
                move || replace_url_title(&path, &title),
                window,
                cx,
                |result, _, _| {
                    if let Err(error) = result {
                        log::warn!("notes: could not set the fetched title: {error}");
                    }
                },
            );
        }
        return;
    }
    let Some(handle) = handle else {
        return;
    };
    handle.set_status("", cx);
    match result {
        Ok(title) => {
            let fill = {
                let mut state = state.borrow_mut();
                let fill = !state.typed;
                if fill {
                    state.filled = Some(title.clone());
                }
                fill
            };
            if fill {
                handle.set_input(&title, window, cx);
            }
        }
        Err(error) => {
            log::warn!("notes: could not fetch the title: {error}");
            handle.set_status(FETCH_FAILED_STATUS, cx);
        }
    }
}

fn save_link(state: &SharedLink, title: String, kind: LinkKind, window: &mut Window, cx: &mut App) {
    let (target, url) = {
        let mut state = state.borrow_mut();
        state.confirmed = true;
        (state.target.clone(), state.url.clone())
    };
    let title = title.trim();
    let pending = title.is_empty();
    let title = if pending {
        url.clone()
    } else {
        title.to_string()
    };
    let mut link = NoteLink {
        schema: 1,
        url,
        title,
        kind: Some(kind),
        added: Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        extra: Default::default(),
    };
    link.set_title_pending(pending);
    let taken = taken_names(&target, cx);
    let dir = target.dir.clone();
    let state = state.clone();
    write_files(
        &target,
        move || {
            if !dir.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    NO_FOLDER_MESSAGE,
                ));
            }
            add_link(&dir, &link, &taken)
        },
        window,
        cx,
        move |result, window, cx| match result {
            Ok(path) => {
                bongos_minibuffer::message(window, cx, format!("Added {}", file_name(&path)));
                state.borrow_mut().saved = Some(path);
                settle(&state, window, cx);
            }
            Err(error) => bongos_minibuffer::error(window, cx, error.to_string()),
        },
    );
}
