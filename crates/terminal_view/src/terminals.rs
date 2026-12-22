//! The terminals of a workspace: the active terminal view, task spawning and the terminal toggle.
//! The terminal panel serves them while buffers are off. While buffers are enabled terminal
//! buffers serve them and a new workspace gets no terminal panel.

use std::{path::PathBuf, process::ExitStatus, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result, anyhow};
use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_buffers_model::BufferId;
use collections::{HashMap, HashSet};
use futures::{
    FutureExt as _,
    channel::oneshot,
    future::{Shared, join_all},
};
use gpui::{
    App, AsyncWindowContext, Context, Entity, EntityId, Global, Task, TaskExt as _, WeakEntity,
    Window,
};
use project::Project;
use task::{RevealStrategy, Shell, SpawnInTerminal, TaskId};
use terminal::Terminal;
use workspace::{Workspace, item::ItemHandle};

use crate::{
    TerminalView,
    buffer::{self, TerminalBuffer},
    terminal_panel::{self, TerminalPanel, prepare_task_for_spawn},
};

/// Sets the task spawner of every workspace, which follows the live `buffers.enabled` setting,
/// and makes any terminal view a center pane gets while buffers are enabled a terminal buffer.
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(
        |workspace: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            set_task_spawner(workspace);
            let entity = cx.entity();
            cx.subscribe_in(&entity, window, |workspace, entity, event, window, cx| {
                if let workspace::Event::ItemAdded { item } = event {
                    adopt_terminal_view(workspace, entity, item.as_ref(), window, cx);
                }
            })
            .detach();
        },
    )
    .detach();
}

/// Makes tasks of `workspace` spawn through [`spawn_task`], in the terminal panel or in a
/// terminal buffer as `buffers.enabled` says at each spawn.
pub(crate) fn set_task_spawner(workspace: &mut Workspace) {
    workspace.set_terminal_provider(WorkspaceTerminalProvider(workspace.weak_handle()));
}

/// The terminal panel of `workspace`, when it has one. A workspace made while buffers are
/// enabled has none until buffers are turned off and a task or the toggle needs it.
pub fn panel(workspace: &Workspace, cx: &App) -> Option<Entity<TerminalPanel>> {
    workspace.panel::<TerminalPanel>(cx)
}

/// The active terminal view: the terminal panel's active terminal while buffers are off, the
/// active center item when it is a terminal while they are enabled.
pub fn active_terminal_view(workspace: &Workspace, cx: &App) -> Option<Entity<TerminalView>> {
    if buffer::buffers_enabled(cx) {
        return workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<TerminalView>());
    }
    panel(workspace, cx)?
        .read(cx)
        .active_pane
        .read(cx)
        .active_item()?
        .downcast::<TerminalView>()
}

/// Every terminal view of `workspace`: those of the terminal panel while buffers are off, the
/// views of terminal buffers this workspace holds while they are enabled.
pub fn terminal_views(workspace: &Workspace, cx: &App) -> Vec<Entity<TerminalView>> {
    if buffer::buffers_enabled(cx) {
        let workspace_id = workspace.weak_handle().entity_id();
        return buffer::terminal_buffers(cx)
            .into_iter()
            .flat_map(|(id, _)| live::views_of(id, cx))
            .filter(|(_, view_workspace, _)| view_workspace.entity_id() == workspace_id)
            .filter_map(|(_, _, item)| item.downcast::<TerminalView>())
            .collect();
    }
    let Some(panel) = panel(workspace, cx) else {
        return Vec::new();
    };
    panel
        .read(cx)
        .panes()
        .into_iter()
        .flat_map(|pane| pane.read(cx).items())
        .filter_map(|item| item.downcast::<TerminalView>())
        .collect()
}

