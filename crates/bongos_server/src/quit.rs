//! Quitting with a list.
//!
//! While the session is on, [`Quit`] (and the app's own quit, which hands over to [`quit`]) first
//! lists what quitting would lose ([`QuitSummary`]): every buffer with unsaved changes, the session
//! holds or any open project has, the running chats and the live workflow runs. With nothing
//! listed the app quits as it always did (asking only when `confirm_quit` says so). Otherwise one
//! question in the window used last (a window opens first when none is open) asks to save them all
//! and quit, quit discarding them, or cancel, the default, which RET and C-g answer too.
//!
//! - Save all saves every unsaved buffer; a save that fails cancels the quit and says which file.
//! - Discard reloads every buffer with a file from disk and closes the untitled ones, so no
//!   recovery file and no unsaved text kept for the next start brings them back.
//! - With live runs, either then asks whether to keep them running or stop them, through the
//!   [`QuitHost`], which the app wires to the lanes' choice for the last window.
//!
//! Then the app quits without asking about each workspace again. A second quit while the question
//! is open, or while the answer is carried out, is ignored. A quit from the command line while one
//! asks gets the same list and waits for the answer, which it can also give; its exit code says
//! whether the app quit. `bongos --quit --force` asks nothing and keeps every unsaved buffer in its
//! recovery file.
//!
//! While the session is off nothing here acts: the app quits as it did before.

use std::rc::Rc;

use anyhow::Result;
use bongos_minibuffer::{ReadKey, ReadKeyView};
use bongos_server_model::{QuitChoice, QuitSummary};
use collections::{HashMap, HashSet};
use command_palette_hooks::CommandPaletteFilter;
use futures::channel::oneshot;
use futures::{Stream, StreamExt as _};
use gpui::{
    AnyWindowHandle, App, AsyncApp, Entity, Global, Task, WeakEntity, WindowHandle, actions,
};
use language::Buffer;
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{MinibufferMessageKind, MinibufferRouting, MultiWorkspace, SessionProjects};

use crate::session::Session;
use crate::wait::{buffer_name, close_buffer_everywhere};
use crate::{RecoveryStore, ServerSettings, survival};

actions!(
    bongos,
    [
        /// Quits bongos. While the server is on it first lists the unsaved buffers, running chats
        /// and live runs, and asks whether to save them all and quit, quit discarding them, or
        /// cancel.
        Quit,
    ]
);

/// The minibuffer host of the quit question.
const HOST: &str = "quit";

/// The key that saves every unsaved buffer, then quits.
pub const SAVE_ALL_KEY: char = 's';
/// The key that quits, discarding the unsaved changes.
pub const DISCARD_ALL_KEY: char = 'd';
/// The key that keeps bongos running, and the question's default.
pub const CANCEL_QUIT_KEY: char = 'c';

/// How keeping or stopping the live runs at a quit ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunsSettled {
    /// The runs were handed over or stopped: the quit goes on.
    Proceed,
    /// The quit stops: the person cancelled (`None`), or the handover failed (what to say).
    Cancel(Option<String>),
}

/// What the quit learns from, and acts through, outside this crate: the app installs one with
/// [`set_host`], and a test a fake.
pub trait QuitHost: 'static {
    /// The names of the running chats.
    fn live_chats(&self, cx: &App) -> Vec<String>;
    /// The names of the live workflow runs that end with this process.
    fn live_runs(&self, cx: &mut App) -> Vec<String>;
    /// Keeps the live runs running elsewhere or stops them. With `window` it may ask the person
    /// there; without one it answers by itself (the remembered answer, else stop).
    fn settle_runs(&self, window: Option<AnyWindowHandle>, cx: &mut App) -> Task<RunsSettled>;
    /// Brings up a window to ask in when none is open.
    fn ensure_window(&self, cx: &mut App) -> Task<Result<()>>;
    /// The app's quit when nothing is listed, which asks only when `confirm_quit` says so.
    fn quit_unasked(&self, cx: &mut App);
    /// The app's quit once everything is answered: it closes every workspace without asking and
    /// ends the process. Resolves only if the process goes on (in a test, or on a failure).
    fn quit_now(&self, cx: &mut App) -> Task<Result<()>>;
}

