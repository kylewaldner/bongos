//! The handlers of the `task` and `todo` actions that name a task or todo (D17), and hiding those
//! actions from the command palette while `work.enabled` is false (D18).
//!
//! Every handler first checks that the store is on and loaded, and otherwise shows a toast and
//! opens nothing. A handler then chains pickers and prompts to learn which task and todo, and
//! queues the model command on the store's serial writer. A refusal, from the model or the
//! writer, reaches a toast with the reason as it is.

use std::any::TypeId;
use std::sync::Arc;

use bongos_project_repo::ProjectRepositorySettings;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::{
    self as model, Context as WorkContext, NewTask, NewTodo, Placement, TaskEdit,
};
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::graph::state_label;
use bongos_work_model::rules::{self, Place};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Kind, Status, Todo, TodoRole, TodoState};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Global, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::actions::{artifact, project, task, todo, work};
use crate::master_files;
use crate::modals::{self, Then};
use crate::registry::{DoneHolds, LiveModesRegistry};
use crate::repositories::default_kind;
use crate::task_at_point;
use crate::{RepositorySource, WorkSettings, WorkStore, WriteError};
use crate::{
    approval_key_commands, artifacts, authority_commands, backup_commands, convert_commands,
    detail, filters, focus, group_branch_commands, landing_commands, links, modes, open, panel,
    projects, rebase, repositories, restore_commands, structure, verify_commands,
    working_copy_commands, worktrees,
};

/// The activity a task made with `task: new` goes under: it names no parent, and the Work view
/// that would supply "the group at point" does not exist yet.
pub const DEFAULT_ACTIVITY: &str = "general";

/// The id of the toast every refusal uses, so a newer one replaces an older.
pub struct WorkToast;

/// Every action type this module registers.
pub fn action_types() -> Vec<TypeId> {
    let mut types = vec![
        TypeId::of::<task::New>(),
        TypeId::of::<task::NewChild>(),
        TypeId::of::<task::Advance>(),
        TypeId::of::<task::AdvanceOverride>(),
        TypeId::of::<task::Complete>(),
        TypeId::of::<task::Close>(),
        TypeId::of::<task::DropTask>(),
        TypeId::of::<task::Reopen>(),
        TypeId::of::<task::Edit>(),
        TypeId::of::<todo::Add>(),
        TypeId::of::<todo::Remove>(),
        TypeId::of::<todo::Skip>(),
        TypeId::of::<todo::Reopen>(),
        TypeId::of::<todo::Move>(),
        TypeId::of::<todo::SetWorkflow>(),
        TypeId::of::<todo::SetRole>(),
        TypeId::of::<todo::MarkNotADependency>(),
        TypeId::of::<todo::Start>(),
        TypeId::of::<task::NewOneOff>(),
        TypeId::of::<task::AddEdge>(),
        TypeId::of::<task::RemoveEdge>(),
        TypeId::of::<task::ShowBlockers>(),
        TypeId::of::<task::SetUnblockPoint>(),
        TypeId::of::<task::SetMergeShip>(),
        TypeId::of::<task::Retarget>(),
        TypeId::of::<task::ClearRebase>(),
        TypeId::of::<task::SetResult>(),
        TypeId::of::<task::ClearResult>(),
        TypeId::of::<task::Split>(),
        TypeId::of::<task::Move>(),
        TypeId::of::<task::MoveToProject>(),
        TypeId::of::<task::MakeOneOff>(),
        TypeId::of::<task::Start>(),
        TypeId::of::<task::Focus>(),
        TypeId::of::<task::Unfocus>(),
        TypeId::of::<task::OpenWorktree>(),
        TypeId::of::<task::OpenPr>(),
        TypeId::of::<task::CopyPath>(),
        TypeId::of::<project::New>(),
        TypeId::of::<project::SetUp>(),
        TypeId::of::<project::Archive>(),
        TypeId::of::<project::Unarchive>(),
        TypeId::of::<project::OpenFolder>(),
        TypeId::of::<project::Focus>(),
        TypeId::of::<project::Edit>(),
        TypeId::of::<project::OpenWorkingCopy>(),
        TypeId::of::<project::Abandon>(),
        TypeId::of::<project::OpenRepository>(),
        TypeId::of::<project::Land>(),
        TypeId::of::<project::Check>(),
        TypeId::of::<project::Approve>(),
        TypeId::of::<project::ShowChanges>(),
        TypeId::of::<project::ShowHistory>(),
        TypeId::of::<project::Revert>(),
        TypeId::of::<project::ResolveSplit>(),
        TypeId::of::<project::BackupStatus>(),
        TypeId::of::<project::BackupNow>(),
        TypeId::of::<project::AddExisting>(),
        TypeId::of::<project::Restore>(),
        TypeId::of::<project::RestoreFrom>(),
        TypeId::of::<project::Convert>(),
        TypeId::of::<project::ConvertAll>(),
        TypeId::of::<work::AddRepository>(),
        TypeId::of::<work::EditWorktreeRoot>(),
        TypeId::of::<task::SetDefaultVisibility>(),
        TypeId::of::<task::Think>(),
        TypeId::of::<task::Mode>(),
        TypeId::of::<artifact::Hide>(),
        TypeId::of::<artifact::Share>(),
        TypeId::of::<artifact::HideAll>(),
        TypeId::of::<artifact::ShareAll>(),
        TypeId::of::<artifact::Link>(),
        TypeId::of::<work::Show>(),
        TypeId::of::<work::Up>(),
        TypeId::of::<work::ToggleRow>(),
        TypeId::of::<work::FilterTodo>(),
        TypeId::of::<work::FilterKind>(),
        TypeId::of::<work::ShowStale>(),
        TypeId::of::<work::ShowClosed>(),
        TypeId::of::<work::Graph>(),
    ];
    #[cfg(debug_assertions)]
    {
        types.push(TypeId::of::<work::DumpSessionContext>());
        types.push(TypeId::of::<work::DumpView>());
        types.push(TypeId::of::<work::DumpRepositories>());
    }
    types
}

