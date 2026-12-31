//! Registries other features fill (D13) whose signatures name view types. The others (needs-you,
//! live modes, done holds, view-opened observers) are in `registry_engine` and re-exported here.
//!
//! [`RowChipsRegistry`] holds sources of extra chips for a task's row, shown after its Linear
//! identifier. [`ChatStartHooks`] holds hooks run when a chat is shown after it was started or
//! resumed. With nothing registered, neither changes anything.
//!
//! Adding or removing a chip source, and a source telling the registry its answer changed, notify
//! the store, which emits an event. None of these calls may be made from inside an update of the
//! store.
//!
//! A project repository that opens registers the built-in chips (pending marks, what is missing
//! on this machine, master warnings) through a hook in `registry_engine`, which
//! [`install_builtin_chips`] installs; [`register_project_repo`] installs it first.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{LoadedProject, StateEvent};
use bongos_registry::LocalRegistry;
use bongos_work_model::groups::GroupRecord;
use gpui::{App, Context, Global, SharedString, Task, Window};
use workspace::Workspace;

use crate::WorkStore;
use crate::detail::TaskSectionSources;
pub(crate) use crate::registry_engine::view_opened;
pub use crate::registry_engine::{
    ActiveRun, DoneHoldRefresher, DoneHoldSource, DoneHolds, LiveModes, LiveModesRegistry,
    LiveModesSource, NeedsYou, NeedsYouRegistry, NeedsYouSource, RunStart, observe_view_opened,
};

/// Something that adds chips to the row of a task, such as the state of its Linear ticket.
pub trait RowChipsSource: 'static {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString>;

    /// The badges of the row of `task_id`, drawn after the ones the view derives.
    fn badges(&self, _task_id: &str, _cx: &App) -> Vec<ui::Badge> {
        Vec::new()
    }
}

/// The sources of row chips, in the order they were added.
pub(crate) type RowChipsSources = LocalRegistry<dyn RowChipsSource>;

/// The hooks run when a chat is shown, in the order they were added.
pub(crate) type ChatStartHookList = LocalRegistry<dyn Fn(
    &ChatStarted,
    &mut Workspace,
    &mut Window,
    &mut Context<Workspace>,
)>;

/// The registries the Work views read, kept in one global: the row chip sources, the chat start
/// hooks and the task section sources.
#[derive(Default)]
pub(crate) struct WorkViewExtensions {
    pub(crate) row_chips: RowChipsSources,
    pub(crate) chat_start_hooks: ChatStartHookList,
    pub(crate) task_sections: TaskSectionSources,
}

impl Global for WorkViewExtensions {}

/// The sources of row chips. A namespace for the global registry.
pub struct RowChipsRegistry;

impl RowChipsRegistry {
    /// Adds the source `name`, replacing one of the same name, and notifies the store.
    pub fn add_source(name: &str, source: Rc<dyn RowChipsSource>, cx: &mut App) {
        let sources = &cx.default_global::<WorkViewExtensions>().row_chips;
        sources.remove(name);
        sources.insert(name, source);
        Self::changed(cx);
    }

    /// Removes the source `name` and notifies the store.
    pub fn remove_source(name: &str, cx: &mut App) {
        cx.default_global::<WorkViewExtensions>()
            .row_chips
            .remove(name);
        Self::changed(cx);
    }

    /// Tells the store that what a source reports changed.
    pub fn changed(cx: &mut App) {
        crate::registry_engine::row_chips_changed(cx);
    }

    fn sources(cx: &App) -> Rc<[Rc<dyn RowChipsSource>]> {
        cx.try_global::<WorkViewExtensions>()
            .map(|extensions| extensions.row_chips.snapshot())
            .unwrap_or_else(|| Rc::from(Vec::new()))
    }

    /// The chips of `task_id` across all sources, in the order the sources were added.
    pub fn chips(task_id: &str, cx: &App) -> Vec<SharedString> {
        Self::sources(cx)
            .iter()
            .flat_map(|source| source.chips(task_id, cx))
            .collect()
    }

    /// The badges of `task_id` across all sources, in the order the sources were added.
    pub fn badges(task_id: &str, cx: &App) -> Vec<ui::Badge> {
        Self::sources(cx)
            .iter()
            .flat_map(|source| source.badges(task_id, cx))
            .collect()
    }
}

/// The run records of the branch groups, by group id, as the rows show them. Whoever reads the
/// group store keeps them here; a group with no entry reads as [`GroupRecord::default`].
#[derive(Default)]
struct GroupRecordsGlobal(std::collections::BTreeMap<String, GroupRecord>);

impl Global for GroupRecordsGlobal {}

/// The run records of the branch groups. A namespace for the global.
pub struct GroupRecordCache;

impl GroupRecordCache {
    /// Replaces the records shown on rows. It does not redraw; the next rebuild reads them.
    pub fn set(records: std::collections::BTreeMap<String, GroupRecord>, cx: &mut App) {
        cx.set_global(GroupRecordsGlobal(records));
    }

    /// Replaces the record of one group, keeping the others. It does not redraw.
    pub fn put(group_id: &str, record: GroupRecord, cx: &mut App) {
        cx.default_global::<GroupRecordsGlobal>()
            .0
            .insert(group_id.to_string(), record);
    }

    /// The record of the group `group_id`; the default for a group with none.
    pub fn get(group_id: &str, cx: &App) -> GroupRecord {
        cx.try_global::<GroupRecordsGlobal>()
            .and_then(|records| records.0.get(group_id).cloned())
            .unwrap_or_default()
    }
}

/// A chat that was just shown in the workspace, as the chat hooks see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatStarted {
    pub task_id: String,
    /// The directory of the task or project the chat belongs to.
    pub scope_dir: PathBuf,
    /// Whether the chat was resumed rather than newly started.
    pub resumed: bool,
}

