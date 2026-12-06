//! `notes: list`: one row per note of the shown scopes, opening a note with RET and offering
//! the secondary actions of [`list_actions`] under M-o.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use bongos_emacs::prefix_arg;
use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_minibuffer::{Candidate, Outcome, Session, Source, Value};
use bongos_notes_model::rows::{self, PrefixChoice, ScopeListing};
use bongos_notes_model::{Entry, NoteKind, NoteLink, Row, scan};
use bongos_work_model::DocsHome;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::store::WorkTree;
use db::kvp::KeyValueStore;
use futures::channel::mpsc;
use gpui::{App, Entity, Global, TaskExt as _, Window};
use settings::Settings as _;
use workspace::{OpenOptions, Workspace};

use crate::NotesSettings;
use crate::actions::OFF_MESSAGE;
use crate::counts::human_only;
use crate::notion::notion_bridge;
use crate::scope::{Scope, Scopes, resolve};

/// The name the list's session is routed by.
pub const HOST: &str = "notes_list";

/// The key-value namespace of the notes UI state.
pub const KV_NAMESPACE: &str = "notes";

/// What the list says when there is nothing to list.
pub const NO_NOTES_MESSAGE: &str = "No notes.";

/// One scope's notes, ready to become rows.
#[derive(Clone, Debug)]
pub struct Listed {
    pub scope: Scope,
    pub scoped: ScopeListing,
}

/// A row of the list with the scope and note it stands for.
#[derive(Clone, Debug)]
pub struct ListRow {
    pub scope: Scope,
    pub entry: Entry,
    pub row: Row,
}

/// The scopes the prefix argument shows: none is the task and the project, `C-u` the task only,
/// `C-u C-u` (and any larger argument) the project only.
pub fn choice_for(prefix: Option<PrefixArg>) -> PrefixChoice {
    match prefix
        .filter(PrefixArg::has_value)
        .map(|prefix| prefix.value())
    {
        None => PrefixChoice::All,
        Some(value) if value >= 16 => PrefixChoice::ProjectOnly,
        Some(_) => PrefixChoice::TaskOnly,
    }
}

/// Scans the notes of the task and projects of `scopes`, the task first. With `has_focus` the
/// projects are shown as the project; without a focus each is shown by its title. `mark` sets
/// the locked flag of an entry.
pub fn scan_scopes(
    scopes: &Scopes,
    has_focus: bool,
    mark: impl Fn(&Scope, &Entry) -> bool,
) -> Vec<Listed> {
    let task = scopes.task.iter().map(|scope| (scope, rows::Scope::Task));
    let projects = scopes.projects.iter().map(|scope| {
        let kind = if has_focus {
            rows::Scope::Project
        } else {
            rows::Scope::OtherProject {
                title: scope.title.clone(),
            }
        };
        (scope, kind)
    });
    task.chain(projects)
        .map(|(scope, kind)| {
            let mut listing = scope.directory.parent().map(scan).unwrap_or_default();
            listing.mark_locked(|entry| mark(scope, entry));
            Listed {
                scope: scope.clone(),
                scoped: ScopeListing {
                    scope: kind,
                    archived: scope.archived,
                    listing,
                },
            }
        })
        .collect()
}

/// The rows of `listed` for `choice` and the words of `filter`: the task first, then the
/// project, then other projects, each newest first.
pub fn list_rows(
    listed: &[Listed],
    choice: PrefixChoice,
    filter: &str,
    now: SystemTime,
    offset_secs: i32,
) -> Vec<ListRow> {
    let mut found = Vec::new();
    for item in listed {
        let rows = rows::rows(
            std::slice::from_ref(&item.scoped),
            choice,
            filter,
            now,
            offset_secs,
        );
        for row in rows {
            let Some(entry) = item
                .scoped
                .listing
                .entries
                .iter()
                .find(|entry| entry.path == row.path)
            else {
                continue;
            };
            found.push(ListRow {
                scope: item.scope.clone(),
                entry: entry.clone(),
                row,
            });
        }
    }
    found
}