/// Hides the actions from the command palette while `work.enabled` is false and shows them
/// while it is true; the repository actions also stay hidden while
/// `project_repository.enabled` is false. Call after `command_palette_hooks::init`. Also installs
/// the hooks through which engine code reaches the views (`install_view_hooks`).
pub fn init_palette(cx: &mut App) {
    crate::install_view_hooks(cx);
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// The actions that only make sense while projects live in a repository.
pub fn repository_action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project::Edit>(),
        TypeId::of::<project::OpenWorkingCopy>(),
        TypeId::of::<project::Abandon>(),
        TypeId::of::<project::OpenRepository>(),
        TypeId::of::<project::Land>(),
        TypeId::of::<project::Check>(),
        TypeId::of::<project::Approve>(),
        TypeId::of::<project::ShowChanges>(),
        TypeId::of::<project::ShowHistory>(),
        TypeId::of::<project::Revert>(),
        TypeId::of::<project::ResolveSplit>(),
        TypeId::of::<project::BackupStatus>(),
        TypeId::of::<project::BackupNow>(),
        TypeId::of::<project::AddExisting>(),
        TypeId::of::<project::Restore>(),
        TypeId::of::<project::RestoreFrom>(),
        TypeId::of::<project::Convert>(),
        TypeId::of::<project::ConvertAll>(),
    ]
}

fn sync_palette(cx: &mut App) {
    let enabled = WorkSettings::get_global(cx).enabled;
    // Without the setting registered nothing gates the repository actions.
    let repositories =
        enabled && ProjectRepositorySettings::try_get(cx).is_none_or(|settings| settings.enabled);
    let types = action_types();
    let repository_types = repository_action_types();
    let mut key_types = approval_key_commands::action_types();
    key_types.extend(verify_commands::action_types());
    // The authority actions also wait for project authority to be on.
    let authority_types = authority_commands::action_types();
    let authority = repositories && authority_commands::authority_enabled(cx);
    // The group branch actions also wait for task group branches to be on.
    let group_types = group_branch_commands::action_types();
    let group_branches = enabled && group_branch_commands::branches_enabled(cx);
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if group_branches {
            filter.show_action_types(&group_types);
        } else {
            filter.hide_action_types(&group_types);
        }
        if authority {
            filter.show_action_types(&authority_types);
        } else {
            filter.hide_action_types(&authority_types);
        }
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
        // `project: remove` is handled by its own module; it follows the same setting.
        if enabled {
            filter.show_action_types(&[TypeId::of::<project::Remove>()]);
        } else {
            filter.hide_action_types(&[TypeId::of::<project::Remove>()]);
        }
        if !repositories {
            filter.hide_action_types(&repository_types);
        }
        if repositories {
            filter.show_action_types(&key_types);
        } else {
            filter.hide_action_types(&key_types);
        }
    });
}

/// Registers the handlers on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &task::New, window, cx| new_task(w, window, cx))
        .register_action(|w, _: &task::NewChild, window, cx| new_child(w, window, cx))
        .register_action(|w, _: &task::Advance, window, cx| advance(w, false, window, cx))
        .register_action(|w, _: &task::AdvanceOverride, window, cx| advance(w, true, window, cx))
        .register_action(|w, _: &task::Complete, window, cx| complete(w, window, cx))
        .register_action(|w, _: &task::Close, window, cx| complete(w, window, cx))
        .register_action(|w, _: &task::DropTask, window, cx| drop_task(w, window, cx))
        .register_action(|w, _: &task::Reopen, window, cx| reopen(w, window, cx))
        .register_action(|w, _: &task::Edit, window, cx| edit(w, window, cx))
        .register_action(|w, _: &todo::Add, window, cx| todo_add(w, window, cx))
        .register_action(|w, _: &todo::Remove, window, cx| todo_remove(w, window, cx))
        .register_action(|w, _: &todo::Skip, window, cx| todo_skip(w, window, cx))
        .register_action(|w, _: &todo::Reopen, window, cx| todo_reopen(w, window, cx))
        .register_action(|w, _: &todo::Move, window, cx| todo_move(w, window, cx))
        .register_action(|w, _: &todo::SetWorkflow, window, cx| todo_set_workflow(w, window, cx))
        .register_action(|w, _: &todo::SetRole, window, cx| todo_set_role(w, window, cx))
        .register_action(|w, _: &todo::MarkNotADependency, window, cx| {
            todo_mark_not_a_dependency(w, window, cx)
        })
        .register_action(|w, _: &todo::Start, window, cx| todo_start(w, window, cx));
    links::register(workspace);
    crate::wait_explain::register(workspace);
    structure::register(workspace);
    projects::register(workspace);
    repositories::register(workspace);
    worktrees::register(workspace);
    rebase::register(workspace);
    focus::register(workspace);
    working_copy_commands::register(workspace);
    landing_commands::register(workspace);
    approval_key_commands::register(workspace);
    verify_commands::register(workspace);
    backup_commands::register(workspace);
    authority_commands::register(workspace);
    group_branch_commands::register(workspace);
    restore_commands::register(workspace);
    convert_commands::register(workspace);
    master_files::register(workspace);
    open::register(workspace);
    artifacts::register(workspace);
    modes::register(workspace);
    panel::register(workspace);
    detail::register(workspace);
    filters::register(workspace);
}

