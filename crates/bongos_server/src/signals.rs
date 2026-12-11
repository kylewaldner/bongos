//! `SIGTERM` and `SIGHUP` while the server runs: the app quits at once, without a prompt and
//! without saving buffers to their files. First every unsaved buffer the session holds or a window
//! shows is written to its recovery file and every window's workspace rows are flushed (what the quit action does
//! after its prompts), then the app quits and its quit hooks run. A second signal while that runs
//! exits the process at once.
//!
//! The handlers are installed the first time `server.enabled` turns on. While the setting is off
//! a signal does what it does by default (the process ends), and before it was ever on nothing is
//! installed.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use futures::channel::mpsc;
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, Entity, Global, WindowHandle};
use language::Buffer;
use settings::{Settings as _, SettingsStore};
use workspace::MultiWorkspace;

use crate::{RecoveryStore, ServerSettings};

/// A signal the server handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Terminate,
    Hangup,
}

impl Signal {
    /// The signal's number on Unix.
    pub fn number(self) -> i32 {
        match self {
            Signal::Terminate => 15,
            Signal::Hangup => 1,
        }
    }
}

/// Hands every signal to a callback, from any thread.
pub type Deliver = Arc<dyn Fn(Signal) + Send + Sync>;

/// Where signals come from: the operating system, or a fake that tests raise signals through.
pub trait SignalSource: 'static {
    /// Starts handing `SIGTERM` and `SIGHUP` to `deliver`, for the rest of the process.
    fn start(&self, deliver: Deliver) -> Result<()>;
}

/// What a signal does, split out so tests never quit or exit for real.
pub(crate) struct SignalHooks {
    pub source: Box<dyn SignalSource>,
    /// Quits the app, running its quit hooks.
    pub quit: Rc<dyn Fn(&mut App)>,
    /// Ends the process at once with the given code.
    pub exit: Arc<dyn Fn(i32) + Send + Sync>,
    /// What the signal does when the server is off.
    pub default_action: Arc<dyn Fn(Signal) + Send + Sync>,
}

impl SignalHooks {
    /// The real signals, quit and exit. `None` where signals are not handled (not Unix).
    pub fn system() -> Option<Self> {
        #[cfg(unix)]
        {
            Some(Self {
                source: Box::new(unix::SystemSignals),
                quit: Rc::new(|cx: &mut App| cx.quit()),
                exit: Arc::new(|code| std::process::exit(code)),
                default_action: Arc::new(unix::default_action),
            })
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// The part of the handling that runs on the thread a signal arrives on.
struct Handler {
    enabled: AtomicBool,
    quitting: AtomicBool,
    quits: mpsc::UnboundedSender<Signal>,
    exit: Arc<dyn Fn(i32) + Send + Sync>,
    default_action: Arc<dyn Fn(Signal) + Send + Sync>,
}

impl Handler {
    fn deliver(&self, signal: Signal) {
        if !self.enabled.load(Ordering::SeqCst) {
            (self.default_action)(signal);
            return;
        }
        if self.quitting.swap(true, Ordering::SeqCst) {
            // The quit already runs (its hooks may be flushing): stop waiting for it.
            (self.exit)(128 + signal.number());
            return;
        }
        if self.quits.unbounded_send(signal).is_err() {
            (self.exit)(128 + signal.number());
        }
    }
}

struct SignalState {
    handler: Arc<Handler>,
    source: Box<dyn SignalSource>,
    started: bool,
}

impl Global for SignalState {}

pub(crate) fn init(hooks: SignalHooks, cx: &mut App) {
    let (quits, mut requests) = mpsc::unbounded();
    let handler = Arc::new(Handler {
        enabled: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        quits,
        exit: hooks.exit,
        default_action: hooks.default_action,
    });
    cx.set_global(SignalState {
        handler,
        source: hooks.source,
        started: false,
    });

    let quit = hooks.quit;
    cx.spawn(async move |cx| {
        while let Some(signal) = requests.next().await {
            log::info!("quitting on {signal:?}");
            let flushes = cx.update(flush_before_quit);
            futures::future::join_all(flushes).await;
            cx.update(|cx| quit(cx));
        }
    })
    .detach();

    cx.observe_global::<SettingsStore>(follow_settings).detach();
    follow_settings(cx);
}

/// Hands `signal` to the handling as the signal thread does. Does nothing before [`init`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn deliver(signal: Signal, cx: &App) {
    if let Some(state) = cx.try_global::<SignalState>() {
        state.handler.deliver(signal);
    }
}

/// Writes every unsaved buffer the session holds or a window shows to its recovery file and
/// flushes the workspace rows of every window, without asking anything.
fn flush_before_quit(cx: &mut App) -> Vec<LocalBoxFuture<'static, ()>> {
    let mut flushes = Vec::new();
    let windows = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect::<Vec<_>>();
    if let Some(store) = RecoveryStore::global(cx) {
        // No prompt offers to save what the open windows show either, a buffer behind a
        // multibuffer tab for one, so those unsaved buffers get recovery files too.
        let shown = dirty_buffers_of_windows(&windows, cx);
        let flush = store.update(cx, |store, cx| {
            for buffer in &shown {
                store.track(buffer, cx);
            }
            store.flush(cx)
        });
        flushes.push(flush.boxed_local());
    }
    for window in windows {
        let flushed = window.update(cx, |multi_workspace, window, cx| {
            let mut tasks = Vec::new();
            for workspace in multi_workspace.workspaces() {
                tasks.push(workspace.update(cx, |workspace, cx| {
                    workspace.flush_serialization(window, cx)
                }));
            }
            tasks.append(&mut multi_workspace.take_pending_removal_tasks());
            tasks.push(multi_workspace.flush_serialization());
            tasks
        });
        match flushed {
            Ok(tasks) => flushes.extend(tasks.into_iter().map(|task| task.boxed_local())),
            Err(error) => log::error!("could not flush a window's workspace rows: {error:#}"),
        }
    }
    flushes
}

/// The buffers with unsaved edits of the projects the windows' workspaces show.
fn dirty_buffers_of_windows(
    windows: &[WindowHandle<MultiWorkspace>],
    cx: &App,
) -> Vec<Entity<Buffer>> {
    let mut dirty = Vec::new();
    for window in windows {
        let Ok(multi_workspace) = window.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            for buffer in workspace.read(cx).project().read(cx).opened_buffers(cx) {
                if buffer.read(cx).is_dirty() && !dirty.contains(&buffer) {
                    dirty.push(buffer);
                }
            }
        }
    }
    dirty
}

