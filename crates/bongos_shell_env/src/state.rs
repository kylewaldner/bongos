//! The observable state of the shell environment and the seams a service builds on.

use std::{path::PathBuf, sync::Arc};

use futures::{
    FutureExt as _,
    channel::oneshot,
    future::{BoxFuture, Shared},
};
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};
use util::shell_env::CaptureFailure;

use crate::merge::{EnvChange, EnvMap};

/// Where the capture of the login shell's environment stands.
#[derive(Clone, Debug, PartialEq)]
pub enum EnvStatus {
    /// The shell has not answered yet.
    Waiting,
    /// The environment is captured and merged.
    Ready,
    /// The capture failed; the environment is the one bongos was started with, plus the extra
    /// folders.
    Failed(CaptureFailure),
    /// Inheriting is off; the environment is the one bongos was started with, plus the extra
    /// folders.
    Off,
}

/// What is known about the shell environment at one time.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellEnvState {
    /// Counts the captures started; a change of settings or of the home directory starts the next.
    pub generation: u64,
    pub status: EnvStatus,
    /// The login shell that was asked, once one was found.
    pub shell: Option<PathBuf>,
    /// The folders of PATH in the merged environment.
    pub path: Vec<PathBuf>,
    /// The merged environment.
    pub vars: Arc<EnvMap>,
}

/// What a [`ShellEnvironment`] announces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEnvEvent {
    /// The state changed; `generation` is the one it now has.
    Changed { generation: u64 },
}

/// Asks a login shell for its environment. The service owns the deadline and passes it in as a
/// future that resolves when time is up, so that a test can end it by hand; the driver gives up
/// with [`CaptureFailure::TimedOut`] when the deadline resolves first.
pub trait CaptureDriver: Send + Sync {
    /// Runs `shell` as a login shell in `directory` and returns the variables it prints.
    fn capture(
        &self,
        shell: PathBuf,
        directory: PathBuf,
        deadline: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<EnvMap, CaptureFailure>>;
}

/// The place the merged environment goes: the environment of this process.
pub trait EnvSink: Send + Sync {
    /// Applies the changes, in order.
    fn apply(&self, changes: &[EnvChange]);
    /// The variables now in place.
    fn current(&self) -> EnvMap;
}

/// The shell environment as an entity, so that views can watch it and tasks can wait for it.
pub struct ShellEnvironment {
    state: ShellEnvState,
    /// Resolves once `state.status` is not `Waiting`.
    settled: Shared<Task<()>>,
    /// Sends when the current wait ends; `None` while not waiting.
    settle: Option<oneshot::Sender<()>>,
}

struct GlobalShellEnvironment(Entity<ShellEnvironment>);

impl Global for GlobalShellEnvironment {}

impl EventEmitter<ShellEnvEvent> for ShellEnvironment {}

impl ShellEnvironment {
    /// The shell environment of the app. `None` means no service runs, which callers treat as
    /// ready: the environment of the process is the one to use.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalShellEnvironment>()
            .map(|global| global.0.clone())
    }

    /// Makes `environment` the one [`ShellEnvironment::global`] returns.
    pub fn set_global(environment: Entity<Self>, cx: &mut App) {
        cx.set_global(GlobalShellEnvironment(environment));
    }

    /// A shell environment in `state`.
    pub fn new(state: ShellEnvState, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state,
            settled: Task::ready(()).shared(),
            settle: None,
        };
        this.update_wait(cx);
        this
    }

    pub fn state(&self) -> &ShellEnvState {
        &self.state
    }

    /// Resolves once the state is not `Waiting`. Ask again after a change: a wait that began
    /// later is another one.
    pub fn settled(&self) -> Shared<Task<()>> {
        self.settled.clone()
    }

    /// Stores `state`, tells the observers, and ends the wait when the status is not `Waiting`.
    /// A state that is `Waiting` after one that was `Waiting` stays in the same wait.
    pub fn set_state(&mut self, state: ShellEnvState, cx: &mut Context<Self>) {
        let generation = state.generation;
        self.state = state;
        self.update_wait(cx);
        cx.emit(ShellEnvEvent::Changed { generation });
        cx.notify();
    }

    /// Starts a wait when the state is `Waiting` and none is running; ends the running one when
    /// it is not.
    fn update_wait(&mut self, cx: &mut Context<Self>) {
        if self.state.status == EnvStatus::Waiting {
            if self.settle.is_none() {
                let (settle, settled) = oneshot::channel();
                self.settle = Some(settle);
                // A dropped sender (the entity went away) also ends the wait.
                self.settled = cx
                    .background_spawn(async move {
                        settled.await.ok();
                    })
                    .shared();
            }
        } else if let Some(settle) = self.settle.take() {
            settle.send(()).ok();
        }
    }

    /// Makes the global a shell environment fixed in `state`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(state: ShellEnvState, cx: &mut App) -> Entity<Self> {
        let environment = cx.new(|cx| Self::new(state, cx));
        Self::set_global(environment.clone(), cx);
        environment
    }
}