pub fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastWorkToast(message.clone()));
    // The toast is also logged at debug, so a script that drives the window can read what it said
    // (with `RUST_LOG=info,bongos_work=debug`).
    log::debug!("work toast: {message}");
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WorkToast>(), message),
        cx,
    );
}

/// The text of the last toast these commands showed, for tests.
#[cfg(test)]
pub(crate) struct LastWorkToast(pub(crate) String);

#[cfg(test)]
impl Global for LastWorkToast {}

/// The tree, when the store is on and has loaded it; otherwise a toast says why.
pub fn ready(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Option<Arc<WorkTree>> {
    let state = WorkStore::global(cx).map(|store| {
        let store = store.read(cx);
        (store.is_enabled(), store.snapshot())
    });
    match state {
        Some((true, Some(tree))) => Some(tree),
        Some((true, None)) => {
            show_toast(
                workspace,
                "The Work tree is still loading; try again in a moment".to_string(),
                cx,
            );
            None
        }
        _ => {
            show_toast(workspace, WriteError::Off.to_string(), cx);
            None
        }
    }
}

/// The author of what the person at the keyboard of this window does.
pub(crate) fn keyboard_author(window: &Window, cx: &App) -> bongos_work_model::Author {
    keyboard_context(window, cx).author
}

/// The context of the person at the keyboard of `window`, holding the person's attestation for
/// one approval (`project: land` on the person's own change, `project: approve`).
pub(crate) fn keyboard_context(window: &Window, cx: &App) -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
}

/// Queues `command` on the store's writer. `None`, after a toast, when there is no store.
pub(crate) fn queue(
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
    command: impl Fn(&WorkTree, &WorkContext) -> model::Outcome + Send + 'static,
) -> Option<gpui::Task<Result<model::Change, WriteError>>> {
    let Some(store) = WorkStore::global(cx) else {
        show_toast(workspace, WriteError::Off.to_string(), cx);
        return None;
    };
    let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
    Some(store.update(cx, |store, cx| store.write(ctx, command, cx)))
}

/// Queues `command` on the store's writer and shows why it did not happen, if it did not.
pub(crate) fn submit(
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
    command: impl Fn(&WorkTree, &WorkContext) -> model::Outcome + Send + 'static,
) {
    let Some(write) = queue(workspace, window, cx, command) else {
        return;
    };
    cx.spawn(async move |workspace, cx| {
        if let Err(error) = write.await {
            workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, error.to_string(), cx)
                })
                .ok();
        }
    })
    .detach();
}

/// Shows why the todos of task `id` cannot change while a source reports a run on it, and says
/// whether it did. Nothing is written for a refused command.
fn refuse_active_run(id: &str, workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    let start = LiveModesRegistry::can_start_run(id, cx);
    let Some(chip) = start.chip.filter(|_| !start.allowed) else {
        return false;
    };
    show_toast(workspace, run_refusal(&chip), cx);
    true
}

/// What the refusal of a todo command says about the run `chip` describes.
pub(crate) fn run_refusal(chip: &str) -> String {
    format!("{chip}; cancel the run first (workflow: cancel)")
}

/// Asks which project, among those that pass `keep`, then calls `then` with its slug. With none,
/// a toast says `none`.
pub(crate) fn with_project(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    placeholder: &'static str,
    none: &'static str,
    keep: impl Fn(&bongos_work_model::store::Project) -> bool,
    then: Then<String>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let (slugs, labels): (Vec<String>, Vec<String>) = tree
        .projects
        .iter()
        .filter(|project| keep(project))
        .map(|project| {
            let title = project
                .file
                .as_ref()
                .map_or(project.slug.as_str(), |file| file.title.as_str());
            let archived = project.file.as_ref().is_some_and(|file| file.archived);
            let label = format!(
                "{title} ({}){}",
                project.slug,
                if archived { ", archived" } else { "" }
            );
            (project.slug.clone(), label)
        })
        .unzip();
    if slugs.is_empty() {
        show_toast(workspace, none.to_string(), cx);
        return;
    }
    modals::pick(
        workspace,
        placeholder,
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            then(slugs[index].clone(), workspace, window, cx)
        }),
        window,
        cx,
    );
}

