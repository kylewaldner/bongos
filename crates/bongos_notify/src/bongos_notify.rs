//! Desktop notifications in the app: decides each event against the `notifications` settings and
//! where this process sits, drops repeats, collapses bursts, and delivers on the background
//! executor. A process with windows attached (an engine host) forwards instead, and each window
//! applies its own focus rule to what it receives.

mod click;
mod notification_settings;
mod sinks;

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bongos_core::time::SystemClock;
use bongos_notify_model::{BURST_WINDOW, Burst, CommandRunner, Decision, Dedupe, Policy, decide};
pub use bongos_notify_model::{
    Clock, Event, Notification, NotificationSink, Presence, Source, Target, Undelivered, run_key,
};
use fs::Fs;
use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedSender;
use futures::channel::oneshot;
use gpui::{App, AppContext as _, BorrowAppContext as _, Global, Task, actions};
use settings::{Settings as _, update_settings_file_with_completion};

pub use crate::click::{click_commands, gui_binary, host_click, system_opener};
pub use crate::notification_settings::NotificationSettings;

actions!(
    notifications,
    [
        /// Sends a test desktop notification and reports whether it was delivered.
        SendTest,
        /// Turns desktop notifications on or off.
        Toggle,
    ]
);

/// The notifier of this process: what was seen, the open bursts and their timers, and the sink.
/// Its state lives on the main thread; dropping it drops the pending timers.
struct NotifierState {
    clock: Arc<dyn Clock>,
    /// The clock's monotonic instant when the notifier was set up.
    start: Instant,
    sink: Arc<dyn NotificationSink>,
    dedupe: Dedupe,
    burst: Burst,
    timers: HashMap<Source, Task<()>>,
    /// Set after a failed delivery is logged, until one succeeds again.
    failure_logged: Arc<AtomicBool>,
    last_test_seq: u64,
}

impl Global for NotifierState {}

impl NotifierState {
    /// The time since the notifier was set up, on the clock's monotonic instants.
    fn elapsed(&self) -> Duration {
        self.clock.monotonic().saturating_duration_since(self.start)
    }
}

/// An event on its way from any thread to the main thread.
struct Delivery {
    event: Event,
}

/// The handle for background threads: [`Notifier::send`] hands an event to the main thread, which
/// takes it through [`notify`] (presence, policy, dedupe and bursts) in the order it arrived.
#[derive(Clone)]
pub struct Notifier {
    /// `None` for a handle taken before [`init`].
    sender: Option<UnboundedSender<Delivery>>,
    /// Set once a dropped event is logged, so a handle logs at most one line.
    drop_logged: Arc<AtomicBool>,
    #[cfg(test)]
    drop_log_lines: Arc<std::sync::atomic::AtomicUsize>,
}

impl Notifier {
    fn new(sender: Option<UnboundedSender<Delivery>>) -> Self {
        Self {
            sender,
            drop_logged: Arc::default(),
            #[cfg(test)]
            drop_log_lines: Arc::default(),
        }
    }

    /// The handle of this app; before [`init`] its events are dropped.
    pub fn from_app(cx: &App) -> Notifier {
        cx.try_global::<NotifierChannel>()
            .map(|channel| channel.notifier.clone())
            .unwrap_or_else(|| Notifier::new(None))
    }

    /// Hands `event` to the main thread, from any thread. With no notifier set up, or once the app
    /// is gone, the event is dropped and the first drop is logged.
    pub fn send(&self, event: Event) {
        let sent = self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.unbounded_send(Delivery { event }).is_ok());
        if !sent && !self.drop_logged.swap(true, Ordering::SeqCst) {
            #[cfg(test)]
            self.drop_log_lines.fetch_add(1, Ordering::SeqCst);
            log::warn!("notifications: the notifier is not running; dropping events from this handle");
        }
    }

    /// Whether nothing drains this handle's events any more.
    #[cfg(test)]
    fn is_closed(&self) -> bool {
        self.sender.as_ref().is_none_or(|sender| sender.is_closed())
    }

    /// How many lines this handle logged about dropped events.
    #[cfg(test)]
    fn drop_log_lines(&self) -> usize {
        self.drop_log_lines.load(Ordering::SeqCst)
    }
}

/// The app's handle, and what ends the task that drains it when the app drops.
struct NotifierChannel {
    notifier: Notifier,
    _stop: oneshot::Sender<()>,
}

impl Global for NotifierChannel {}

