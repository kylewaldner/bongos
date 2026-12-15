//! The terminals of a workspace: the active terminal view, task spawning and the terminal toggle.
//! The terminal panel serves them while buffers are off. While buffers are enabled terminal
//! buffers serve them and a new workspace gets no terminal panel.

use std::{path::PathBuf, process::ExitStatus, rc::Rc};

use anyhow::{Context as _, Result, anyhow};
use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_buffers_model::BufferId;
use collections::HashMap;
use futures::{channel::oneshot, future::join_all};
use gpui::{App, AsyncWindowContext, Context, Entity, Global, Task, WeakEntity, Window};
use project::Project;
use task::{RevealStrategy, Shell, SpawnInTerminal, TaskId};
use terminal::Terminal;
use workspace::{Workspace, item::ItemHandle};

use crate::{
    TerminalView,
    buffer::{self, TerminalBuffer},
    terminal_panel::{self, TerminalPanel, prepare_task_for_spawn},
};

/// Sets the buffer-backed task spawner on every workspace made while buffers are enabled, and
/// makes any terminal view a center pane of such a workspace gets a terminal buffer.
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(
        |workspace: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            if buffer::buffers_enabled(cx) {
                workspace.set_terminal_provider(BufferTerminalProvider(workspace.weak_handle()));
            }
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

/// The terminal panel of `workspace`, when it has one. A workspace made while buffers are
/// enabled has none.
pub fn panel(workspace: &Workspace, cx: &App) -> Option<Entity<TerminalPanel>> {
    workspace.panel::<TerminalPanel>(cx)
}

/// Whether the terminals of `workspace` offer the inline assistant.
pub fn assistant_enabled(workspace: &Workspace, cx: &App) -> bool {
    panel(workspace, cx).is_some_and(|panel| panel.read(cx).assistant_enabled())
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
pub async fn load_panel(
    workspace: WeakEntity<Workspace>,
    mut cx: AsyncWindowContext,
) -> Result<()> {
    if cx.update(|_, cx| buffer::buffers_enabled(cx))? {
        return Ok(());
    }
    let panel = TerminalPanel::load(workspace.clone(), cx.clone()).await?;
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.add_panel(panel, window, cx)
    })?;
    Ok(())
}

/// Focuses the terminal panel, or leaves it, while buffers are off. While they are enabled,
/// shows the most recent terminal buffer of the project, opening a new one when there is none.
pub fn toggle_focus(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if buffer::buffers_enabled(cx) {
        show_or_open(workspace, window, cx);
    } else {
        workspace.toggle_panel_focus::<TerminalPanel>(window, cx);
    }
}

/// Opens or closes the terminal panel while buffers are off. While they are enabled, does what
/// [`toggle_focus`] does.
pub fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if buffer::buffers_enabled(cx) {
        show_or_open(workspace, window, cx);
    } else if !workspace.toggle_panel_focus::<TerminalPanel>(window, cx) {
        workspace.close_panel::<TerminalPanel>(window, cx);
    }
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
        let Some(panel) = panel(workspace.read(cx), cx) else {
            return Task::ready(Err(anyhow!("the workspace has no terminal panel")));
        };
        return panel.update(cx, |panel, cx| panel.spawn_task(task, window, cx));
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
    let task_id = task.id.clone();
    let others: Vec<Entity<Terminal>> = buffers_for_task
        .iter()
        .map(|(_, buffer)| buffer.terminal())
        .collect();
    let workspace = workspace.downgrade();
    let deferred = window.spawn(cx, async move |cx| {
        let waits = cx.update(|_, cx| {
            others
                .iter()
                .map(|terminal| terminal.read(cx).wait_for_completed_task(cx))
                .collect::<Vec<_>>()
        });
        if let Ok(waits) = waits {
            join_all(waits).await;
        }
        let spawned = cx.update(|window, cx| {
            let workspace = workspace.upgrade().context("the workspace is gone")?;
            anyhow::Ok(if task.use_new_terminal {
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
    });
    cx.default_global::<DeferredTasks>()
        .0
        .insert(task_id, deferred);
    cx.spawn(async move |_| rx.await?)
}

/// The spawns of tasks waiting for the earlier runs of the same task to end. A new spawn of a
/// task drops, and so cancels, the one it replaces.
#[derive(Default)]
struct DeferredTasks(HashMap<TaskId, Task<()>>);

impl Global for DeferredTasks {}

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
            let id = match reveal {
                RevealStrategy::Never => buffer::register_terminal_buffer(
                    terminal.clone(),
                    Some(project.downgrade()),
                    cx,
                ),
                RevealStrategy::Always | RevealStrategy::NoFocus => {
                    let focused = window.focused(cx);
                    let id =
                        buffer::show_new_terminal_buffer(terminal.clone(), &workspace, window, cx);
                    if matches!(reveal, RevealStrategy::NoFocus)
                        && let Some(focused) = focused
                    {
                        window.focus(&focused, cx);
                    }
                    id
                }
            };
            id.context("the buffer registry is not installed")?;
            anyhow::Ok(terminal.downgrade())
        })?
    })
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

/// Marks that tasks and shells get display-only terminals that simulate their process.
#[cfg(any(test, feature = "test-support"))]
struct DisplayOnlyTerminals;

#[cfg(any(test, feature = "test-support"))]
impl Global for DisplayOnlyTerminals {}

/// Makes tasks and shells spawned through [`spawn_task`] and the terminal buffer commands run in
/// display-only terminals with a simulated process, so tests spawn no process. End a task with
/// [`Terminal::simulate_child_exit`].
#[cfg(any(test, feature = "test-support"))]
pub fn use_display_only_terminals(cx: &mut App) {
    cx.set_global(DisplayOnlyTerminals);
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

/// Spawns tasks in terminal buffers: the workspace's task spawner while buffers are enabled.
struct BufferTerminalProvider(WeakEntity<Workspace>);

impl workspace::TerminalProvider for BufferTerminalProvider {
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