/// One line per task in the tree that passes `keep`: its goal under its groups' goals, and its
/// state.
pub(crate) fn task_choices(
    tree: &WorkTree,
    keep: impl Fn(&Task, &WorkTree) -> bool,
) -> Vec<(String, String)> {
    tree.tasks()
        .into_iter()
        .filter(|task| keep(task, tree))
        .filter_map(|task| {
            let id = task.id()?.to_string();
            let mut path: Vec<String> = Place::locate(tree, &id)
                .map(|place| {
                    place
                        .ancestors
                        .iter()
                        .rev()
                        .map(|task| task.named_goal())
                        .collect()
                })
                .unwrap_or_default();
            path.push(task.named_goal());
            let label = format!(
                "{}  [{}]",
                path.join(" / "),
                state_label(derive::state(task, tree))
            );
            Some((id, label))
        })
        .collect()
}

/// Asks which task, among those that pass `keep`, then calls `then` with its id. With none, a
/// toast says `none`.
pub fn with_task(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    placeholder: &'static str,
    none: &'static str,
    keep: impl Fn(&Task, &WorkTree) -> bool,
    then: Then<String>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let (ids, labels): (Vec<String>, Vec<String>) = task_choices(&tree, keep).into_iter().unzip();
    if ids.is_empty() {
        show_toast(workspace, none.to_string(), cx);
        return;
    }
    modals::pick(
        workspace,
        placeholder,
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            then(ids[index].clone(), workspace, window, cx)
        }),
        window,
        cx,
    );
}

/// Asks which todo of the task `id`, among those that pass `keep`, then calls `then` with its
/// index in the list.
fn with_todo(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: &str,
    placeholder: &'static str,
    keep: impl Fn(usize, &bongos_work_model::Todo) -> bool,
    then: Then<usize>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(file) = tree.task_by_id(id).and_then(|task| task.file.as_ref()) else {
        show_toast(workspace, format!("no task has the id {id}"), cx);
        return;
    };
    let (indexes, labels): (Vec<usize>, Vec<String>) = file
        .todos
        .iter()
        .enumerate()
        .filter(|(index, todo)| keep(*index, todo))
        .map(|(index, todo)| (index, todo_label(index, todo)))
        .unzip();
    if indexes.is_empty() {
        show_toast(workspace, "That task has no such todo".to_string(), cx);
        return;
    }
    modals::pick(
        workspace,
        placeholder,
        labels,
        0,
        Box::new(move |choice, workspace, window, cx| then(indexes[choice], workspace, window, cx)),
        window,
        cx,
    );
}

fn todo_label(index: usize, todo: &bongos_work_model::Todo) -> String {
    let state = match todo.state {
        TodoState::Open if todo.started.is_some() => "started",
        TodoState::Open => "open",
        TodoState::Done => "done",
        TodoState::Skipped => "skipped",
        TodoState::Cancelled => "cancelled",
    };
    let role = todo.role.map_or(String::new(), |role| {
        format!(", {}", rules::role_name(role))
    });
    let workflow = todo
        .workflow
        .as_ref()
        .map_or(String::new(), |workflow| format!(", workflow {workflow}"));
    format!("{}. {} ({state}{role}{workflow})", index + 1, todo.name)
}

pub(crate) fn is_open_leaf(task: &Task, tree: &WorkTree) -> bool {
    task.file
        .as_ref()
        .is_some_and(|file| file.status == Status::Open)
        && derive::shape(task, tree) == Shape::Leaf
}

fn is_leaf_with(
    task: &Task,
    tree: &WorkTree,
    keep: impl Fn(&bongos_work_model::Todo) -> bool,
) -> bool {
    derive::shape(task, tree) == Shape::Leaf
        && task
            .file
            .as_ref()
            .is_some_and(|file| file.todos.iter().any(keep))
}

pub(crate) fn has_status(task: &Task, keep: impl Fn(Status) -> bool) -> bool {
    task.file.as_ref().is_some_and(|file| keep(file.status))
}

// Tasks.

type NewTaskTodos = Box<dyn Fn(&App) -> Option<Vec<Todo>>>;

struct GlobalNewTaskTodos(NewTaskTodos);

impl Global for GlobalNewTaskTodos {}

/// Installs a hook that supplies the todo list of every task made with `task: new`, `task: new
/// child` and `task: new one off`. A hook that returns `None`, or no hook, leaves the kind's
/// default todos. Replaces an earlier hook.
pub fn set_new_task_todos(hook: impl Fn(&App) -> Option<Vec<Todo>> + 'static, cx: &mut App) {
    cx.set_global(GlobalNewTaskTodos(Box::new(hook)));
}

/// The todos the installed hook gives a new task, if any.
pub(crate) fn new_task_todos(cx: &App) -> Option<Vec<Todo>> {
    cx.try_global::<GlobalNewTaskTodos>()
        .and_then(|hook| (hook.0)(cx))
}