struct GlobalQuitHost(Rc<dyn QuitHost>);

impl Global for GlobalQuitHost {}

/// Installs what the quit acts through.
pub fn set_host(host: Rc<dyn QuitHost>, cx: &mut App) {
    cx.set_global(GlobalQuitHost(host));
}

pub(crate) fn host(cx: &App) -> Option<Rc<dyn QuitHost>> {
    cx.try_global::<GlobalQuitHost>()
        .map(|global| global.0.clone())
}

/// How a quit ended for those waiting on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuitOutcome {
    /// The app is quitting.
    Quitting,
    /// The app keeps running: cancelled (`None`), or why it could not quit.
    Cancelled(Option<String>),
}

type Waiter = Box<dyn FnOnce(&QuitOutcome, &mut App)>;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    #[default]
    Idle,
    /// Waiting for the answer, asked in `prompt` (none when only a command line asks).
    Asking { prompt: Option<AnyWindowHandle> },
    /// Carrying out the answer, up to the end of the quit.
    Acting,
    /// Everything is answered and the app's quit runs: a later quit is told the app quits.
    Quitting,
}

#[derive(Default)]
struct QuitState {
    phase: Phase,
    summary: QuitSummary,
    waiters: Vec<Waiter>,
    /// The untitled buffers whose text the person discarded, closed in every window.
    discarded: Vec<WeakEntity<Buffer>>,
}

impl Global for QuitState {}