/// What runs when a chat is shown after it was started or resumed.
pub type ChatStartHook =
    Rc<dyn Fn(&ChatStarted, &mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// The hooks run when a chat is started or resumed and shown. Revealing a chat that already runs
/// does not run them. A namespace for the global registry.
pub struct ChatStartHooks;

impl ChatStartHooks {
    /// Adds the hook `name`, replacing one of the same name.
    pub fn add(name: &str, hook: ChatStartHook, cx: &mut App) {
        let hooks = &cx.default_global::<WorkViewExtensions>().chat_start_hooks;
        hooks.remove(name);
        hooks.insert(name, hook);
    }

    /// Removes the hook `name`.
    pub fn remove(name: &str, cx: &mut App) {
        cx.default_global::<WorkViewExtensions>()
            .chat_start_hooks
            .remove(name);
    }

    /// Runs every hook, in the order they were added.
    pub fn notify(
        started: &ChatStarted,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let hooks = cx
            .try_global::<WorkViewExtensions>()
            .map(|extensions| extensions.chat_start_hooks.snapshot())
            .unwrap_or_else(|| Rc::from(Vec::new()));
        for hook in hooks.iter() {
            hook(started, workspace, window, cx);
        }
    }
}

/// The name of the source of pending marks in the registry.
pub(crate) const PENDING_SOURCE: &str = "pending";

/// The chip of a task whose change waits to land or did not: its mark's label, `landing` or
/// `not landed`, the latter with why ("not landed: check tests failed: ..."). Drawn in the row
/// like every chip, so in the theme's colors.
pub(crate) fn pending_chip(task: &bongos_work_model::store::Task) -> Option<SharedString> {
    task.pending.as_ref().map(|mark| match &mark.reason {
        Some(reason) => SharedString::from(format!("{}: {reason}", mark.label)),
        None => SharedString::from(mark.label.clone()),
    })
}

/// Shows the pending marks the snapshot carries (`Task::pending`) as row chips.
struct PendingChips;

impl RowChipsSource for PendingChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        let Some(snapshot) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
        else {
            return Vec::new();
        };
        snapshot
            .task_by_id(task_id)
            .and_then(pending_chip)
            .into_iter()
            .collect()
    }
}

/// Registers the pending-mark chips; the refreshes of the store redraw them.
pub(crate) fn register_pending_chips(cx: &mut App) {
    RowChipsRegistry::add_source(PENDING_SOURCE, Rc::new(PendingChips), cx);
}

/// The name of the source of the marks of worktrees and run records missing on this machine.
pub(crate) const MISSING_SOURCE: &str = "missing on this machine";

/// Shows "worktree missing" and "interrupted, record not on this machine" on the rows of the
/// tasks of open project repositories whose state names a worktree or run record this machine
/// lacks (after a restore from another machine, say). Nothing is recreated.
struct MissingChips;

impl RowChipsSource for MissingChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        crate::project_repos::open_repos(cx)
            .iter()
            .flat_map(|loaded| loaded.marks_of(task_id))
            .map(SharedString::from)
            .collect()
    }
}

/// Registers the chips of missing worktrees and run records; the refreshes of the store
/// redraw them.
pub(crate) fn register_missing_chips(cx: &mut App) {
    RowChipsRegistry::add_source(MISSING_SOURCE, Rc::new(MissingChips), cx);
}

/// The name of the source of the master warnings of open project repositories.
pub(crate) const MASTER_SOURCE: &str = "master";

/// Shows the warning of a project repository whose master was changed outside landing (an
/// outside commit waiting for approval, a split master) on the row of its project.
struct MasterChips;

impl RowChipsSource for MasterChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        let Some(snapshot) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
        else {
            return Vec::new();
        };
        snapshot
            .projects
            .iter()
            .filter(|project| project.task.id() == Some(task_id))
            .filter_map(|project| crate::project_repos::master_warning_of(&project.task, cx))
            .map(SharedString::from)
            .collect()
    }
}

/// Registers the master warning chips; a change of a warning redraws them.
pub(crate) fn register_master_chips(cx: &mut App) {
    RowChipsRegistry::add_source(MASTER_SOURCE, Rc::new(MasterChips), cx);
}

/// Registers the pending, missing and master chips, in that order. What a project repository
/// opening runs, through the hook [`install_builtin_chips`] installs.
fn register_builtin_chips(cx: &mut App) {
    register_pending_chips(cx);
    register_missing_chips(cx);
    register_master_chips(cx);
}

/// Makes every project repository that opens register the built-in row chips. `init` runs it,
/// and so do [`register_project_repo`] and [`register_project_repo_following`].
pub(crate) fn install_builtin_chips(cx: &mut App) {
    crate::registry_engine::set_builtin_chips(register_builtin_chips, cx);
}

/// [`crate::project_repos::register_project_repo`] with the built-in row chips installed first,
/// so a repository registered without `init` (in a test, say) still shows them.
pub fn register_project_repo(loaded: Arc<LoadedProject>, cx: &mut App) -> Task<()> {
    install_builtin_chips(cx);
    crate::project_repos::register_project_repo(loaded, cx)
}

/// [`crate::project_repos::register_project_repo_following`] with the built-in row chips
/// installed first.
pub fn register_project_repo_following(
    loaded: Arc<LoadedProject>,
    changes: Option<futures::channel::mpsc::UnboundedReceiver<StateEvent>>,
    cx: &mut App,
) -> Task<()> {
    install_builtin_chips(cx);
    crate::project_repos::register_project_repo_following(loaded, changes, cx)
}