/// The request for a new task with `goal` at `placement`. Its kind is the model's default,
/// except `pr-merge` in a repository without deployments (see
/// [`default_kind`](crate::repositories::default_kind)).
pub(crate) fn new_task_with_default_kind(placement: &Placement, goal: String, cx: &App) -> NewTask {
    let mut new = NewTask {
        goal,
        todos: new_task_todos(cx),
        ..NewTask::default()
    };
    if let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) {
        let repositories = RepositorySource::all(cx);
        new.kind = default_kind(&tree, placement, &new, &repositories);
    }
    new
}

/// Whether `project_repository.ask_work_kind` makes `task: new` and `task: edit` ask for the work
/// kind label.
fn asks_work_kind(cx: &App) -> bool {
    ProjectRepositorySettings::try_get(cx).is_some_and(|settings| settings.ask_work_kind)
}

/// Asks for the work kind label of a new task when the setting is on, then makes `new`; an empty
/// answer leaves the task without a label.
fn finish_new(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    new: NewTask,
    submit_new: impl Fn(&WorkTree, &WorkContext, NewTask) -> model::Outcome + Send + 'static,
) {
    if !asks_work_kind(cx) {
        submit(workspace, window, cx, move |tree, ctx| {
            submit_new(tree, ctx, new.clone())
        });
        return;
    }
    modals::ask(
        workspace,
        WORK_KIND_PROMPT,
        "",
        true,
        Box::new(move |label, workspace, window, cx| {
            let new = NewTask {
                work_kind: Some(label),
                ..new
            };
            submit(workspace, window, cx, move |tree, ctx| {
                submit_new(tree, ctx, new.clone())
            })
        }),
        window,
        cx,
    );
}

const WORK_KIND_PROMPT: &str = "Work kind, free text (empty for none)";

fn new_task(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ready(workspace, cx).is_none() {
        return;
    }
    modals::ask(
        workspace,
        "Goal of the new task, in one sentence",
        "",
        false,
        Box::new(|goal, workspace, window, cx| {
            let placement = Placement::OneOff {
                activity: DEFAULT_ACTIVITY.to_string(),
            };
            let new = new_task_with_default_kind(&placement, goal, cx);
            finish_new(workspace, window, cx, new, move |tree, ctx, new| {
                model::new_task(tree, ctx, placement.clone(), new)
            })
        }),
        window,
        cx,
    );
}

fn new_child(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "New task under which task?",
        "There is no open task to add a child to",
        |task, _| has_status(task, |status| status == Status::Open),
        Box::new(|parent, workspace, window, cx| {
            modals::ask(
                workspace,
                "Goal of the new task, in one sentence",
                "",
                false,
                Box::new(move |goal, workspace, window, cx| {
                    let new =
                        new_task_with_default_kind(&Placement::Under(parent.clone()), goal, cx);
                    finish_new(workspace, window, cx, new, move |tree, ctx, new| {
                        model::new_child(tree, ctx, &parent, new)
                    })
                }),
                window,
                cx,
            )
        }),
    );
}

fn advance(
    workspace: &mut Workspace,
    override_ship: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (placeholder, none) = if override_ship {
        (
            "Ship which task before the task it is stacked on is Done?",
            "No task is waiting on the task it is stacked on",
        )
    } else {
        (
            "Advance which task?",
            "There is no open task with an open todo",
        )
    };
    with_task(
        workspace,
        window,
        cx,
        placeholder,
        none,
        move |task, tree| {
            if !is_open_leaf(task, tree) || derive::current_todo(task).is_none() {
                return false;
            }
            !override_ship || ship_waits(task, tree)
        },
        Box::new(move |id, workspace, window, cx| {
            if refuse_active_run(&id, workspace, cx) {
                return;
            }
            if !DoneHolds::has_sources(cx) {
                submit(workspace, window, cx, move |tree, ctx| {
                    model::advance(tree, ctx, &id, override_ship)
                });
                return;
            }
            if !on_last_open_todo(&id, cx) {
                // The snapshot can lag writes still queued (an earlier press), so the writer
                // checks again on its own tree and refuses an advance that would now finish the
                // task without the hold sources having been asked.
                submit(workspace, window, cx, move |tree, ctx| {
                    advance_not_finishing(tree, ctx, &id, override_ship)
                });
                return;
            }
            advance_unless_held(workspace, window, cx, id, override_ship);
        }),
    );
}

/// The number of open todos of the task `id` in `tree`.
fn open_todos(tree: &WorkTree, id: &str) -> Option<usize> {
    let file = tree.task_by_id(id)?.file.as_ref()?;
    Some(
        file.todos
            .iter()
            .filter(|todo| todo.state == TodoState::Open)
            .count(),
    )
}

/// Whether the task `id` has exactly one open todo in the published snapshot, so advancing it
/// finishes the task.
fn on_last_open_todo(id: &str, cx: &App) -> bool {
    WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .is_some_and(|tree| open_todos(&tree, id) == Some(1))
}

/// [`model::advance`] for an advance whose press saw more than one open todo and so asked no
/// hold source: refused when the writer's tree shows that it would close the last open todo.
fn advance_not_finishing(
    tree: &WorkTree,
    ctx: &WorkContext,
    id: &str,
    override_ship: bool,
) -> model::Outcome {
    if open_todos(tree, id) == Some(1) {
        let slug = tree.task_by_id(id).map_or(id, |task| task.slug.as_str());
        return Err(format!(
            "{slug} changed while this advance waited to be written; run task: advance again"
        ));
    }
    model::advance(tree, ctx, id, override_ship)
}

