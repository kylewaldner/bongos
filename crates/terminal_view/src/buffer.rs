//! Terminal buffers: a terminal is an entry of the live buffer registry, which owns its
//! [`Terminal`] model. Views are [`TerminalView`]s made over that model, so output, bells, title
//! changes and the process exit arrive while no view exists and show in a view made later.
//! Killing the buffer ends its process, even while a view outside the registry's reach still
//! holds the model.

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
};

use anyhow::{Result, anyhow};
use bongos_buffers_core::{
    live::{self, BufferKind, LiveBuffers},
    modes::{Mode, ModeKind, ModeRegistry},
};
use bongos_buffers_model::{
    Activity, BufferId, KillCheck, Location, ModeName, RestoreRecord, ShowRule,
};
use gpui::{
    App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task, WeakEntity,
    Window,
};
use project::Project;
use terminal::Terminal;
use util::ResultExt as _;
use workspace::{Toast, Workspace, item::ItemHandle};

use crate::{TerminalView, default_working_directory, first_project_directory, terminals};

/// The major mode of every terminal buffer, and the `major_mode` value of a terminal view's key
/// context.
pub const TERMINAL_MODE: &str = "terminal-mode";

/// Why a kill asks first while the terminal's process runs.
pub const RUNNING_PROCESS_REASON: &str = "Terminal has a running process";

/// The model of a terminal buffer: the terminal, shared by every view that shows it. A rerun
/// task puts its new terminal in the buffer of the run before.
pub struct TerminalBuffer {
    terminal: RefCell<Entity<Terminal>>,
    project: Option<WeakEntity<Project>>,
    watch: Rc<Watch>,
}

/// The facts of the terminal a buffer row shows, as the watch last saw them.
#[derive(Clone, PartialEq)]
struct Facts {
    exited: bool,
    bell: bool,
    running: bool,
    title: String,
    directory: Option<PathBuf>,
}

impl Facts {
    fn of(terminal: &Terminal) -> Self {
        Self {
            exited: terminal.has_exited(),
            bell: terminal.has_bell(),
            running: terminal.has_running_process(),
            title: terminal.title(true),
            directory: terminal.working_directory(),
        }
    }
}

/// What follows a terminal for the buffer list: the callback to tell, the facts last seen and the
/// subscriptions to the terminal. Subscriptions hold it weakly, so dropping the buffer's
/// registry subscription ends them all.
#[derive(Default)]
struct Watch {
    changed: RefCell<Option<Rc<dyn Fn(&mut App)>>>,
    facts: RefCell<Option<Facts>>,
    subscriptions: RefCell<Vec<Subscription>>,
}

impl Watch {
    /// Follows `terminal` instead of any terminal followed before, with its facts as the new
    /// baseline.
    fn follow(self: &Rc<Self>, terminal: &Entity<Terminal>, cx: &mut App) {
        *self.facts.borrow_mut() = Some(Facts::of(terminal.read(cx)));
        let weak = Rc::downgrade(self);
        let on_notify = {
            let weak = weak.clone();
            cx.observe(terminal, move |terminal, cx| {
                if let Some(watch) = weak.upgrade() {
                    watch.recheck(&terminal, cx);
                }
            })
        };
        // A bell and a title change emit an event without notifying.
        let on_event = cx.subscribe(terminal, move |terminal, event: &terminal::Event, cx| {
            if matches!(event, terminal::Event::Bell | terminal::Event::TitleChanged)
                && let Some(watch) = weak.upgrade()
            {
                watch.recheck(&terminal, cx);
            }
        });
        let old = std::mem::replace(
            &mut *self.subscriptions.borrow_mut(),
            vec![on_notify, on_event],
        );
        drop(old);
    }

    /// Calls the callback when a fact changed since the last check.
    fn recheck(&self, terminal: &Entity<Terminal>, cx: &mut App) {
        let facts = Facts::of(terminal.read(cx));
        {
            let mut seen = self.facts.borrow_mut();
            if seen.as_ref() == Some(&facts) {
                return;
            }
            *seen = Some(facts);
        }
        self.notify(cx);
    }

