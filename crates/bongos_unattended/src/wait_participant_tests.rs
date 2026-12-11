//! The writer participant's timers: started in the writer, stopped at a drain (with the recheck
//! in flight awaited and a running cleanup hook cancelled), started in the next writer, and
//! restarted by an undrain, with no recheck run twice. The probes are recording fakes; time is the
//! test executor's clock, moved by hand, so nothing sleeps.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use bongos_engine_host::{MOVING_REFUSAL, WriterParticipants};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::participant::{Asked, ProbeTarget, UnattendedParticipant, WaitProbes};
use crate::{UnattendedRunsSettings, register_participant};

const PROJECT: &str = "project-1";
const INTERVAL: Duration = Duration::from_secs(60);

/// Probes that record each recheck as `<process> <target> <asked>` in a log shared by every
/// process of a test. While `hold` is on, a recheck stays in flight until [`FakeProbes::release`].
pub(crate) struct FakeProbes {
    process: &'static str,
    log: Rc<RefCell<Vec<String>>>,
    open: RefCell<Vec<ProbeTarget>>,
    /// How many times the open waits were read.
    reads: Cell<usize>,
    hold: Cell<bool>,
    held: RefCell<Vec<oneshot::Sender<()>>>,
}

impl FakeProbes {
    pub(crate) fn new(
        process: &'static str,
        log: &Rc<RefCell<Vec<String>>>,
        open: &[ProbeTarget],
    ) -> Rc<Self> {
        Rc::new(Self {
            process,
            log: log.clone(),
            open: RefCell::new(open.to_vec()),
            reads: Cell::new(0),
            hold: Cell::new(false),
            held: RefCell::default(),
        })
    }

    fn release(&self) {
        for held in self.held.borrow_mut().drain(..) {
            held.send(()).ok();
        }
    }
}

impl WaitProbes for FakeProbes {
    fn open_waits(&self, _project: &str, _cx: &mut App) -> Vec<ProbeTarget> {
        self.reads.set(self.reads.get() + 1);
        self.open.borrow().clone()
    }

    fn recheck(
        &self,
        _project: &str,
        target: &ProbeTarget,
        asked: Asked,
        cx: &mut App,
    ) -> Result<Task<()>, String> {
        self.log
            .borrow_mut()
            .push(format!("{} {target} {asked:?}", self.process));
        if !self.hold.get() {
            return Ok(Task::ready(()));
        }
        let (sender, receiver) = oneshot::channel();
        self.held.borrow_mut().push(sender);
        Ok(cx.background_spawn(async move {
            receiver.await.ok();
        }))
    }

    fn status(&self, _project: &str, target: &ProbeTarget, _cx: &mut App) -> String {
        format!("{} rechecked {target}", self.process)
    }
}