/// Advances the last open todo of `id` unless a done hold source says the task would be held
/// once finished; then a toast gives the source's reason and nothing is written. The context
/// (with the attestation of the person at the keyboard) is taken before the wait, and nothing
/// is queued until every source has answered.
fn advance_unless_held(
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
    id: String,
    override_ship: bool,
) {
    let Some(store) = WorkStore::global(cx) else {
        show_toast(workspace, WriteError::Off.to_string(), cx);
        return;
    };
    let store = store.downgrade();
    let ctx = keyboard_context(window, cx);
    let hold = DoneHolds::would_hold(&id, cx);
    cx.spawn(async move |workspace, cx| {
        let refusal = match hold.await {
            Some(hold) => Some(hold),
            None => {
                // The hold may change between the sources answering and this write; the hold
                // the store derives after the write is the authority on whether the task is Done.
                let write = store.update(cx, |store, cx| {
                    store.write(
                        ctx,
                        move |tree, ctx| model::advance(tree, ctx, &id, override_ship),
                        cx,
                    )
                });
                match write {
                    Ok(write) => write.await.err().map(|error| error.to_string()),
                    Err(_) => Some(WriteError::Off.to_string()),
                }
            }
        };
        if let Some(refusal) = refusal {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, refusal, cx))
                .ok();
        }
    })
    .detach();
}

/// Whether the current todo of `task` is a ships todo that waits for the task it is stacked on.
fn ship_waits(task: &Task, tree: &WorkTree) -> bool {
    let (Some(id), Some(file)) = (task.id(), task.file.as_ref()) else {
        return false;
    };
    let Some(index) = file
        .todos
        .iter()
        .position(|todo| todo.state == TodoState::Open)
    else {
        return false;
    };
    Place::locate(tree, id)
        .is_ok_and(|place| rules::ship_waits_on(&place, tree, file, index).is_some())
}

/// `task: complete` and its alias `task: close`: marks the task done, unless a done hold source
/// says it would be held; then a toast gives the reason and nothing is written.
///
/// It acts on the open task at point when there is one, and asks which task otherwise.
fn complete(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let then: Then<String> = Box::new(|id, workspace, window, cx| {
        if !DoneHolds::has_sources(cx) {
            submit(workspace, window, cx, move |tree, ctx| {
                model::close(tree, ctx, &id)
            });
            return;
        }
        complete_unless_held(workspace, window, cx, id);
    });
    let open_at_point = task_at_point(workspace, window, cx).filter(|id| {
        WorkStore::global(cx)
            .and_then(|store| store.read(cx).snapshot())
            .and_then(|tree| {
                tree.task_by_id(id)
                    .map(|task| has_status(task, |status| status == Status::Open))
            })
            .unwrap_or(false)
    });
    if let Some(id) = open_at_point {
        then(id, workspace, window, cx);
        return;
    }
    with_task(
        workspace,
        window,
        cx,
        "Complete which task?",
        "There is no open task to complete",
        |task, _| has_status(task, |status| status == Status::Open),
        then,
    );
}

/// Closes `id` unless a done hold source says the task would be held; then a toast gives the
/// source's reason and nothing is written. The context is taken before the wait.
fn complete_unless_held(
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
    id: String,
) {
    let Some(store) = WorkStore::global(cx) else {
        show_toast(workspace, WriteError::Off.to_string(), cx);
        return;
    };
    let store = store.downgrade();
    let ctx = keyboard_context(window, cx);
    let hold = DoneHolds::would_hold(&id, cx);
    cx.spawn(async move |workspace, cx| {
        let refusal = match hold.await {
            Some(hold) => Some(hold),
            None => {
                let write = store.update(cx, |store, cx| {
                    store.write(ctx, move |tree, ctx| model::close(tree, ctx, &id), cx)
                });
                match write {
                    Ok(write) => write.await.err().map(|error| error.to_string()),
                    Err(_) => Some(WriteError::Off.to_string()),
                }
            }
        };
        if let Some(refusal) = refusal {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, refusal, cx))
                .ok();
        }
    })
    .detach();
}

fn drop_task(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Drop which task?",
        "There is no task to drop",
        |task, _| has_status(task, |status| status != Status::Cancelled),
        Box::new(|id, workspace, window, cx| {
            let Some(tree) = ready(workspace, cx) else {
                return;
            };
            let open: Vec<String> = tree
                .task_by_id(&id)
                .map(|task| {
                    rules::open_descendants(task, &tree)
                        .iter()
                        .map(|task| task.slug.clone())
                        .collect()
                })
                .unwrap_or_default();
            if open.is_empty() {
                submit(workspace, window, cx, move |tree, ctx| {
                    model::drop_task(tree, ctx, &id, false)
                });
                return;
            }
            let slug = tree
                .task_by_id(&id)
                .map_or_else(String::new, |task| task.slug.clone());
            modals::pick(
                workspace,
                format!("Dropping {slug} also cancels {} open tasks", open.len()),
                vec![
                    format!("Drop {slug} and cancel {}", open.join(", ")),
                    "Keep them".to_string(),
                ],
                1,
                Box::new(move |choice, workspace, window, cx| {
                    if choice == 0 {
                        submit(workspace, window, cx, move |tree, ctx| {
                            model::drop_task(tree, ctx, &id, true)
                        });
                    }
                }),
                window,
                cx,
            );
        }),
    );
}