    fn notify(&self, cx: &mut App) {
        // No borrow is held while the callback runs.
        let changed = self.changed.borrow().clone();
        if let Some(changed) = changed {
            changed(cx);
        }
    }

    fn stop(&self) {
        let changed = self.changed.borrow_mut().take();
        let subscriptions = std::mem::take(&mut *self.subscriptions.borrow_mut());
        drop(subscriptions);
        drop(changed);
    }
}

impl TerminalBuffer {
    /// A terminal buffer over `terminal`. Views made in a workspace of another project still use
    /// `project` when it is alive.
    pub fn new(terminal: Entity<Terminal>, project: Option<WeakEntity<Project>>) -> Self {
        Self {
            terminal: RefCell::new(terminal),
            project,
            watch: Rc::new(Watch::default()),
        }
    }

    /// The terminal the buffer holds.
    pub fn terminal(&self) -> Entity<Terminal> {
        self.terminal.borrow().clone()
    }

    /// Puts `terminal` in the buffer and returns the terminal it held. Views keep showing the
    /// old terminal until they are given the new one. The buffer list is told once, and follows
    /// the new terminal from then on.
    pub(crate) fn replace_terminal(
        &self,
        terminal: Entity<Terminal>,
        cx: &mut App,
    ) -> Entity<Terminal> {
        let old = self.terminal.replace(terminal.clone());
        if self.watch.changed.borrow().is_some() {
            self.watch.follow(&terminal, cx);
            self.watch.notify(cx);
        }
        old
    }

    /// Whether the terminal rang a bell nobody attended to yet, read from the model.
    pub fn has_bell(&self, cx: &App) -> bool {
        self.terminal().read(cx).has_bell()
    }

    /// Whether the terminal's process ended.
    pub fn has_exited(&self, cx: &App) -> bool {
        self.terminal().read(cx).has_exited()
    }
}

impl BufferKind for TerminalBuffer {
    fn kind_name(&self) -> &'static str {
        "terminal"
    }

    fn name(&self, cx: &App) -> SharedString {
        self.terminal().read(cx).title(true).into()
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
        let terminal = self.terminal();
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
        self.terminal().update(cx, |terminal, cx| {
            terminal.shut_down(cx);
            cx.emit(terminal::Event::CloseTerminal);
        });
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, cx: &App) -> bool {
        self.terminal().read(cx).has_running_process()
    }

    fn location(&self, cx: &App) -> Location {
        match self.terminal().read(cx).working_directory() {
            Some(directory) => Location::Directory(directory),
            None => Location::None,
        }
    }

    fn activity(&self, cx: &App) -> Activity {
        let terminal = self.terminal();
        let terminal = terminal.read(cx);
        if terminal.has_exited() {
            Activity::Exited
        } else if terminal.has_bell() {
            Activity::Waiting
        } else {
            Activity::Running
        }
    }

    fn watch(&self, changed: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Option<Subscription> {
        *self.watch.changed.borrow_mut() = Some(changed);
        self.watch.follow(&self.terminal(), cx);
        let watch = self.watch.clone();
        Some(Subscription::new(move || watch.stop()))
    }

    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        Some(RestoreRecord::Terminal {
            cwd: self
                .terminal()
                .read(cx)
                .working_directory()
                .map(|cwd| cwd.to_string_lossy().into_owned()),
        })
    }
}

/// The line a restored terminal shows first: its shell is new, the one it recorded ended with the
/// last run.
pub const PREVIOUS_PROCESS_ENDED: &str = "[previous process ended]";

/// The line a restored terminal shows when its recorded directory is gone.
/// `has_root` is whether the project has a directory the shell starts in instead.
pub fn directory_gone_note(old: &str, has_root: bool) -> String {
    let start = if has_root {
        "the project root"
    } else {
        "the default directory"
    };
    format!("[{old} is gone; the shell starts in {start}]")
}

/// Registers how terminal buffers come back at the next start: see [`restore_terminal`].
pub(crate) fn register_restorer(cx: &mut App) {
    live::register_restorer("terminal", restore_terminal, cx);
}