impl Drop for NotifierChannel {
    fn drop(&mut self) {
        eprintln!("DEBUG channel dropped");
    }
}

/// Starts the task that takes each sent event, in arrival order, through [`notify`] on the main
/// thread. It ends when the app drops, even while background threads still hold handles.
fn notifier_channel(cx: &mut App) -> NotifierChannel {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<Delivery>();
    let (stop_sender, mut stop) = oneshot::channel::<()>();
    cx.spawn(async move |cx| {
        loop {
            let delivery = futures::select_biased! {
                _ = stop => None,
                delivery = receiver.next() => delivery,
            };
            let Some(delivery) = delivery else {
                eprintln!("DEBUG task ends");
                break;
            };
            eprintln!("DEBUG delivery");
            cx.update(|cx| notify(delivery.event, cx));
        }
    })
    .detach();
    NotifierChannel {
        notifier: Notifier::new(Some(sender)),
        _stop: stop_sender,
    }
}

struct PresenceProvider(Box<dyn Fn(&App) -> Presence>);

impl Global for PresenceProvider {}

struct Forwarder(Rc<dyn Fn(Event, &mut App)>);

impl Global for Forwarder {}

/// The outcome of the newest test notification: `reason` is `None` when it was delivered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastTest {
    pub seq: u64,
    pub reason: Option<String>,
}

impl Global for LastTest {}

impl LastTest {
    pub fn get(cx: &App) -> Option<&LastTest> {
        cx.try_global::<LastTest>()
    }
}

type TargetOpener = Rc<dyn Fn(&Target, &mut App) -> bool>;

/// What opens a notification's target when the user clicks it.
#[derive(Default)]
pub struct TargetOpeners(Vec<TargetOpener>);

impl Global for TargetOpeners {}

impl TargetOpeners {
    /// Adds `opener`, which returns true when it opened the target.
    pub fn register(opener: impl Fn(&Target, &mut App) -> bool + 'static, cx: &mut App) {
        cx.default_global::<TargetOpeners>().0.push(Rc::new(opener));
    }
}

struct Echo(Rc<dyn Fn(&str, &mut App)>);

impl Global for Echo {}

/// Says how a line reaches the user's echo area.
pub fn set_echo(cx: &mut App, echo: Box<dyn Fn(&str, &mut App)>) {
    cx.set_global(Echo(Rc::from(echo)));
}

/// Writes `line` to the echo area, or the log when none is set.
fn echo(line: &str, cx: &mut App) {
    match cx.try_global::<Echo>().map(|echo| echo.0.clone()) {
        Some(echo) => echo(line, cx),
        None => log::info!("{line}"),
    }
}