fn reopen(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Reopen which task?",
        "There is no closed or cancelled task to reopen",
        |task, _| has_status(task, |status| status != Status::Open),
        Box::new(|id, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                model::reopen(tree, ctx, &id)
            })
        }),
    );
}

const KINDS: [Kind; 7] = [
    Kind::PrShip,
    Kind::PrMerge,
    Kind::Document,
    Kind::Spike,
    Kind::Babysit,
    Kind::Review,
    Kind::Other,
];

fn edit(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Edit which task?",
        "There is no task to edit",
        |_, _| true,
        Box::new(|id, workspace, window, cx| {
            let Some(tree) = ready(workspace, cx) else {
                return;
            };
            let Some(file) = tree.task_by_id(&id).and_then(|task| task.file.clone()) else {
                return;
            };
            // A goal that comes from Linear is not asked for: the edit goes straight to the kind.
            if rules::goal_locked(&file).is_some() {
                edit_kind(workspace, window, cx, id, file.kind, file.work_kind, None);
                return;
            }
            let current = file.kind;
            let work_kind = file.work_kind.clone();
            modals::ask(
                workspace,
                "Goal, in one sentence",
                &file.goal,
                false,
                Box::new(move |goal, workspace, window, cx| {
                    edit_kind(workspace, window, cx, id, current, work_kind, Some(goal))
                }),
                window,
                cx,
            )
        }),
    );
}

/// Asks for the kind of the task `id` (now `current`), then edits it with `goal` (`None` leaves
/// the goal alone).
fn edit_kind(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: String,
    current: Kind,
    work_kind: Option<String>,
    goal: Option<String>,
) {
    let labels = KINDS
        .iter()
        .map(|kind| {
            if *kind == current {
                format!("{} (current)", model::kind_name(*kind))
            } else {
                model::kind_name(*kind).to_string()
            }
        })
        .collect();
    let selected = KINDS.iter().position(|kind| *kind == current).unwrap_or(0);
    modals::pick(
        workspace,
        "Kind",
        labels,
        selected,
        Box::new(move |choice, workspace, window, cx| {
            let kind = KINDS[choice];
            if !asks_work_kind(cx) {
                submit_edit(workspace, window, cx, id, goal, kind, None);
                return;
            }
            modals::ask(
                workspace,
                WORK_KIND_PROMPT,
                work_kind.as_deref().unwrap_or(""),
                true,
                Box::new(move |label, workspace, window, cx| {
                    submit_edit(workspace, window, cx, id, goal, kind, Some(label))
                }),
                window,
                cx,
            )
        }),
        window,
        cx,
    )
}

/// Edits the task `id`; `work_kind` is `None` to leave the label alone, else the answer (an empty
/// one clears it).
fn submit_edit(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    id: String,
    goal: Option<String>,
    kind: Kind,
    work_kind: Option<String>,
) {
    submit(workspace, window, cx, move |tree, ctx| {
        model::edit(
            tree,
            ctx,
            &id,
            TaskEdit {
                goal: goal.clone(),
                kind: Some(kind),
                repository: None,
                work_kind: work_kind.clone().map(Some),
            },
        )
    })
}

// Todos.

fn todo_add(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Add a todo to which task?",
        "There is no leaf task to add a todo to",
        |task, tree| derive::shape(task, tree) == Shape::Leaf && task.file.is_some(),
        Box::new(|id, workspace, window, cx| {
            modals::ask(
                workspace,
                "Name of the new todo",
                "",
                false,
                Box::new(move |name, workspace, window, cx| {
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::todo_add(
                            tree,
                            ctx,
                            &id,
                            NewTodo {
                                name: name.clone(),
                                ..NewTodo::default()
                            },
                            None,
                        )
                    })
                }),
                window,
                cx,
            )
        }),
    );
}

/// Picks a task with a todo that passes `keep_todo`, then that todo, then calls `then`.
fn with_task_and_todo(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    (task_placeholder, todo_placeholder, none): (&'static str, &'static str, &'static str),
    keep_task: fn(&Task, &WorkTree) -> bool,
    keep_todo: fn(usize, &bongos_work_model::Todo) -> bool,
    then: impl FnOnce(String, usize, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    with_task(
        workspace,
        window,
        cx,
        task_placeholder,
        none,
        keep_task,
        Box::new(move |id, workspace, window, cx| {
            let task = id.clone();
            with_todo(
                workspace,
                window,
                cx,
                &task,
                todo_placeholder,
                keep_todo,
                Box::new(move |index, workspace, window, cx| {
                    then(id, index, workspace, window, cx)
                }),
            )
        }),
    );
}

fn todo_remove(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Remove a todo from which task?",
            "Remove which todo?",
            "There is no leaf task with a todo",
        ),
        |task, tree| is_leaf_with(task, tree, |_| true),
        |_, _| true,
        |id, index, workspace, window, cx| {
            if refuse_active_run(&id, workspace, cx) {
                return;
            }
            submit(workspace, window, cx, move |tree, ctx| {
                model::todo_remove(tree, ctx, &id, index)
            })
        },
    );
}

