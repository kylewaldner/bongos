//! Terminal buffers: a terminal is an entry of the live buffer registry, which owns its
//! [`Terminal`] model. Views are [`TerminalView`]s made over that model, so output, bells, title
//! changes and the process exit arrive while no view exists and show in a view made later.
//! Killing the buffer ends its process, even while a view outside the registry's reach still
//! holds the model.

use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::{
    live::{self, BufferKind, LiveBuffers},
    modes::{Mode, ModeKind, ModeRegistry},
};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Task, WeakEntity, Window};
use project::Project;
use terminal::Terminal;
use util::ResultExt as _;
use workspace::{Toast, Workspace, item::ItemHandle};

use crate::{TerminalView, default_working_directory, terminal_panel};

/// The major mode of every terminal buffer, and the `major_mode` value of a terminal view's key
/// context while buffers are enabled.
pub const TERMINAL_MODE: &str = "terminal-mode";

/// Why a kill asks first while the terminal's process runs.
pub const RUNNING_PROCESS_REASON: &str = "Terminal has a running process";

/// The model of a terminal buffer: the terminal, shared by every view that shows it.
pub struct TerminalBuffer {
    terminal: Entity<Terminal>,
    project: Option<WeakEntity<Project>>,
}

impl TerminalBuffer {
    /// A terminal buffer over `terminal`. Views made in a workspace of another project still use
    /// `project` when it is alive.
    pub fn new(terminal: Entity<Terminal>, project: Option<WeakEntity<Project>>) -> Self {
        Self { terminal, project }
    }

    /// The terminal the buffer holds.
    pub fn terminal(&self) -> &Entity<Terminal> {
        &self.terminal
    }

    /// Whether the terminal rang a bell nobody attended to yet, read from the model.
    pub fn has_bell(&self, cx: &App) -> bool {
        self.terminal.read(cx).has_bell()
    }

    /// Whether the terminal's process ended.
    pub fn has_exited(&self, cx: &App) -> bool {
        self.terminal.read(cx).has_exited()
    }
}

impl BufferKind for TerminalBuffer {
    fn kind_name(&self) -> &'static str {
        "terminal"
    }

    fn name(&self, cx: &App) -> SharedString {
        self.terminal.read(cx).title(true).into()
    }

    fn major_mode(&self, _cx: &App) -> ModeName {
        ModeName::new(TERMINAL_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let (database_id, workspace_project) = {
            let workspace = workspace.read(cx);
            (workspace.database_id(), workspace.project().downgrade())
        };
        let project = self
            .project
            .clone()
            .filter(|project| project.upgrade().is_some())
            .unwrap_or(workspace_project);
        let terminal = self.terminal.clone();
        let workspace = workspace.downgrade();
        let view =
            cx.new(|cx| TerminalView::new(terminal, workspace, database_id, project, window, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, cx: &App) -> KillCheck {
        if self.has_live_process(cx) {
            KillCheck::Live(RUNNING_PROCESS_REASON.to_string())
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        // A view the kill does not close (one dragged into the terminal dock) still holds the
        // terminal, so dropping it would not end the process: end it here, and ask any such
        // view to close. A view that stays shows the terminal exited.
        self.terminal.update(cx, |terminal, cx| {
            terminal.shut_down(cx);
            cx.emit(terminal::Event::CloseTerminal);
        });
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, cx: &App) -> bool {
        self.terminal.read(cx).has_running_process()
    }

    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        Some(RestoreRecord::Terminal {
            cwd: self
                .terminal
                .read(cx)
                .working_directory()
                .map(|cwd| cwd.to_string_lossy().into_owned()),
        })
    }
}

/// Registers `terminal-mode` in the mode registry, once.
pub fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let name = ModeName::new(TERMINAL_MODE);
    if !registry.contains(&name) {
        registry
            .register(Mode::new(
                name,
                ModeKind::Major,
                "A shell or program running in a terminal",
            ))
            .log_err();
    }
}

/// Whether the open terminal commands open terminal buffers: `buffers.enabled` is on and the
/// live buffer registry is installed.
pub fn buffers_enabled(cx: &App) -> bool {
    live::enabled(cx) && LiveBuffers::global(cx).is_some()
}

/// Adds `terminal` to the live buffer registry as a terminal buffer, with no view yet.
pub fn register_terminal_buffer(
    terminal: Entity<Terminal>,
    project: Option<WeakEntity<Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    let kind = Rc::new(TerminalBuffer::new(terminal, project.clone()));
    live::register(kind, project, cx)
}

/// Registers `terminal` as a terminal buffer and shows it in the active center pane of
/// `workspace`. The caller must not hold a lease on the workspace or its panes.
pub fn show_new_terminal_buffer(
    terminal: Entity<Terminal>,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<BufferId> {
    let (project, pane) = {
        let workspace = workspace.read(cx);
        (
            workspace.project().downgrade(),
            workspace.active_pane().clone(),
        )
    };
    let id = register_terminal_buffer(terminal, Some(project), cx)?;
    live::show(id, workspace, &pane, window, cx);
    Some(id)
}

/// Spawns a shell and opens it as a terminal buffer in the active center pane. When the shell
/// cannot be spawned nothing is registered and the echo area says why.
pub fn open_terminal_buffer(
    workspace: &mut Workspace,
    local: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !terminal_panel::is_enabled_in_workspace(workspace, cx) {
        echo(
            workspace,
            "Cannot open a terminal: terminal not yet supported for remote projects".into(),
            cx,
        );
        return;
    }
    let working_directory = default_working_directory(workspace, cx);
    let create = workspace.project().update(cx, |project, cx| {
        if local {
            project.create_local_terminal(cx)
        } else {
            project.create_terminal_shell(working_directory, cx)
        }
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let terminal = match create.await {
            Ok(terminal) => terminal,
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        echo(workspace, format!("Cannot open a terminal: {error:#}"), cx)
                    })
                    .ok();
                return;
            }
        };
        let Some(workspace) = workspace.upgrade() else {
            return;
        };
        cx.update(|window, cx| show_new_terminal_buffer(terminal, &workspace, window, cx))
            .ok();
    })
    .detach();
}

fn echo(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(Toast::new(live::echo_id(&message), message).autohide(), cx);
}