pub(crate) fn init(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// Shows [`Quit`] in the command palette only while the server is on.
fn sync_palette(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let types = [std::any::TypeId::of::<Quit>()];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Whether a quit goes through [`quit`]: while the session is on and a host is installed.
pub fn takes_over(cx: &App) -> bool {
    survival::keeps_running(cx) && host(cx).is_some()
}

/// Whether the quit question waits for its answer.
pub fn is_asking(cx: &App) -> bool {
    cx.try_global::<QuitState>()
        .is_some_and(|state| matches!(state.phase, Phase::Asking { .. }))
}

/// Whether a quit is asking or carrying out its answer.
pub fn is_quitting(cx: &App) -> bool {
    cx.try_global::<QuitState>()
        .is_some_and(|state| state.phase != Phase::Idle)
}

/// What quitting now would lose.
pub fn summary(cx: &mut App) -> QuitSummary {
    let unsaved = unsaved_buffers(cx)
        .iter()
        .map(|buffer| buffer_name(buffer, cx))
        .collect();
    let (chats, runs) = match host(cx) {
        Some(host) => (host.live_chats(cx), host.live_runs(cx)),
        None => (Vec::new(), Vec::new()),
    };
    QuitSummary {
        unsaved,
        chats,
        runs,
    }
}

/// The quit of a person at a window: lists what quitting would lose and asks about it, or quits
/// at once when nothing is listed. Ignored while another quit asks or carries out its answer.
pub fn quit(cx: &mut App) {
    let Some(host) = host(cx) else {
        log::error!("no quit host is installed; quitting at once");
        cx.quit();
        return;
    };
    drop_stale_question(cx);
    if is_quitting(cx) {
        return;
    }
    let summary = summary(cx);
    if summary.is_empty() {
        host.quit_unasked(cx);
        return;
    }
    begin_asking(summary, cx);
    match survival::most_recent_window(cx) {
        Some(window) => ask_in(window, cx),
        None => {
            let open = host.ensure_window(cx);
            cx.spawn(async move |cx| {
                let opened = open.await;
                cx.update(|cx| {
                    if cx.default_global::<QuitState>().phase != (Phase::Asking { prompt: None }) {
                        // Answered meanwhile, from a command line.
                        return;
                    }
                    match (opened, survival::most_recent_window(cx)) {
                        (Ok(()), Some(window)) => ask_in(window, cx),
                        (result, _) => {
                            if let Err(error) = result {
                                log::error!("no window to ask about quitting in: {error:#}");
                            }
                            answer(QuitChoice::Cancel, cx);
                        }
                    }
                });
            })
            .detach();
        }
    }
}

/// Answers the open quit question, from the window or a command line. Ignored when no question is
/// open (it was answered already).
pub fn answer(choice: QuitChoice, cx: &mut App) {
    let state = cx.default_global::<QuitState>();
    let Phase::Asking { prompt } = state.phase else {
        return;
    };
    state.phase = match choice {
        QuitChoice::Cancel => Phase::Idle,
        QuitChoice::SaveAll | QuitChoice::Discard => Phase::Acting,
    };
    // Answered elsewhere: the window's question goes, its cancel finding nothing open.
    if let Some(prompt) = prompt {
        hide_question(prompt, cx);
    }
    match choice {
        QuitChoice::Cancel => conclude(QuitOutcome::Cancelled(None), cx),
        // Deferred: the window's answer comes while that window is being updated, and closing
        // its untitled tabs needs it.
        QuitChoice::SaveAll | QuitChoice::Discard => {
            cx.defer(move |cx| carry_out(choice, prompt, cx))
        }
    }
}

/// What a command line quit answers its client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliReply {
    /// What quitting would lose; the client may answer with a [`QuitChoice`].
    Blockers(QuitSummary),
    /// A line for the client's standard error.
    Stderr(String),
    /// The client's exit code: 0 when the app quits, 1 when it keeps running.
    Exit(i32),
}

/// The quit a command line asked for (`bongos --quit`), answered through `reply` and with the
/// answers the client sends in `answers`. Forced, it asks nothing: the live runs are settled
/// without asking and every unsaved buffer is kept in its recovery file. With nothing to lose it
/// quits at once. Otherwise a client that cannot ask its person gets the list and exit code 1; one
/// that can gets the list and waits for the answer, its own or the window's.
pub async fn quit_from_cli(
    force: bool,
    interactive: bool,
    mut answers: impl Stream<Item = QuitChoice> + Unpin,
    reply: Rc<dyn Fn(CliReply)>,
    cx: &mut AsyncApp,
) {
    let (done_tx, mut done) = oneshot::channel::<()>();
    let waiter: Waiter = {
        let reply = reply.clone();
        Box::new(move |outcome, _| {
            match outcome {
                QuitOutcome::Quitting => reply(CliReply::Exit(0)),
                QuitOutcome::Cancelled(message) => {
                    if let Some(message) = message {
                        reply(CliReply::Stderr(message.clone()));
                    }
                    reply(CliReply::Exit(1));
                }
            }
            done_tx.send(()).ok();
        })
    };
    let asker = cx.update(|cx| {
        drop_stale_question(cx);
        let state = cx.default_global::<QuitState>();
        if state.phase == Phase::Quitting {
            // The app's quit already runs: nothing is left to ask or wait for.
            reply(CliReply::Exit(0));
            return None;
        }
        if force {
            state.waiters.push(waiter);
            if state.phase != Phase::Acting {
                quit_forced(cx);
            }
            return None;
        }
        if state.phase != Phase::Idle {
            // Another quit asks or carries out its answer: the same list, and wait for its end.
            let summary = state.summary.clone();
            if interactive {
                state.waiters.push(waiter);
                reply(CliReply::Blockers(summary));
                return Some(false);
            }
            reply(CliReply::Blockers(summary));
            reply(CliReply::Exit(1));
            return None;
        }
        let summary = summary(cx);
        if summary.is_empty() {
            let state = cx.default_global::<QuitState>();
            state.phase = Phase::Acting;
            state.waiters.push(waiter);
            quit_answered(cx);
            return None;
        }
        reply(CliReply::Blockers(summary.clone()));
        if !interactive {
            reply(CliReply::Exit(1));
            return None;
        }
        begin_asking(summary, cx);
        cx.default_global::<QuitState>().waiters.push(waiter);
        Some(true)
    });
    let Some(asker) = asker else {
        done.await.ok();
        return;
    };
    loop {
        match futures::future::select(answers.next(), &mut done).await {
            futures::future::Either::Left((Some(choice), _)) => {
                cx.update(|cx| answer(choice, cx));
            }
            futures::future::Either::Left((None, _)) => {
                // The client went away. A question only it could answer is cancelled.
                if asker {
                    cx.update(|cx| {
                        if cx.default_global::<QuitState>().phase
                            == (Phase::Asking { prompt: None })
                        {
                            answer(QuitChoice::Cancel, cx);
                        }
                    });
                }
                return;
            }
            futures::future::Either::Right(_) => return,
        }
    }
}

fn begin_asking(summary: QuitSummary, cx: &mut App) {
    let state = cx.default_global::<QuitState>();
    state.phase = Phase::Asking { prompt: None };
    state.summary = summary;
}

/// A question whose window closed without an answer is cancelled, so it never blocks a quit.
fn drop_stale_question(cx: &mut App) {
    let Some(Phase::Asking {
        prompt: Some(prompt),
    }) = cx.try_global::<QuitState>().map(|state| state.phase)
    else {
        return;
    };
    let open = cx
        .windows()
        .iter()
        .any(|window| window.window_id() == prompt.window_id());
    if !open {
        answer(QuitChoice::Cancel, cx);
    }
}

/// The question text: the list, then the keys.
pub fn question(summary: &QuitSummary) -> String {
    format!("{} — quit? ", summary.text())
}

/// Opens the question in `window`. Deferred: a key bound to the quit runs it while that window is
/// being updated, and a window cannot be updated from inside its own update.
fn ask_in(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    cx.defer(move |cx| {
        if cx.default_global::<QuitState>().phase != (Phase::Asking { prompt: None }) {
            // Answered meanwhile, from a command line.
            return;
        }
        open_question_in(window, cx);
    });
}

fn open_question_in(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    let summary = cx.default_global::<QuitState>().summary.clone();
    let prompt = ReadKey::new(HOST, question(&summary))
        .inline()
        .key(SAVE_ALL_KEY, "save all and quit")
        .key(DISCARD_ALL_KEY, "quit discarding")
        .key(CANCEL_QUIT_KEY, "cancel")
        .default(CANCEL_QUIT_KEY)
        .on_answer(|key, _, cx| {
            let choice = match key {
                SAVE_ALL_KEY => QuitChoice::SaveAll,
                DISCARD_ALL_KEY => QuitChoice::Discard,
                _ => QuitChoice::Cancel,
            };
            answer(choice, cx);
        })
        .on_cancel(|_, cx| answer(QuitChoice::Cancel, cx));
    let asked = window.update(cx, |multi_workspace, window, cx| {
        window.activate_window();
        let workspace = multi_workspace.workspace().clone();
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::read_key(workspace, prompt, window, cx)
        });
    });
    match asked {
        Ok(()) => {
            let state = cx.default_global::<QuitState>();
            if state.phase == (Phase::Asking { prompt: None }) {
                state.phase = Phase::Asking {
                    prompt: Some(window.into()),
                };
            }
        }
        Err(error) => {
            log::error!("asking about quitting failed: {error:#}");
            answer(QuitChoice::Cancel, cx);
        }
    }
}