/// Brings a terminal buffer back, hidden, as a new shell in its recorded directory, with no
/// scrollback and the line [`PREVIOUS_PROCESS_ENDED`]. When the directory is gone the shell starts
/// in the project root (the default directory when the project has none) and a second line names the old path.
pub fn restore_terminal(
    record: RestoreRecord,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Option<BufferId>>> {
    let RestoreRecord::Terminal { cwd } = record else {
        return Task::ready(Err(anyhow!("not a terminal record")));
    };
    let project = workspace.read(cx).project().clone();
    if !project.read(cx).is_local() {
        return Task::ready(Err(anyhow!(
            "terminals of remote projects are not restored"
        )));
    }
    let root = first_project_directory(workspace.read(cx), cx);
    let has_root = root.is_some();
    let fs = project.read(cx).fs().clone();
    window.spawn(cx, async move |cx| {
        let recorded = cwd.map(PathBuf::from);
        let exists = match &recorded {
            Some(directory) => fs.is_dir(directory).await,
            None => false,
        };
        let (directory, gone) = match recorded {
            Some(directory) if exists => (Some(directory), None),
            Some(directory) => (root, Some(directory)),
            None => (root, None),
        };
        let creating =
            cx.update(|_, cx| terminals::create_shell_terminal(&project, false, directory, cx))?;
        let terminal = creating.await?;
        cx.update(|_, cx| {
            let mut note = format!("{PREVIOUS_PROCESS_ENDED}\n");
            if let Some(gone) = gone {
                note.push_str(&directory_gone_note(&gone.to_string_lossy(), has_root));
                note.push('\n');
            }
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(note.as_bytes(), cx)
            });
            register_terminal_buffer(terminal, Some(project.downgrade()), cx)
        })
    })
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

/// Adds `terminal` to the live buffer registry as a terminal buffer, with no view yet.
pub fn register_terminal_buffer(
    terminal: Entity<Terminal>,
    project: Option<WeakEntity<Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    let kind = Rc::new(TerminalBuffer::new(terminal, project.clone()));
    let id = live::register(kind.clone(), project, cx)?;
    let index = cx.default_global::<TerminalBufferIndex>();
    index.0.retain(|(_, buffer)| buffer.strong_count() > 0);
    index.0.push((id, Rc::downgrade(&kind)));
    Some(id)
}

/// The terminal buffers registered so far, so a terminal or a task finds its buffer without the
/// registry knowing the kind.
#[derive(Default)]
struct TerminalBufferIndex(Vec<(BufferId, Weak<TerminalBuffer>)>);

impl Global for TerminalBufferIndex {}

/// Every terminal buffer the registry still holds, oldest first.
pub(crate) fn terminal_buffers(cx: &App) -> Vec<(BufferId, Rc<TerminalBuffer>)> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let Some(index) = cx.try_global::<TerminalBufferIndex>() else {
        return Vec::new();
    };
    let registry = registry.read(cx);
    index
        .0
        .iter()
        .filter(|(id, _)| registry.kind(*id).is_some())
        .filter_map(|(id, buffer)| Some((*id, buffer.upgrade()?)))
        .collect()
}

/// The terminal buffer holding `terminal`.
pub(crate) fn buffer_for_terminal(terminal: &Entity<Terminal>, cx: &App) -> Option<BufferId> {
    terminal_buffers(cx)
        .into_iter()
        .find(|(_, buffer)| buffer.terminal() == *terminal)
        .map(|(id, _)| id)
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
    let working_directory = default_working_directory(workspace, cx);
    open_terminal_buffer_in(workspace, local, working_directory, window, cx);
}

/// Spawns a shell in `working_directory` and opens it as a terminal buffer in the active center
/// pane, as [`open_terminal_buffer`] does.
pub fn open_terminal_buffer_in(
    workspace: &mut Workspace,
    local: bool,
    working_directory: Option<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !terminals::is_enabled_in_workspace(workspace, cx) {
        echo(
            workspace,
            "Cannot open a terminal: terminal not yet supported for remote projects".into(),
            cx,
        );
        return;
    }
    let project = workspace.project().clone();
    let create = terminals::create_shell_terminal(&project, local, working_directory, cx);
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