/// Settings with `unattended_runs.enabled` on.
pub(crate) fn enable(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        UnattendedRunsSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

fn participant(probes: &Rc<FakeProbes>, cx: &mut TestAppContext) -> UnattendedParticipant {
    let participant = UnattendedParticipant::new(probes.clone(), INTERVAL);
    cx.update(|cx| register_participant(participant.clone(), cx));
    participant
}

fn waits() -> Vec<ProbeTarget> {
    vec![
        ProbeTarget::Run("run-1".to_string()),
        ProbeTarget::Lane("build-1".to_string()),
    ]
}

fn tick(cx: &mut TestAppContext) {
    cx.executor().advance_clock(INTERVAL);
    cx.run_until_parked();
}

fn taken(log: &Rc<RefCell<Vec<String>>>) -> Vec<String> {
    std::mem::take(&mut *log.borrow_mut())
}

fn rechecks(process: &str) -> Vec<String> {
    vec![
        format!("{process} run run-1 Timer"),
        format!("{process} lane build-1 Timer"),
    ]
}

// A handover: the window's timer rechecks every open wait once a tick; at the drain a recheck is
// in flight and a cleanup hook runs: the hook is cancelled (recorded as a try not counted) and the
// drain resolves only once the recheck is recorded. From then on the window rechecks nothing,
// and the host, started, rechecks each wait once a tick: no recheck runs twice.
#[gpui::test]
async fn a_handover_stops_every_timer_in_the_window_and_starts_them_in_the_host(
    cx: &mut TestAppContext,
    host_cx: &mut TestAppContext,
) {
    enable(cx);
    enable(host_cx);
    let log = Rc::new(RefCell::new(Vec::new()));
    let window_probes = FakeProbes::new("window", &log, &waits());
    let host_probes = FakeProbes::new("host", &log, &waits());
    let window = participant(&window_probes, cx);
    let host = participant(&host_probes, host_cx);

    cx.update(|cx| WriterParticipants::started(PROJECT, cx));
    tick(cx);
    assert_eq!(taken(&log), rechecks("window"));

    window_probes.hold.set(true);
    tick(cx);
    assert_eq!(taken(&log), rechecks("window"), "in flight");
    let cancelled = Rc::new(Cell::new(0));
    let counted = cancelled.clone();
    cx.update(|cx| {
        window.run_cleanup(
            PROJECT,
            cx.background_spawn(futures::future::pending::<()>()),
            Box::new(move |_| counted.set(counted.get() + 1)),
            cx,
        )
    })
    .unwrap();

    let drained = Rc::new(Cell::new(false));
    let draining = cx.update(|cx| WriterParticipants::drain(PROJECT, cx));
    let done = drained.clone();
    cx.foreground_executor()
        .spawn(async move {
            draining.await;
            done.set(true);
        })
        .detach();
    cx.run_until_parked();
    assert_eq!(cancelled.get(), 1, "the cleanup hook was cancelled once");
    assert!(!drained.get(), "the drain awaits the recheck in flight");
    assert!(!window.is_running(PROJECT));
    tick(cx);
    assert!(taken(&log).is_empty(), "no tick after the drain");

    window_probes.release();
    cx.run_until_parked();
    assert!(drained.get());

    host_cx.update(|cx| WriterParticipants::started(PROJECT, cx));
    for _ in 0..3 {
        tick(cx);
        assert_eq!(taken(&log), rechecks("host"), "the host alone rechecks");
    }
    assert!(host.is_running(PROJECT));
    assert_eq!(window.running_projects(), Vec::<String>::new());
    assert_eq!(cancelled.get(), 1);
}

// A take-back: after a drain, `undrain` and the `started` that follows it restart one timer, not
// two; a second `started` changes nothing.
#[gpui::test]
async fn an_undrain_restarts_the_timers_once(cx: &mut TestAppContext) {
    enable(cx);
    let log = Rc::new(RefCell::new(Vec::new()));
    let probes = FakeProbes::new("window", &log, &waits());
    let window = participant(&probes, cx);

    cx.update(|cx| {
        WriterParticipants::started(PROJECT, cx);
        WriterParticipants::started(PROJECT, cx);
    });
    tick(cx);
    assert_eq!(taken(&log), rechecks("window"));

    let drained = cx.update(|cx| WriterParticipants::drain(PROJECT, cx));
    drained.await;
    tick(cx);
    assert!(taken(&log).is_empty());
    let refused = cx
        .update(|cx| window.probe_now(PROJECT, ProbeTarget::Run("run-1".to_string()), cx))
        .await
        .unwrap_err();
    assert_eq!(refused.to_string(), MOVING_REFUSAL);
    assert!(taken(&log).is_empty(), "a drained writer probes nothing");

    cx.update(|cx| {
        WriterParticipants::undrain(PROJECT, cx);
        WriterParticipants::started(PROJECT, cx);
    });
    tick(cx);
    assert_eq!(taken(&log), rechecks("window"));
    assert!(window.is_running(PROJECT));
}

// With no open wait a tick reads the waits and rechecks nothing; a process never started (a
// client window) reads nothing at all.
#[gpui::test]
async fn with_no_open_wait_the_timer_rechecks_nothing(
    cx: &mut TestAppContext,
    client_cx: &mut TestAppContext,
) {
    enable(cx);
    enable(client_cx);
    let log = Rc::new(RefCell::new(Vec::new()));
    let probes = FakeProbes::new("writer", &log, &[]);
    let client_probes = FakeProbes::new("client", &log, &waits());
    participant(&probes, cx);
    let client = participant(&client_probes, client_cx);

    cx.update(|cx| WriterParticipants::started(PROJECT, cx));
    tick(cx);
    tick(cx);
    assert_eq!(probes.reads.get(), 2);
    assert!(log.borrow().is_empty());
    assert_eq!(client_probes.reads.get(), 0, "a client runs no timer");
    assert!(!client.is_running(PROJECT));
}

// A probe now that finds a recheck of the same wait in flight waits for it instead of running a
// second one, then says what the probe found.
#[gpui::test]
async fn probe_now_joins_a_recheck_in_flight(cx: &mut TestAppContext) {
    enable(cx);
    let log = Rc::new(RefCell::new(Vec::new()));
    let probes = FakeProbes::new("writer", &log, &waits());
    let writer = participant(&probes, cx);
    cx.update(|cx| WriterParticipants::started(PROJECT, cx));
    probes.hold.set(true);
    tick(cx);
    assert_eq!(taken(&log), rechecks("writer"));

    let probing =
        cx.update(|cx| writer.probe_now(PROJECT, ProbeTarget::Run("run-1".to_string()), cx));
    cx.run_until_parked();
    assert!(taken(&log).is_empty(), "no second recheck of run-1");
    probes.release();
    assert_eq!(probing.await.unwrap(), "writer rechecked run run-1");

    probes.hold.set(false);
    let again = cx
        .update(|cx| writer.probe_now(PROJECT, ProbeTarget::Trigger("nightly".to_string()), cx))
        .await
        .unwrap();
    assert_eq!(again, "writer rechecked trigger nightly");
    assert_eq!(taken(&log), ["writer trigger nightly Command"]);
}