/// While buffers are off, loads the terminal panel and adds it to `workspace`. While they are
/// enabled the workspace gets no panel.
///
/// Callers that ask while a load of the same workspace is running wait for that load, so the
/// panel's saved terminals are restored once.
pub async fn load_panel(
    workspace: WeakEntity<Workspace>,
    mut cx: AsyncWindowContext,
) -> Result<()> {
    let load = cx.update(|window, cx| -> Result<Option<PanelLoad>> {
        if buffer::buffers_enabled(cx) {
            return Ok(None);
        }
        let entity = workspace.upgrade().context("the workspace is gone")?;
        if panel(entity.read(cx), cx).is_some() {
            return Ok(None);
        }
        let key = entity.entity_id();
        if let Some(load) = cx
            .try_global::<PanelLoads>()
            .and_then(|loads| loads.running.get(&key))
        {
            return Ok(Some(load.clone()));
        }
        let workspace = workspace.clone();
        let window_cx = window.to_async(cx);
        // Spawned on the app, not the window, so the entry goes even when the window closes.
        let load = cx
            .spawn(async move |cx| {
                let result = add_loaded_panel(workspace, window_cx)
                    .await
                    .map_err(Arc::new);
                cx.update(|cx| {
                    cx.default_global::<PanelLoads>().running.remove(&key);
                });
                result
            })
            .shared();
        let loads = cx.default_global::<PanelLoads>();
        loads.running.insert(key, load.clone());
        loads.started += 1;
        Ok(Some(load))
    })??;
    if let Some(load) = load {
        load.await.map_err(|error| anyhow!("{error:#}"))?;
    }
    Ok(())
}

type PanelLoad = Shared<Task<Result<(), Arc<anyhow::Error>>>>;

/// The terminal panel load running for each workspace.
#[derive(Default)]
struct PanelLoads {
    running: HashMap<EntityId, PanelLoad>,
    /// How many loads were started, for tests.
    started: usize,
}

impl Global for PanelLoads {}

async fn add_loaded_panel(
    workspace: WeakEntity<Workspace>,
    mut cx: AsyncWindowContext,
) -> Result<()> {
    let loaded = TerminalPanel::load(workspace.clone(), cx.clone()).await?;
    workspace.update_in(&mut cx, |workspace, window, cx| {
        if panel(workspace, cx).is_none() {
            workspace.add_panel(loaded, window, cx)
        }
    })?;
    Ok(())
}

/// Focuses the terminal panel, or leaves it, while buffers are off. While they are enabled,
/// shows the most recent terminal buffer of the project, opening a new one when there is none.
pub fn toggle_focus(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if buffer::buffers_enabled(cx) {
        show_or_open(workspace, window, cx);
    } else if panel(workspace, cx).is_some() {
        workspace.toggle_panel_focus::<TerminalPanel>(window, cx);
    } else {
        load_panel_and_focus(window, cx);
    }
}

/// Opens or closes the terminal panel while buffers are off. While they are enabled, does what
/// [`toggle_focus`] does.
pub fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if buffer::buffers_enabled(cx) {
        show_or_open(workspace, window, cx);
    } else if panel(workspace, cx).is_none() {
        load_panel_and_focus(window, cx);
    } else if !workspace.toggle_panel_focus::<TerminalPanel>(window, cx) {
        workspace.close_panel::<TerminalPanel>(window, cx);
    }
}

/// Loads the terminal panel of a workspace made while buffers were enabled, now that they are
/// off, and focuses it.
fn load_panel_and_focus(window: &mut Window, cx: &mut Context<Workspace>) {
    cx.spawn_in(window, async move |workspace, cx| {
        load_panel(workspace.clone(), cx.clone()).await?;
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.toggle_panel_focus::<TerminalPanel>(window, cx);
        })
    })
    .detach_and_log_err(cx);
}

fn show_or_open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let project = workspace.project().entity_id();
    let registry = LiveBuffers::global(cx);
    let recent = live::list(cx)
        .into_iter()
        .filter(|row| row.kind == "terminal")
        .find(|row| {
            registry
                .as_ref()
                .and_then(|registry| registry.read(cx).project(row.id))
                .is_some_and(|buffer_project| buffer_project.entity_id() == project)
        });
    match recent {
        Some(row) => {
            let workspace_entity = cx.entity();
            let pane = workspace.active_pane().clone();
            window.defer(cx, move |window, cx| {
                live::show(row.id, &workspace_entity, &pane, window, cx)
            });
        }
        None => buffer::open_terminal_buffer(workspace, false, window, cx),
    }
}

/// The terminal buffer holding `terminal`, when one does.
pub fn buffer_for_terminal(terminal: &Entity<Terminal>, cx: &App) -> Option<BufferId> {
    buffer::buffer_for_terminal(terminal, cx)
}