/// Brings the app and its front window forward.
fn activate_front_window(cx: &mut App) {
    cx.activate(true);
    let front = cx
        .window_stack()
        .and_then(|stack| stack.first().copied())
        .or_else(|| cx.active_window())
        .or_else(|| cx.windows().last().copied());
    if let Some(window) = front {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
}

/// Activates the app and its front window, then opens `target` with the first opener that takes
/// it. When none does, an echo line says so and this returns false.
pub fn open_target(target: &Target, cx: &mut App) -> bool {
    activate_front_window(cx);
    let openers = cx
        .try_global::<TargetOpeners>()
        .map(|openers| openers.0.clone())
        .unwrap_or_default();
    if openers.iter().any(|opener| opener(target, cx)) {
        return true;
    }
    echo(&format!("Nothing opens {}", target.url()), cx);
    false
}

/// Sets up the notifier with the system's clock and the platform's sink at the head of the
/// command chain. A click on a notification reaches the main thread through a channel.
pub fn init(cx: &mut App) {
    let runner = sinks::process_runner();
    let on_click = click_channel(runner, cx);
    init_with(
        Arc::new(SystemClock::new()),
        sinks::default_sink(on_click),
        cx,
    );
}

/// The callback a sink calls, on any thread, with the target of a clicked notification; each
/// click is handled on the main thread by [`handle_click`].
fn click_channel(
    runner: Arc<dyn CommandRunner>,
    cx: &mut App,
) -> Arc<dyn Fn(Target) + Send + Sync> {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<Target>();
    cx.spawn(async move |cx| {
        while let Some(target) = receiver.next().await {
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bongos"));
            let exe = click::gui_binary(&exe, system_opener(), |path| path.is_file());
            let runner = runner.clone();
            cx.update(|cx| handle_click(target, runner, exe, cx));
        }
    })
    .detach();
    Arc::new(move |target| {
        sender.unbounded_send(target).ok();
    })
}

/// A click on a notification for `target`. A window opens it itself; a host or detached process
/// starts the app with the target's URL (or the system's opener) off the main thread.
pub(crate) fn handle_click(
    target: Target,
    runner: Arc<dyn CommandRunner>,
    exe: PathBuf,
    cx: &mut App,
) {
    match presence(cx) {
        Presence::Window { .. } => {
            open_target(&target, cx);
        }
        Presence::Host { .. } | Presence::Detached => {
            cx.background_spawn(async move {
                host_click(&runner, &exe, system_opener(), &target);
            })
            .detach();
        }
    }
}

fn register_actions(cx: &mut App) {
    cx.on_action(|_: &SendTest, cx| {
        let sent = send_test(cx);
        cx.spawn(async move |cx| {
            let line = match sent.await {
                Ok(()) => "Test notification sent".to_string(),
                Err(undelivered) => undelivered.reason(),
            };
            cx.update(|cx| echo(&line, cx));
        })
        .detach();
    });
    cx.on_action(|_: &Toggle, cx| toggle(cx));
}

/// Flips `notifications.enabled` in the user's settings file and, once the file is written, says
/// which way it went; a failed write says so instead.
fn toggle(cx: &mut App) {
    let now_on = !policy(cx).enabled;
    let written =
        update_settings_file_with_completion(<dyn Fs>::global(cx), cx, move |content, _| {
            content.notifications.get_or_insert_default().enabled = Some(now_on);
        });
    cx.spawn(async move |cx| {
        let line = match written.await {
            Ok(Ok(())) if now_on => "Notifications on".to_string(),
            Ok(Ok(())) => "Notifications off".to_string(),
            Ok(Err(error)) => format!("Could not save notification settings: {error}"),
            Err(_) => "Could not save notification settings".to_string(),
        };
        cx.update(|cx| echo(&line, cx));
    })
    .detach();
}

/// Sets up the notifier with the given clock and sink, and the [`Notifier`] handle that background
/// threads send through.
pub fn init_with(clock: Arc<dyn Clock>, sink: Arc<dyn NotificationSink>, cx: &mut App) {
    register_actions(cx);
    let channel = notifier_channel(cx);
    cx.set_global(channel);
    cx.set_global(NotifierState {
        start: clock.monotonic(),
        clock,
        sink,
        dedupe: Dedupe::new(),
        burst: Burst::new(),
        timers: HashMap::new(),
        failure_logged: Arc::default(),
        last_test_seq: 0,
    });
}

/// Says where this process sits relative to the user's windows.
pub fn set_presence_provider(cx: &mut App, provider: Box<dyn Fn(&App) -> Presence>) {
    cx.set_global(PresenceProvider(provider));
}

/// Says how an event reaches the windows when this process forwards it.
pub fn set_forwarder(cx: &mut App, forwarder: Box<dyn Fn(Event, &mut App)>) {
    cx.set_global(Forwarder(Rc::from(forwarder)));
}

/// The settings' policy; with no settings registered every notification is off.
fn policy(cx: &App) -> Policy {
    NotificationSettings::try_get(cx)
        .map(|settings| settings.policy.clone())
        .unwrap_or_default()
}

/// Where this process sits; `Detached` until a provider is set.
pub fn presence(cx: &App) -> Presence {
    cx.try_global::<PresenceProvider>()
        .map_or(Presence::Detached, |provider| (provider.0)(cx))
}

/// Whether events of `source` may notify: the master switch and the source's own switch.
pub fn enabled(source: Source, cx: &App) -> bool {
    let policy = policy(cx);
    policy.enabled
        && match source {
            Source::Inbox => policy.inbox,
            Source::LaneGates => policy.lane_gates,
            Source::Runs => policy.runs,
        }
}

/// Something happened in this process that may deserve a notification.
pub fn notify(event: Event, cx: &mut App) {
    let presence = presence(cx);
    route(event, presence, cx);
}

/// An event forwarded from the engine host: this window applies its own focus rule.
pub fn receive_forwarded(event: Event, cx: &mut App) {
    let focused = matches!(presence(cx), Presence::Window { focused: true });
    route(event, Presence::Window { focused }, cx);
}

fn route(event: Event, presence: Presence, cx: &mut App) {
    match decide(&policy(cx), &event, presence) {
        Decision::Drop(why) => {
            log::debug!("notifications: dropped {} ({why:?})", event.key);
        }
        Decision::Forward => match cx.try_global::<Forwarder>().map(|f| f.0.clone()) {
            Some(forward) => forward(event, cx),
            None => accept(event, cx),
        },
        Decision::Deliver => accept(event, cx),
    }
}

/// Takes a fresh event into its source's burst, opening the burst's timer if it has none.
fn accept(event: Event, cx: &mut App) {
    if !cx.has_global::<NotifierState>() {
        return;
    }
    cx.update_global::<NotifierState, _>(|notifier, cx| {
        let now = notifier.elapsed();
        if !notifier.dedupe.check(&event.key, now) {
            return;
        }
        let source = event.source;
        notifier.burst.push(event, now);
        notifier
            .timers
            .entry(source)
            .or_insert_with(|| start_timer(source, BURST_WINDOW, cx));
    });
}

fn start_timer(source: Source, after: Duration, cx: &mut App) -> Task<()> {
    let timer = cx.background_executor().timer(after);
    cx.spawn(async move |cx| {
        timer.await;
        cx.update(|cx| flush(source, cx));
    })
}

/// The timer of `source` fired: every burst that is due becomes one notification.
fn flush(source: Source, cx: &mut App) {
    if !cx.has_global::<NotifierState>() {
        return;
    }
    let policy = policy(cx);
    let due = cx.update_global::<NotifierState, _>(|notifier, cx| {
        // This runs inside the timer's own task, which must finish rather than be dropped.
        if let Some(timer) = notifier.timers.remove(&source) {
            timer.detach();
        }
        let now = notifier.elapsed();
        let due = notifier.burst.due(now, policy.sound);
        for closed in &due {
            notifier.timers.remove(&closed.source());
        }
        if !due.iter().any(|n| n.source() == source)
            && let Some(deadline) = notifier.burst.next_deadline()
            && deadline > now
        {
            let timer = start_timer(source, deadline - now, cx);
            notifier.timers.insert(source, timer);
        }
        due
    });
    if !policy.enabled {
        return;
    }
    for notification in due {
        deliver(notification, cx);
    }
}

fn deliver(notification: Notification, cx: &mut App) {
    let Some(notifier) = cx.try_global::<NotifierState>() else {
        return;
    };
    let sink = notifier.sink.clone();
    let failure_logged = notifier.failure_logged.clone();
    cx.background_spawn(async move {
        match sink.deliver(&notification) {
            Ok(()) => failure_logged.store(false, Ordering::SeqCst),
            Err(undelivered) => {
                if !failure_logged.swap(true, Ordering::SeqCst) {
                    log::warn!("notifications: not delivered: {undelivered}");
                }
            }
        }
    })
    .detach();
}

/// Sends the test notification, skipping the source switches, focus, dedupe and bursts; it
/// needs only the master switch. The outcome also lands in [`LastTest`].
pub fn send_test(cx: &mut App) -> Task<Result<(), Undelivered>> {
    if !cx.has_global::<NotifierState>() {
        return Task::ready(Err(Undelivered::Off));
    }
    let notifier = cx.global_mut::<NotifierState>();
    notifier.last_test_seq += 1;
    let seq = notifier.last_test_seq;
    let sink = notifier.sink.clone();
    if !policy(cx).enabled {
        record_test(seq, Some(Undelivered::Off.reason()), cx);
        return Task::ready(Err(Undelivered::Off));
    }
    let delivery = cx.background_spawn(async move { sink.deliver_noted(&Notification::test()) });
    cx.spawn(async move |cx| {
        let result = delivery.await;
        let reason = match &result {
            Ok(None) => None,
            Ok(Some(note)) => Some(format!("Delivered by a fallback. {}", note.reason())),
            Err(undelivered) => Some(undelivered.reason()),
        };
        cx.update(|cx| record_test(seq, reason, cx));
        result.map(|_| ())
    })
}

/// Records a test's outcome unless a newer test already reported.
fn record_test(seq: u64, reason: Option<String>, cx: &mut App) {
    if LastTest::get(cx).is_some_and(|last| last.seq > seq) {
        return;
    }
    cx.set_global(LastTest { seq, reason });
}

#[cfg(test)]
#[path = "bongos_notify_tests.rs"]
mod notifier_tests;