fn hide_question(prompt: AnyWindowHandle, cx: &mut App) {
    let Some(prompt) = prompt.downcast::<MultiWorkspace>() else {
        return;
    };
    prompt
        .update(cx, |multi_workspace, window, cx| {
            let workspace = multi_workspace.workspace().clone();
            workspace.update(cx, |workspace, cx| {
                if workspace.active_modal::<ReadKeyView>(cx).is_some() {
                    workspace.hide_modal(window, cx);
                }
            });
        })
        .ok();
}

/// Saves or discards every unsaved buffer, settles the live runs, then quits. Any failure
/// cancels the quit and says why in `window` (or the window used last).
fn carry_out(choice: QuitChoice, window: Option<AnyWindowHandle>, cx: &mut App) {
    let buffers = unsaved_buffers(cx);
    let handled = match choice {
        QuitChoice::SaveAll => save_all(buffers, cx),
        _ => discard_all(buffers, cx),
    };
    cx.spawn(async move |cx| {
        if let Err(message) = handled.await {
            cx.update(|cx| fail(message, window, cx));
            return;
        }
        let settled = cx.update(|cx| {
            let window = window
                .filter(|window| is_open(*window, cx))
                .or_else(|| survival::most_recent_window(cx).map(Into::into));
            settle_runs(window, cx)
        });
        match settled.await {
            RunsSettled::Proceed => cx.update(quit_answered),
            RunsSettled::Cancel(None) => cx.update(|cx| conclude(QuitOutcome::Cancelled(None), cx)),
            RunsSettled::Cancel(Some(message)) => cx.update(|cx| fail(message, window, cx)),
        }
    })
    .detach();
}