/// The index of the row of the note `last` names for its scope, `last` being asked per scope id
/// and answering a path relative to the notes directory.
pub fn preselect_index(rows: &[ListRow], last: impl Fn(&str) -> Option<String>) -> Option<usize> {
    let mut asked: Vec<(String, Option<String>)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let remembered = match asked.iter().find(|(id, _)| *id == row.scope.id) {
            Some((_, remembered)) => remembered.clone(),
            None => {
                let remembered = last(&row.scope.id);
                asked.push((row.scope.id.clone(), remembered.clone()));
                remembered
            }
        };
        if remembered.is_some_and(|path| relative_to_notes(&row.entry) == path) {
            return Some(index);
        }
    }
    None
}

fn relative_to_notes(entry: &Entry) -> String {
    entry
        .path
        .strip_prefix(&format!("{NOTES_DIR}/"))
        .unwrap_or(&entry.path)
        .to_string()
}

pub(crate) fn last_opened_key(scope_id: &str) -> String {
    format!("last_opened:{scope_id}")
}

/// The note last opened in the scope `scope_id`, as a path relative to the notes directory.
pub fn read_last_opened(store: &KeyValueStore, scope_id: &str) -> Option<String> {
    store
        .scoped(KV_NAMESPACE)
        .read(&last_opened_key(scope_id))
        .ok()
        .flatten()
}

/// Remembers `entry` as the note last opened in `scope`. This is UI state only.
pub async fn write_last_opened(
    store: &KeyValueStore,
    scope: &Scope,
    entry: &Entry,
) -> anyhow::Result<()> {
    store
        .scoped(KV_NAMESPACE)
        .write(last_opened_key(&scope.id), relative_to_notes(entry))
        .await
}

pub(crate) fn is_link(kind: &NoteKind) -> bool {
    matches!(
        kind,
        NoteKind::Link | NoteKind::NotionPage | NoteKind::NotionDatabase
    )
}

pub(crate) fn scope_dir(scope: &Scope) -> PathBuf {
    scope
        .directory
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| scope.directory.clone())
}

pub(crate) fn entry_path(scope: &Scope, entry: &Entry) -> PathBuf {
    scope_dir(scope).join(&entry.path)
}

/// The workspace of `window`: the active workspace of its multi-workspace root, or the window's
/// root when that is a workspace itself (as in some tests).
pub(crate) fn window_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    Workspace::for_window(window, cx).or_else(|| window.root::<Workspace>().flatten())
}

/// Whether `entry` of `scope` is human-only, by the artifacts of the scope's task in `tree`.
pub(crate) fn locked_in(tree: &WorkTree, scope: &Scope, entry: &Entry) -> bool {
    tree.task_by_dir(&scope_dir(scope)).is_some_and(|task| {
        human_only(task, std::slice::from_ref(&entry.path)).contains(&entry.path)
    })
}

/// Opens a note. A text note opens in an editor; a link note never opens a pane: its url goes to
/// the browser. The note is remembered as the last opened one of its scope.
pub fn open_entry(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    let store = KeyValueStore::global(cx);
    open_entry_recording(scope, entry, Some(store), window, cx);
}

pub(crate) fn open_entry_recording(
    scope: &Scope,
    entry: &Entry,
    store: Option<KeyValueStore>,
    window: &mut Window,
    cx: &mut App,
) {
    let path = entry_path(scope, entry);
    if is_link(&entry.kind) {
        let url = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| NoteLink::parse(&text).ok())
            .map(|link| link.url);
        match url {
            Some(url) if !crate::commands::is_openable_url(&url) => {
                bongos_minibuffer::message(window, cx, crate::commands::BAD_URL_MESSAGE);
                return;
            }
            Some(url) => {
                log::debug!("notes: opened link {url}");
                cx.open_url(&url);
            }
            None => {
                bongos_minibuffer::message(window, cx, "This link note cannot be read.");
                return;
            }
        }
    } else if let Some(workspace) = window_workspace(window, cx) {
        workspace.update(cx, |workspace, cx| {
            workspace
                .open_abs_path(path, OpenOptions::default(), window, cx)
                .detach_and_log_err(cx);
        });
    }
    if let Some(store) = store {
        let scope = scope.clone();
        let entry = entry.clone();
        db::write_and_log(cx, move || async move {
            write_last_opened(&store, &scope, &entry).await
        });
    }
}