fn todo_skip(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Skip a todo of which task?",
            "Skip which todo?",
            "There is no open leaf task with an open todo",
        ),
        |task, tree| is_open_leaf(task, tree) && is_leaf_with(task, tree, is_open),
        |_, todo| is_open(todo),
        |id, index, workspace, window, cx| {
            if refuse_active_run(&id, workspace, cx) {
                return;
            }
            submit(workspace, window, cx, move |tree, ctx| {
                model::todo_skip(tree, ctx, &id, Some(index))
            })
        },
    );
}

fn is_open(todo: &bongos_work_model::Todo) -> bool {
    todo.state == TodoState::Open
}

fn todo_reopen(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Reopen a todo of which task?",
            "Reopen which todo?",
            "No leaf task has a todo that is done or skipped",
        ),
        |task, tree| is_leaf_with(task, tree, |todo| !is_open(todo)),
        |_, todo| !is_open(todo),
        |id, index, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                model::todo_reopen(tree, ctx, &id, index)
            })
        },
    );
}

fn todo_move(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Move a todo of which task?",
            "Move which todo?",
            "There is no leaf task with a todo",
        ),
        |task, tree| is_leaf_with(task, tree, |_| true),
        |_, _| true,
        |id, from, workspace, window, cx| {
            with_todo(
                workspace,
                window,
                cx,
                &id.clone(),
                "Move it to the place of which todo?",
                |_, _| true,
                Box::new(move |to, workspace, window, cx| {
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::todo_move(tree, ctx, &id, from, to)
                    })
                }),
            )
        },
    );
}

fn todo_set_workflow(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Set the workflow of a todo of which task?",
            "Set the workflow of which todo?",
            "There is no leaf task with a todo",
        ),
        |task, tree| is_leaf_with(task, tree, |_| true),
        |_, _| true,
        |id, index, workspace, window, cx| {
            let current = ready(workspace, cx)
                .and_then(|tree| {
                    tree.task_by_id(&id)?
                        .file
                        .as_ref()?
                        .todos
                        .get(index)?
                        .workflow
                        .clone()
                })
                .unwrap_or_default();
            modals::ask(
                workspace,
                "Workflow name; leave empty to make the todo manual",
                &current,
                true,
                Box::new(move |workflow, workspace, window, cx| {
                    let workflow = (!workflow.is_empty()).then_some(workflow);
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::todo_set_workflow(tree, ctx, &id, index, workflow.clone())
                    })
                }),
                window,
                cx,
            )
        },
    );
}

fn todo_set_role(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    const ROLES: [Option<TodoRole>; 3] =
        [Some(TodoRole::ProducesBranch), Some(TodoRole::Ships), None];
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Set the role of a todo of which task?",
            "Set the role of which todo?",
            "There is no leaf task with a todo",
        ),
        |task, tree| is_leaf_with(task, tree, |_| true),
        |_, _| true,
        |id, index, workspace, window, cx| {
            let labels = ROLES
                .iter()
                .map(|role| role.map_or("none", rules::role_name).to_string())
                .collect();
            modals::pick(
                workspace,
                "Role",
                labels,
                0,
                Box::new(move |choice, workspace, window, cx| {
                    let role = ROLES[choice];
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::todo_set_role(tree, ctx, &id, index, role)
                    })
                }),
                window,
                cx,
            )
        },
    );
}

fn todo_mark_not_a_dependency(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Mark a todo of which task?",
            "Mark which todo as not a dependency?",
            "There is no leaf task with a todo",
        ),
        |task, tree| is_leaf_with(task, tree, |_| true),
        |_, _| true,
        |id, index, workspace, window, cx| {
            let targets = ready(workspace, cx)
                .map(|tree| model::todo_mentions(&tree, &id, index))
                .unwrap_or_default();
            if targets.is_empty() {
                submit(workspace, window, cx, move |_, _| {
                    Err("that todo mentions no other task".to_string())
                });
                return;
            }
            let labels = targets.iter().map(|(_, path)| path.clone()).collect();
            modals::pick(
                workspace,
                "Not a dependency on",
                labels,
                0,
                Box::new(move |choice, workspace, window, cx| {
                    let target = targets[choice].0.clone();
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::todo_mark_not_a_dependency(tree, ctx, &id, index, &target)
                    })
                }),
                window,
                cx,
            )
        },
    );
}

fn todo_start(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task_and_todo(
        workspace,
        window,
        cx,
        (
            "Start a todo of which task?",
            "Start which todo?",
            "There is no open leaf task with a todo that has not started",
        ),
        |task, tree| {
            is_open_leaf(task, tree)
                && is_leaf_with(task, tree, |todo| is_open(todo) && todo.started.is_none())
        },
        |_, todo| is_open(todo) && todo.started.is_none(),
        |id, index, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                model::todo_start(tree, ctx, &id, Some(index))
            })
        },
    );
}