/// The forced quit: the live runs are settled without asking, and every unsaved buffer stays as
/// it is, written to its recovery file as the app quits.
fn quit_forced(cx: &mut App) {
    if let Some(Phase::Asking {
        prompt: Some(prompt),
    }) = cx.try_global::<QuitState>().map(|state| state.phase)
    {
        cx.default_global::<QuitState>().phase = Phase::Acting;
        hide_question(prompt, cx);
    }
    cx.default_global::<QuitState>().phase = Phase::Acting;
    let settled = settle_runs(None, cx);
    cx.spawn(async move |cx| match settled.await {
        RunsSettled::Proceed => cx.update(quit_answered),
        RunsSettled::Cancel(message) => {
            cx.update(|cx| conclude(QuitOutcome::Cancelled(message), cx))
        }
    })
    .detach();
}

fn settle_runs(window: Option<AnyWindowHandle>, cx: &mut App) -> Task<RunsSettled> {
    let Some(host) = host(cx) else {
        return Task::ready(RunsSettled::Proceed);
    };
    if host.live_runs(cx).is_empty() {
        return Task::ready(RunsSettled::Proceed);
    }
    host.settle_runs(window, cx)
}

/// Everything is answered: writes every unsaved buffer to its recovery file, tells the waiters the
/// app quits, then runs the app's quit, which asks about no workspace. The recovery files are on
/// disk before the app's quit starts, so they never depend on its shutdown window.
fn quit_answered(cx: &mut App) {
    cx.default_global::<QuitState>().phase = Phase::Acting;
    let flushed = keep_unsaved_in_recovery(cx);
    cx.spawn(async move |cx| {
        if let Some(flushed) = flushed {
            flushed.await;
        }
        let quitting = cx.update(|cx| {
            cx.default_global::<QuitState>().phase = Phase::Quitting;
            conclude(QuitOutcome::Quitting, cx);
            let Some(host) = host(cx) else {
                cx.quit();
                return None;
            };
            workspace::set_quit_answered(true, cx);
            Some(host.quit_now(cx))
        });
        let Some(quitting) = quitting else {
            return;
        };
        let result = quitting.await;
        cx.update(|cx| {
            workspace::set_quit_answered(false, cx);
            // The quit is over and the next may ask. No quit waits on this one (a later one was
            // told the app quits at once), but should one, it learns the app keeps running.
            let message = result
                .as_ref()
                .err()
                .map(|error| format!("Quitting failed: {error:#}"));
            conclude(QuitOutcome::Cancelled(message), cx);
        });
        if let Err(error) = result {
            log::error!("quitting failed: {error:#}");
        }
    })
    .detach();
}