/// A secondary (M-o) action of a list row.
#[derive(Clone)]
pub struct ListAction {
    /// The label in the M-o menu.
    pub name: &'static str,
    pub applies: fn(&Scope, &Entry, &App) -> bool,
    pub run: Arc<dyn Fn(&Scope, &Entry, &mut Window, &mut App)>,
}

#[derive(Default)]
struct ListActions(Vec<ListAction>);

impl Global for ListActions {}

/// Adds a secondary action, replacing one of the same name.
pub fn add_list_action(action: ListAction, cx: &mut App) {
    let actions = &mut cx.default_global::<ListActions>().0;
    actions.retain(|existing| existing.name != action.name);
    actions.push(action);
}

/// The secondary actions that apply to `entry` of `scope`.
pub fn list_actions(scope: &Scope, entry: &Entry, cx: &App) -> Vec<ListAction> {
    cx.try_global::<ListActions>()
        .map(|actions| {
            actions
                .0
                .iter()
                .filter(|action| (action.applies)(scope, entry, cx))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn list_action_names(cx: &App) -> Vec<&'static str> {
    cx.try_global::<ListActions>()
        .map(|actions| actions.0.iter().map(|action| action.name).collect())
        .unwrap_or_default()
}

type DocsHomeProbe = Arc<dyn Fn(&Scope, &App) -> bool>;

struct GlobalDocsHomeProbe(DocsHomeProbe);

impl Global for GlobalDocsHomeProbe {}

/// Replaces how a scope's project docs home is read, for hosts that know better than the work
/// store.
pub fn set_docs_home_probe(probe: DocsHomeProbe, cx: &mut App) {
    cx.set_global(GlobalDocsHomeProbe(probe));
}

/// Whether the project of `scope` keeps its documents in git.
pub fn docs_home_is_git(scope: &Scope, cx: &App) -> bool {
    if let Some(probe) = cx.try_global::<GlobalDocsHomeProbe>() {
        return (probe.0)(scope, cx);
    }
    let Some(tree) = bongos_work::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
    else {
        return false;
    };
    let dir = scope_dir(scope);
    tree.projects
        .iter()
        .find(|project| dir.starts_with(&project.task.dir))
        .and_then(|project| project.file.as_ref())
        .is_some_and(|file| matches!(file.docs_home, Some(DocsHome::Git { .. })))
}

fn bridge_usable(scope: &Scope, cx: &App) -> bool {
    notion_bridge(cx).is_some() && !docs_home_is_git(scope, cx)
}

fn pull_applies(scope: &Scope, entry: &Entry, cx: &App) -> bool {
    matches!(entry.kind, NoteKind::NotionPage | NoteKind::NotionDatabase)
        && bridge_usable(scope, cx)
}

fn push_applies(scope: &Scope, entry: &Entry, cx: &App) -> bool {
    matches!(entry.kind, NoteKind::NotionLocal { .. }) && bridge_usable(scope, cx)
}

/// Registers `notion: pull` and `notion: push`.
pub(crate) fn register_notion_actions(cx: &mut App) {
    add_list_action(
        ListAction {
            name: "notion: pull",
            applies: pull_applies,
            run: Arc::new(|scope, entry, window, cx| {
                if let Some(bridge) = notion_bridge(cx) {
                    bridge.pull(&scope_dir(scope), &entry_path(scope, entry), window, cx);
                }
            }),
        },
        cx,
    );
    add_list_action(
        ListAction {
            name: "notion: push",
            applies: push_applies,
            run: Arc::new(|scope, entry, window, cx| {
                if let Some(bridge) = notion_bridge(cx) {
                    bridge.push(&scope_dir(scope), &entry_path(scope, entry), window, cx);
                }
            }),
        },
        cx,
    );
}

/// The value of a candidate of the list.
struct ListTarget {
    scope: Scope,
    entry: Entry,
}

fn candidate(row: ListRow) -> Candidate {
    let mut secondary = row.row.secondary.clone();
    if row.row.default {
        secondary.push_str(" · default");
    }
    if row.row.locked {
        secondary.push_str(" · locked");
    }
    Candidate::new(
        row.row.primary,
        ListTarget {
            scope: row.scope,
            entry: row.entry,
        },
    )
    .secondary(secondary)
    .kind(row.row.kind)
}

fn local_offset_secs() -> i32 {
    use chrono::Offset as _;
    chrono::Local::now().offset().fix().local_minus_utc()
}

/// `notes: list`.
pub(crate) fn list(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) {
    if !NotesSettings::get_global(cx).enabled {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
        return;
    }
    let prefix = prefix_arg::take(window, cx);
    pick(
        workspace,
        window,
        cx,
        prefix,
        Rc::new(|scope, entry, window, cx| open_entry(scope, entry, window, cx)),
    );
}

/// What a command does with the note chosen in the list.
pub(crate) type Chosen = Rc<dyn Fn(&Scope, &Entry, &mut Window, &mut App)>;

/// Opens the list of notes for `prefix` and runs `chosen` on the note picked with RET.
pub(crate) fn pick(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
    prefix: Option<PrefixArg>,
    chosen: Chosen,
) {
    let choice = choice_for(prefix);
    let Some(tree) = bongos_work::ready(workspace, cx) else {
        return;
    };
    let focus = bongos_work::focused(&tree, cx);
    let wants_project = if choice == PrefixChoice::ProjectOnly {
        prefix
    } else {
        None
    };
    let scopes = resolve(&tree, focus.as_deref(), wants_project);
    if let Some(error) = scopes.error {
        bongos_minibuffer::message(window, cx, error);
        return;
    }
    let choice = if focus.is_some() {
        choice
    } else {
        PrefixChoice::All
    };
    let listed = Rc::new(scan_scopes(&scopes, focus.is_some(), |scope, entry| {
        locked_in(&tree, scope, entry)
    }));
    let now = SystemTime::now();
    let offset = local_offset_secs();
    let rows = list_rows(&listed, choice, "", now, offset);
    if rows.is_empty() {
        bongos_minibuffer::message(window, cx, NO_NOTES_MESSAGE);
        return;
    }
    let store = KeyValueStore::global(cx);
    let selection = preselect_index(&rows, |id| read_last_opened(&store, id));
    let mut session = Session::completing_read(HOST, "Note: ")
        .source(Source::Dynamic(Box::new(move |query, _, _| {
            let (mut sender, receiver) = mpsc::channel(1);
            let rows = list_rows(&listed, choice, &query, now, offset);
            sender
                .try_send(rows.into_iter().map(candidate).collect())
                .ok();
            receiver
        })))
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome {
                if let Some(target) = value.downcast_ref::<ListTarget>() {
                    chosen(&target.scope, &target.entry, window, cx);
                }
            }
        });
    if let Some(index) = selection {
        session = session.initial_selection(index);
    }
    for name in list_action_names(cx) {
        session = session.action(name, None, move |value: Value, window, cx| {
            let Some(target) = value.downcast_ref::<ListTarget>() else {
                return;
            };
            let action = list_actions(&target.scope, &target.entry, cx)
                .into_iter()
                .find(|action| action.name == name);
            match action {
                Some(action) => (action.run)(&target.scope, &target.entry, window, cx),
                None => bongos_minibuffer::message(
                    window,
                    cx,
                    format!("{name} does not apply to this note."),
                ),
            }
        });
    }
    bongos_minibuffer::open(workspace, session, window, cx);
}