/// Registers `terminal`, shown outside the center panes (as a debug session's terminal is), as
/// a terminal buffer while buffers are enabled.
pub fn track_terminal(
    terminal: Entity<Terminal>,
    project: Option<WeakEntity<Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    if !buffer::buffers_enabled(cx) {
        return None;
    }
    buffer::buffer_for_terminal(&terminal, cx)
        .or_else(|| buffer::register_terminal_buffer(terminal, project, cx))
}

/// Spawns `task` in a terminal of `workspace`: in the terminal panel while buffers are off, in a
/// terminal buffer shown in the active pane while they are enabled.
///
/// A task whose terminal is reused (it does not ask for a new terminal, or does not allow
/// concurrent runs) runs again in the terminal buffer of its last run: the buffer keeps its id
/// and its views, and gets the new terminal.
pub fn spawn_task(
    workspace: &Entity<Workspace>,
    task: &SpawnInTerminal,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<WeakEntity<Terminal>>> {
    if !buffer::buffers_enabled(cx) {
        if let Some(panel) = panel(workspace.read(cx), cx) {
            return panel.update(cx, |panel, cx| panel.spawn_task(task, window, cx));
        }
        // A workspace made while buffers were enabled gets its panel when it first needs it.
        let workspace = workspace.downgrade();
        let task = task.clone();
        return window.spawn(cx, async move |cx| {
            load_panel(workspace.clone(), cx.clone()).await?;
            let panel = workspace
                .read_with(cx, |workspace, cx| panel(workspace, cx))?
                .context("the workspace has no terminal panel")?;
            panel
                .update_in(cx, |panel, window, cx| panel.spawn_task(&task, window, cx))?
                .await
        });
    }

    let task = match prepare_task(workspace.read(cx).project().read(cx), task, cx) {
        Ok(task) => task,
        Err(error) => return Task::ready(Err(error)),
    };
    if task.allow_concurrent_runs && task.use_new_terminal {
        return spawn_in_new_buffer(workspace, task, window, cx);
    }
    let mut buffers_for_task = buffers_for_task(workspace, &task.full_label, cx);
    let Some((id, existing)) = buffers_for_task.pop() else {
        return spawn_in_new_buffer(workspace, task, window, cx);
    };
    if task.allow_concurrent_runs {
        return replace_in_buffer(workspace, id, existing, task, window, cx);
    }

    let (tx, rx) = oneshot::channel();
    let key = (workspace.entity_id(), task.id.clone());
    let generation = {
        let deferred = cx.default_global::<DeferredTasks>();
        deferred.next_generation += 1;
        deferred.next_generation
    };
    let others: Vec<Entity<Terminal>> = buffers_for_task
        .iter()
        .map(|(_, buffer)| buffer.terminal())
        .collect();
    let workspace_entity = workspace.clone();
    let workspace = workspace.downgrade();
    let deferred_key = key.clone();
    let mut window_cx = window.to_async(cx);
    // Spawned on the app, not the window, so the spawn removes its entry even when its window
    // closed while it waited.
    let deferred = cx.spawn(async move |cx| {
        let waits = cx.update(|cx| {
            others
                .iter()
                .map(|terminal| terminal.read(cx).wait_for_completed_task(cx))
                .collect::<Vec<_>>()
        });
        join_all(waits).await;
        let spawned = window_cx.update(|window, cx| {
            let workspace = workspace.upgrade().context("the workspace is gone")?;
            // The user may have killed the buffer of the last run while this one waited.
            anyhow::Ok(if task.use_new_terminal || !buffer_is_live(id, cx) {
                spawn_in_new_buffer(&workspace, task, window, cx)
            } else {
                replace_in_buffer(&workspace, id, existing, task, window, cx)
            })
        });
        let result = match spawned {
            Ok(Ok(spawned)) => spawned.await,
            Ok(Err(error)) | Err(error) => Err(error),
        };
        tx.send(result).ok();
        cx.update(|cx| finish_deferred(&deferred_key, generation, cx));
    });
    let workspace_id = key.0;
    let deferred_tasks = cx.default_global::<DeferredTasks>();
    deferred_tasks.tasks.insert(key, (generation, deferred));
    if deferred_tasks.watched.insert(workspace_id) {
        cx.observe_release(&workspace_entity, move |_, cx| {
            forget_deferred(workspace_id, cx)
        })
        .detach();
    }
    cx.spawn(async move |_| rx.await?)
}

/// The spawns of tasks waiting for the earlier runs of the same task in the same workspace to
/// end. A new spawn of a task drops, and so cancels, the one it replaces; a spawn removes its own
/// entry when it is done, and a released workspace drops its entries.
#[derive(Default)]
struct DeferredTasks {
    next_generation: u64,
    tasks: HashMap<(EntityId, TaskId), (u64, Task<()>)>,
    /// The workspaces whose release drops their entries.
    watched: HashSet<EntityId>,
}

fn forget_deferred(workspace_id: EntityId, cx: &mut App) {
    if !cx.has_global::<DeferredTasks>() {
        return;
    }
    let deferred = cx.global_mut::<DeferredTasks>();
    deferred.watched.remove(&workspace_id);
    let dropped: Vec<_> = deferred
        .tasks
        .extract_if(|(owner, _), _| *owner == workspace_id)
        .collect();
    drop(dropped);
}

impl Global for DeferredTasks {}

/// Removes the entry of the deferred spawn `generation` under `key`, unless a newer spawn
/// replaced it. The spawn calls this as its last step, so its task detaches rather than drops.
fn finish_deferred(key: &(EntityId, TaskId), generation: u64, cx: &mut App) {
    let Some(deferred) = cx.try_global::<DeferredTasks>() else {
        return;
    };
    if deferred
        .tasks
        .get(key)
        .is_none_or(|(current, _)| *current != generation)
    {
        return;
    }
    if let Some((_, task)) = cx.global_mut::<DeferredTasks>().tasks.remove(key) {
        task.detach();
    }
}

/// Whether the registry still holds the buffer `id`.
fn buffer_is_live(id: BufferId, cx: &App) -> bool {
    LiveBuffers::global(cx).is_some_and(|registry| registry.read(cx).kind(id).is_some())
}

/// The terminal panel loads running and the number started.
#[cfg(test)]
pub(crate) fn panel_loads(cx: &App) -> (usize, usize) {
    cx.try_global::<PanelLoads>()
        .map_or((0, 0), |loads| (loads.running.len(), loads.started))
}

/// The workspaces whose release drops their waiting spawns.
#[cfg(test)]
pub(crate) fn deferred_watched_count(cx: &App) -> usize {
    cx.try_global::<DeferredTasks>()
        .map_or(0, |deferred| deferred.watched.len())
}

#[cfg(test)]
pub(crate) fn deferred_spawn_count(cx: &App) -> usize {
    cx.try_global::<DeferredTasks>()
        .map_or(0, |deferred| deferred.tasks.len())
}

/// Resolves the shell `task` runs in for `project` and builds its command.
pub(crate) fn prepare_task(
    project: &Project,
    task: &SpawnInTerminal,
    cx: &App,
) -> Result<SpawnInTerminal> {
    if project.is_via_collab() {
        return Err(anyhow!("cannot spawn tasks as a guest"));
    }
    let is_windows = project.path_style(cx).is_windows();
    let remote_shell = project
        .remote_client()
        .as_ref()
        .and_then(|remote_client| remote_client.read(cx).shell());
    let shell = if let Some(remote_shell) = remote_shell
        && task.shell == Shell::System
    {
        Shell::Program(remote_shell)
    } else {
        task.shell.clone()
    };
    Ok(prepare_task_for_spawn(task, &shell, is_windows))
}

/// The terminal buffers of `workspace`'s project whose terminal ran a task labeled `label`,
/// oldest first.
fn buffers_for_task(
    workspace: &Entity<Workspace>,
    label: &str,
    cx: &App,
) -> Vec<(BufferId, Rc<TerminalBuffer>)> {
    let project = workspace.read(cx).project().entity_id();
    let registry = LiveBuffers::global(cx);
    buffer::terminal_buffers(cx)
        .into_iter()
        .filter(|(id, _)| {
            registry
                .as_ref()
                .and_then(|registry| registry.read(cx).project(*id))
                .is_some_and(|buffer_project| buffer_project.entity_id() == project)
        })
        .filter(|(_, buffer)| {
            buffer
                .terminal()
                .read(cx)
                .task()
                .is_some_and(|task| task.spawned_task.full_label == label)
        })
        .collect()
}

fn spawn_in_new_buffer(
    workspace: &Entity<Workspace>,
    task: SpawnInTerminal,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<WeakEntity<Terminal>>> {
    if !terminal_panel::is_enabled_in_workspace(workspace.read(cx), cx) {
        return Task::ready(Err(anyhow!(
            "terminal not yet supported for remote projects"
        )));
    }
    let reveal = task.reveal;
    let project = workspace.read(cx).project().clone();
    let create = create_task_terminal(&project, task, cx);
    let workspace = workspace.downgrade();
    window.spawn(cx, async move |cx| {
        let terminal = create.await?;
        cx.update(|window, cx| {
            let workspace = workspace.upgrade().context("the workspace is gone")?;
            add_new_buffer(terminal, reveal, &project, &workspace, window, cx)
        })?
    })
}

/// Registers the task terminal `terminal` as a new terminal buffer, shown as `reveal` says.
fn add_new_buffer(
    terminal: Entity<Terminal>,
    reveal: RevealStrategy,
    project: &Entity<Project>,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<WeakEntity<Terminal>> {
    let id = match reveal {
        RevealStrategy::Never => {
            buffer::register_terminal_buffer(terminal.clone(), Some(project.downgrade()), cx)
        }
        RevealStrategy::Always | RevealStrategy::NoFocus => {
            let focused = window.focused(cx);
            let id = buffer::show_new_terminal_buffer(terminal.clone(), workspace, window, cx);
            if matches!(reveal, RevealStrategy::NoFocus)
                && let Some(focused) = focused
            {
                window.focus(&focused, cx);
            }
            id
        }
    };
    id.context("the buffer registry is not installed")?;
    Ok(terminal.downgrade())
}

/// Runs `task` again in the terminal buffer `id`: the buffer and every view of it get the new
/// terminal, and the old terminal's process, if it still runs, ends.
fn replace_in_buffer(
    workspace: &Entity<Workspace>,
    id: BufferId,
    existing: Rc<TerminalBuffer>,
    task: SpawnInTerminal,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<WeakEntity<Terminal>>> {
    let reveal = task.reveal;
    let project = workspace.read(cx).project().clone();
    let create = create_task_terminal(&project, task, cx);
    let workspace = workspace.downgrade();
    window.spawn(cx, async move |cx| {
        let terminal = create.await?;
        cx.update(|window, cx| {
            if !buffer_is_live(id, cx) {
                // The buffer was killed while its new terminal started.
                let workspace = workspace.upgrade().context("the workspace is gone")?;
                return add_new_buffer(terminal, reveal, &project, &workspace, window, cx);
            }
            let old = existing.replace_terminal(terminal.clone());
            let this_window = window.window_handle().window_id();
            for (view_window, _, item) in live::views_of(id, cx) {
                let Some(view) = item.downcast::<TerminalView>() else {
                    continue;
                };
                let terminal = terminal.clone();
                if view_window.window_id() == this_window {
                    view.update(cx, |view, cx| view.set_terminal(terminal, window, cx));
                } else {
                    view_window
                        .update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.set_terminal(terminal, window, cx))
                        })
                        .ok();
                }
            }
            if old != terminal {
                old.update(cx, |old, cx| old.shut_down(cx));
            }
            let workspace = workspace.upgrade().context("the workspace is gone")?;
            if !matches!(reveal, RevealStrategy::Never) {
                let focused = window.focused(cx);
                let pane = workspace.read(cx).active_pane().clone();
                live::show(id, &workspace, &pane, window, cx);
                if matches!(reveal, RevealStrategy::NoFocus)
                    && let Some(focused) = focused
                {
                    window.focus(&focused, cx);
                }
            }
            anyhow::Ok(terminal.downgrade())
        })?
    })
}

/// Makes a terminal view a center pane of `workspace` got the held view of a terminal buffer,
/// registering its terminal when no buffer holds it yet, while buffers are enabled. Terminals
/// opened in the center by any path (a split's clone, a task revealed in the center) so show in
/// the buffer list and ask before a kill.
fn adopt_terminal_view(
    workspace: &Workspace,
    entity: &Entity<Workspace>,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) {
    if !buffer::buffers_enabled(cx) || live::id_for_item(item, cx).is_some() {
        return;
    }
    let Some(view) = item.downcast::<TerminalView>() else {
        return;
    };
    let terminal = view.read(cx).terminal().clone();
    let Some(pane) = workspace
        .panes()
        .iter()
        .find(|pane| {
            pane.read(cx)
                .items()
                .any(|held| held.item_id() == item.item_id())
        })
        .cloned()
    else {
        return;
    };
    let id = match buffer::buffer_for_terminal(&terminal, cx) {
        Some(id) => id,
        None => {
            let project = Some(workspace.project().downgrade());
            let Some(id) = buffer::register_terminal_buffer(terminal, project, cx) else {
                return;
            };
            id
        }
    };
    live::adopt_view(id, entity, &pane, item.boxed_clone(), window, cx);
}

/// Spawns the terminal a task runs in.
pub(crate) fn create_task_terminal(
    project: &Entity<Project>,
    task: SpawnInTerminal,
    cx: &mut App,
) -> Task<Result<Entity<Terminal>>> {
    #[cfg(any(test, feature = "test-support"))]
    if cx.has_global::<DisplayOnlyTerminals>() {
        let terminal = display_only_terminal(cx);
        terminal.update(cx, |terminal, _| terminal.simulate_task(task));
        return Task::ready(Ok(terminal));
    }
    project.update(cx, |project, cx| project.create_terminal_task(task, cx))
}

/// Spawns a shell, on this machine when `local` is set, else where the project runs.
pub(crate) fn create_shell_terminal(
    project: &Entity<Project>,
    local: bool,
    working_directory: Option<PathBuf>,
    cx: &mut App,
) -> Task<Result<Entity<Terminal>>> {
    #[cfg(any(test, feature = "test-support"))]
    if cx.has_global::<DisplayOnlyTerminals>() {
        cx.global_mut::<DisplayOnlyTerminals>()
            .shell_directories
            .push(working_directory);
        let terminal = display_only_terminal(cx);
        terminal.update(cx, |terminal, _| terminal.simulate_running_process());
        return Task::ready(Ok(terminal));
    }
    project.update(cx, |project, cx| {
        if local {
            project.create_local_terminal(cx)
        } else {
            project.create_terminal_shell(working_directory, cx)
        }
    })
}

/// Marks that tasks and shells get display-only terminals that simulate their process, and keeps
/// the directories the shells were asked to start in.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct DisplayOnlyTerminals {
    shell_directories: Vec<Option<PathBuf>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Global for DisplayOnlyTerminals {}

/// Makes tasks and shells spawned through [`spawn_task`] and the terminal buffer commands run in
/// display-only terminals with a simulated process, so tests spawn no process. End a task with
/// [`Terminal::simulate_child_exit`].
#[cfg(any(test, feature = "test-support"))]
pub fn use_display_only_terminals(cx: &mut App) {
    cx.set_global(DisplayOnlyTerminals::default());
}

/// The working directory each display-only shell was asked to start in, oldest first.
#[cfg(any(test, feature = "test-support"))]
pub fn display_only_shell_directories(cx: &App) -> Vec<Option<PathBuf>> {
    cx.try_global::<DisplayOnlyTerminals>()
        .map(|terminals| terminals.shell_directories.clone())
        .unwrap_or_default()
}

#[cfg(any(test, feature = "test-support"))]
fn display_only_terminal(cx: &mut App) -> Entity<Terminal> {
    use gpui::AppContext as _;
    cx.new(|cx| {
        terminal::TerminalBuilder::new_display_only(
            Default::default(),
            terminal::terminal_settings::AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            util::paths::PathStyle::local(),
        )
        .subscribe(cx)
    })
}

/// The task spawner of a workspace: spawns through [`spawn_task`], so a task goes to a terminal
/// buffer or to the terminal panel as `buffers.enabled` says when it spawns.
struct WorkspaceTerminalProvider(WeakEntity<Workspace>);

impl workspace::TerminalProvider for WorkspaceTerminalProvider {
    fn spawn(
        &self,
        task: SpawnInTerminal,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Option<Result<ExitStatus>>> {
        let workspace = self.0.clone();
        window.spawn(cx, async move |cx| {
            let spawn = cx
                .update(|window, cx| {
                    let workspace = workspace.upgrade()?;
                    Some(spawn_task(&workspace, &task, window, cx))
                })
                .ok()??;
            match spawn.await {
                Ok(terminal) => {
                    let exit_status = terminal
                        .read_with(cx, |terminal, cx| terminal.wait_for_completed_task(cx))
                        .ok()?
                        .await?;
                    Some(Ok(exit_status))
                }
                Err(error) => Some(Err(error)),
            }
        })
    }
}