fn fail(message: String, window: Option<AnyWindowHandle>, cx: &mut App) {
    log::warn!("{message}");
    let window = window
        .filter(|window| is_open(*window, cx))
        .or_else(|| survival::most_recent_window(cx).map(Into::into));
    if let Some(window) = window {
        window
            .update(cx, |_, window, cx| {
                MinibufferRouting::message(window, cx, &message, MinibufferMessageKind::Error)
            })
            .ok();
    }
    conclude(QuitOutcome::Cancelled(Some(message)), cx);
}

/// Has the recovery store watch every buffer still unsaved as the app quits (an edit that landed
/// after the answer, or a forced quit's buffers) and write them all now; the returned future
/// resolves once they are on disk. Untitled buffers the person discarded are left out.
fn keep_unsaved_in_recovery(cx: &mut App) -> Option<impl Future<Output = ()> + use<>> {
    let discarded = std::mem::take(&mut cx.default_global::<QuitState>().discarded);
    let store = RecoveryStore::global(cx)?;
    let buffers = unsaved_buffers(cx)
        .into_iter()
        .filter(|buffer| !discarded.contains(&buffer.downgrade()))
        .collect::<Vec<_>>();
    Some(store.update(cx, |store, cx| {
        for buffer in &buffers {
            store.track(buffer, cx);
        }
        store.flush(cx)
    }))
}

/// Tells every waiter how the quit ended. A cancelled quit is over: the next quit may ask again.
fn conclude(outcome: QuitOutcome, cx: &mut App) {
    let state = cx.default_global::<QuitState>();
    if matches!(outcome, QuitOutcome::Cancelled(_)) {
        state.phase = Phase::Idle;
        state.discarded.clear();
    }
    let waiters = std::mem::take(&mut state.waiters);
    for waiter in waiters {
        waiter(&outcome, cx);
    }
}

fn is_open(window: AnyWindowHandle, cx: &App) -> bool {
    cx.windows()
        .iter()
        .any(|open| open.window_id() == window.window_id())
}

/// Every buffer with unsaved changes: the ones the session holds and the ones any open project
/// has. Scratch buffers are never unsaved.
fn unsaved_buffers(cx: &App) -> Vec<Entity<Buffer>> {
    let mut buffers = Session::global(cx)
        .map(|session| session.read(cx).dirty_buffers(cx))
        .unwrap_or_default();
    for project in projects(cx) {
        for buffer in project.read(cx).opened_buffers(cx) {
            if buffer.read(cx).is_dirty() && !buffers.contains(&buffer) {
                buffers.push(buffer);
            }
        }
    }
    buffers
}

/// The projects of every open workspace and the ones the session keeps.
fn projects(cx: &App) -> Vec<Entity<Project>> {
    let mut projects = SessionProjects::projects(cx);
    for window in cx.windows() {
        let Some(handle) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi_workspace) = handle.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            let project = workspace.read(cx).project().clone();
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
    }
    projects
}

fn project_of(
    buffer: &Entity<Buffer>,
    projects: &[Entity<Project>],
    cx: &App,
) -> Option<Entity<Project>> {
    projects
        .iter()
        .find(|project| project.read(cx).opened_buffers(cx).contains(buffer))
        .cloned()
}