fn follow_settings(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let state = cx.global_mut::<SignalState>();
    state.handler.enabled.store(enabled, Ordering::SeqCst);
    if enabled && !state.started {
        let handler = state.handler.clone();
        match state
            .source
            .start(Arc::new(move |signal| handler.deliver(signal)))
        {
            Ok(()) => state.started = true,
            Err(error) => log::error!("could not handle SIGTERM and SIGHUP: {error:#}"),
        }
    }
}

#[cfg(unix)]
mod unix {
    use anyhow::{Context as _, Result};
    use signal_hook::consts::{SIGHUP, SIGTERM};
    use signal_hook::iterator::Signals;

    use super::{Deliver, Signal, SignalSource};

    pub(super) struct SystemSignals;

    impl SignalSource for SystemSignals {
        fn start(&self, deliver: Deliver) -> Result<()> {
            let mut signals =
                Signals::new([SIGTERM, SIGHUP]).context("registering signal handlers")?;
            std::thread::Builder::new()
                .name("signals".into())
                .spawn(move || {
                    for signal in signals.forever() {
                        deliver(if signal == SIGHUP {
                            Signal::Hangup
                        } else {
                            Signal::Terminate
                        });
                    }
                })
                .context("starting the signal thread")?;
            Ok(())
        }
    }

    pub(super) fn default_action(signal: Signal) {
        let number = match signal {
            Signal::Terminate => SIGTERM,
            Signal::Hangup => SIGHUP,
        };
        if let Err(error) = signal_hook::low_level::emulate_default_handler(number) {
            log::error!("could not act on {signal:?}: {error}");
            std::process::exit(128 + signal.number());
        }
    }
}

/// A signal source tests raise signals through.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct FakeSignalSource(Arc<std::sync::Mutex<Option<Deliver>>>);

#[cfg(test)]
impl FakeSignalSource {
    /// Whether the handlers were installed.
    pub fn is_started(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }

    /// Delivers `signal` as the signal thread would. Panics when nothing was installed.
    pub fn raise(&self, signal: Signal) {
        let deliver = self.0.lock().unwrap().clone().expect("handlers installed");
        deliver(signal);
    }
}

#[cfg(test)]
impl SignalSource for FakeSignalSource {
    fn start(&self, deliver: Deliver) -> Result<()> {
        *self.0.lock().unwrap() = Some(deliver);
        Ok(())
    }
}