/// Saves every buffer, each in its project. Every save runs to its end; the first failure names
/// its file. Nothing is saved when a buffer cannot be: an untitled one has no file to save to, and
/// one whose file changed on disk since it was read is never written over.
fn save_all(buffers: Vec<Entity<Buffer>>, cx: &mut App) -> Task<Result<(), String>> {
    for buffer in &buffers {
        let name = buffer_name(buffer, cx);
        let buffer = buffer.read(cx);
        if buffer.file().is_none() {
            return Task::ready(Err(format!(
                "Could not save {name}: it is untitled, and an untitled buffer can only be \
                 discarded or the quit cancelled; not quitting"
            )));
        }
        if buffer.has_conflict() {
            return Task::ready(Err(format!(
                "Could not save {name}: it changed on disk since it was read; not quitting"
            )));
        }
    }
    let projects = projects(cx);
    let saves = buffers
        .into_iter()
        .map(|buffer| {
            let name = buffer_name(&buffer, cx);
            let save = match project_of(&buffer, &projects, cx) {
                Some(project) => {
                    project.update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
                }
                None => Task::ready(Err(anyhow::anyhow!("no open project holds it"))),
            };
            (name, save)
        })
        .collect::<Vec<_>>();
    cx.spawn(async move |_| {
        let mut failed = None;
        for (name, save) in saves {
            if let Err(error) = save.await
                && failed.is_none()
            {
                failed = Some(format!("Could not save {name}: {error:#}; not quitting"));
            }
        }
        failed.map_or(Ok(()), Err)
    })
}

/// Discards the unsaved changes of every buffer: one with a file is reloaded from it, so it has
/// nothing unsaved left; an untitled one is closed in every window and the session lets it go.
/// Either way its recovery file goes.
fn discard_all(buffers: Vec<Entity<Buffer>>, cx: &mut App) -> Task<Result<(), String>> {
    let projects = projects(cx);
    let mut reloads: HashMap<usize, HashSet<Entity<Buffer>>> = HashMap::default();
    let mut untitled = Vec::new();
    let mut failed = None;
    for buffer in buffers {
        if buffer.read(cx).file().is_none() {
            untitled.push(buffer);
            continue;
        }
        match project_of(&buffer, &projects, cx)
            .and_then(|project| projects.iter().position(|known| *known == project))
        {
            Some(index) => {
                reloads.entry(index).or_default().insert(buffer);
            }
            None => {
                let name = buffer_name(&buffer, cx);
                failed.get_or_insert(format!(
                    "Could not discard changes to {name}: no open project holds it; not quitting"
                ));
            }
        }
    }
    if let Some(failed) = failed {
        return Task::ready(Err(failed));
    }
    let reloading = reloads
        .into_iter()
        .map(|(index, buffers)| {
            let names = buffers
                .iter()
                .map(|buffer| buffer_name(buffer, cx))
                .collect::<Vec<_>>()
                .join(", ");
            let reload = projects[index]
                .update(cx, |project, cx| project.reload_buffers(buffers, false, cx));
            (names, reload)
        })
        .collect::<Vec<_>>();
    let closing = untitled
        .iter()
        .map(|buffer| close_buffer_everywhere(buffer, cx))
        .collect::<Vec<_>>();
    cx.spawn(async move |cx| {
        let mut failed = None;
        for (names, reload) in reloading {
            if let Err(error) = reload.await
                && failed.is_none()
            {
                failed = Some(format!(
                    "Could not discard changes to {names}: {error:#}; not quitting"
                ));
            }
        }
        for close in closing {
            if let Err(error) = close.await
                && failed.is_none()
            {
                failed = Some(format!(
                    "Could not close an untitled buffer: {error:#}; not quitting"
                ));
            }
        }
        if failed.is_none() {
            cx.update(|cx| {
                cx.default_global::<QuitState>()
                    .discarded
                    .extend(untitled.iter().map(Entity::downgrade));
                SessionProjects::forget_kept_buffers(&untitled, cx);
                if let Some(session) = Session::global(cx) {
                    session.update(cx, |session, cx| {
                        for buffer in &untitled {
                            session.kill_discarding(buffer, cx);
                        }
                    });
                }
                if let Some(store) = RecoveryStore::global(cx) {
                    store.update(cx, |store, cx| {
                        for buffer in &untitled {
                            store.remove(buffer, cx);
                        }
                    });
                }
            });
        }
        failed.map_or(Ok(()), Err)
    })
}
