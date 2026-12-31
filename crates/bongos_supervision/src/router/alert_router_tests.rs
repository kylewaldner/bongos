//! The alert router with fake seams, a fake state store, temp folders and an injected clock.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_project_repo::{Location, StateApplyHooks, StateStore};
use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::router::{
    AlertRow, AlertState, MuteRow, RoutedTo, WakeMode, alert_key, mute_key, synthetic_alert_key,
};
use bongos_supervision_model::router_delivery::{SILENCE_KEY, format_time};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};
use bongos_notify::Notifier;
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::core::heal_error::HealError;
use crate::router::alert_router::{Router, RouterConfig, RouterSeams, notices_path};
use crate::desktop_notify_tests::{Recorded, inbox_on, recording, settle, setup};
use crate::router::notices::PersonRoute;
use crate::router::router_seams::{InboxAlert, InboxSink};
use crate::router::router_store::{
    RouterCommit, RouterRows, RouterStore, StateWriterStore, StoredOffset,
};
use crate::router::toast_tracker::ToastTracker;
use crate::test_support::FakeProject;
use crate::watch::watcher_host::HostPaths;

const T0: Timestamp = 1_800_000_000_000;
const MINUTE: Timestamp = 60_000;
const HEARTBEAT_MINUTES: u64 = 10;
const DEBOUNCE_SECONDS: u64 = 30;
/// The silence limit in milliseconds.
const LIMIT: Timestamp = HEARTBEAT_MINUTES as i64 * MINUTE + DEBOUNCE_SECONDS as i64 * 1000;

#[derive(Default)]
struct FakeStore {
    rows: Mutex<RouterRows>,
    fail_next: Mutex<bool>,
    commits: Mutex<usize>,
}

impl RouterStore for FakeStore {
    fn load(&self) -> Result<RouterRows, HealError> {
        Ok(self.rows.lock().unwrap().clone())
    }

    fn commit(&self, commit: &RouterCommit) -> Result<(), HealError> {
        if std::mem::take(&mut *self.fail_next.lock().unwrap()) {
            return Err(HealError::Failed(anyhow::anyhow!("the transaction failed")));
        }
        *self.commits.lock().unwrap() += 1;
        let mut rows = self.rows.lock().unwrap();
        for key in &commit.deletes {
            rows.alerts.retain(|(existing, _)| existing != key);
        }
        for (key, row) in &commit.puts {
            rows.alerts.retain(|(existing, _)| existing != key);
            rows.alerts.push((key.clone(), row.clone()));
        }
        if let Some(wake) = commit.wake {
            rows.wake = Some(wake);
        }
        if let Some(offset) = commit.offset {
            rows.offset = Some(offset);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Recorder {
    inbox: Mutex<Vec<InboxAlert>>,
    /// Inbox deliveries to refuse before the next one succeeds.
    refuse: Mutex<u32>,
}

impl InboxSink for Recorder {
    fn deliver(&self, _project: &str, item: &InboxAlert) -> Result<(), HealError> {
        let mut refuse = self.refuse.lock().unwrap();
        if *refuse > 0 {
            *refuse -= 1;
            return Err(HealError::InboxDelivery(std::io::Error::other(
                "the inbox cannot be written",
            )));
        }
        self.inbox.lock().unwrap().push(item.clone());
        Ok(())
    }
}

struct Fixture {
    _root: TempDir,
    state_dir: PathBuf,
    store: Arc<FakeStore>,
    recorder: Arc<Recorder>,
    project: Arc<FakeProject>,
    notifier: Notifier,
    /// What the notifier took in; empty when it delivers to a fake sink instead.
    desktop: Recorded,
}

impl Fixture {
    /// A fixture whose desktop notices are recorded as they reach the notifier.
    fn new(cx: &mut TestAppContext) -> Self {
        let (notifier, desktop) = recording(cx);
        Self::over(notifier, desktop)
    }

    fn over(notifier: Notifier, desktop: Recorded) -> Self {
        let root = TempDir::new().unwrap();
        let state_dir = root.path().join("state");
        std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
        Self {
            _root: root,
            state_dir,
            store: Arc::new(FakeStore::default()),
            recorder: Arc::new(Recorder::default()),
            project: Arc::new(FakeProject::default()),
            notifier,
            desktop,
        }
    }

    /// The body of each desktop notice sent so far.
    fn desktop(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.desktop.bodies(cx)
    }

    /// The kind and inbox item key of each desktop notice sent so far.
    fn desktop_keys(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
        self.desktop
            .events(cx)
            .into_iter()
            .map(|event| {
                let key = event.key.strip_prefix("inbox:").unwrap_or(&event.key);
                (event.kind.clone().unwrap_or_default(), key.to_string())
            })
            .collect()
    }

    /// The router of a process with no window.
    fn router(&self, wake: WakeMode) -> (Router, u64) {
        self.router_in(wake, false)
    }

    /// The router of a process that is a window (`window`) or not.
    fn router_in(&self, wake: WakeMode, window: bool) -> (Router, u64) {
        let recorder = self.recorder.clone();
        let mut router = Router::new(
            &self.state_dir,
            RouterConfig {
                project: "p1".into(),
                heartbeat_minutes: HEARTBEAT_MINUTES,
                debounce_seconds: DEBOUNCE_SECONDS,
                repeat_minutes: 30,
                retention_days: 7,
                initial_wake: wake,
            },
            RouterSeams {
                project: self.project.clone(),
                person: PersonRoute::new(window, Some(recorder), self.notifier.clone()),
            },
        );
        router.set_store(Some(self.store.clone()));
        let epoch = router.open();
        (router, epoch)
    }

    fn alerts_path(&self) -> PathBuf {
        HostPaths::new(&self.state_dir).alerts()
    }

    fn append(&self, line: &AlertLine) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.alerts_path())
            .unwrap();
        writeln!(file, "{}", line.to_json()).unwrap();
    }

    fn write_host_json(&self, last_pass: Timestamp) {
        let text = format!(
            "{{\"pid\":1,\"start_time\":1,\"last_pass\":{last_pass},\"bongos_version\":\"t\"}}"
        );
        std::fs::write(HostPaths::new(&self.state_dir).host_json(), text).unwrap();
    }

    fn notices(&self) -> String {
        std::fs::read_to_string(notices_path(&self.state_dir)).unwrap_or_default()
    }

    fn row(&self, key: &str) -> Option<AlertRow> {
        self.store
            .rows
            .lock()
            .unwrap()
            .alerts
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, row)| row.clone())
    }

    fn offset(&self) -> Option<StoredOffset> {
        self.store.rows.lock().unwrap().offset
    }
}

fn line(seq: u64, to: To, target: Target, text: &str) -> AlertLine {
    AlertLine {
        schema: ALERT_SCHEMA.into(),
        seq,
        at: T0 + seq as i64,
        watcher: "stall".into(),
        kind: Severity::Alert,
        key: format!("stall:{seq}"),
        target,
        severity: Severity::Alert,
        to,
        text: text.into(),
        late: false,
        again: false,
        notified: false,
    }
}

fn person_line(seq: u64) -> AlertLine {
    line(seq, To::Person, Target::Project, &format!("alert {seq}"))
}

#[gpui::test]
fn a_silent_watcher_host_raises_one_person_alert_at_the_limit(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write_host_json(T0);
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);

    let none = router.pass(epoch, T0 + LIMIT - 1, true).unwrap();
    assert!(none.is_empty());
    assert!(fixture.row(&synthetic_alert_key(1)).is_none());

    let routed = router.pass(epoch, T0 + LIMIT + 1, true).unwrap();
    assert_eq!(routed.len(), 1);
    let row = fixture.row(&synthetic_alert_key(1)).expect("the alert row");
    assert_eq!(row.line.key, SILENCE_KEY);
    assert_eq!(row.line.watcher, "watcher-host");
    assert_eq!(row.line.to, To::Person);
    assert_eq!(row.state, AlertState::Woke);
    assert_eq!(row.routed_to, RoutedTo::Person);
    assert!(fixture.notices().contains(&format_time(T0)));
    assert!(fixture.notices().contains(SILENCE_KEY));
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 1);

    // Still silent a minute later: a repeat, recorded nowhere and delivered to nobody.
    let again = router.pass(epoch, T0 + LIMIT + MINUTE, true).unwrap();
    assert!(again.is_empty());
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 1);
}

#[gpui::test]
fn no_silence_alert_without_live_work(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.write_host_json(T0);
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    assert!(
        router
            .pass(epoch, T0 + 10 * LIMIT, false)
            .unwrap()
            .is_empty()
    );
}

#[gpui::test]
fn jobs_mode_sends_one_notice_per_finished_job(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let (mut router, epoch) = fixture.router(WakeMode::Jobs);
    router.job_ended("j1", "job one finished", T0);
    router.job_ended("j2", "job two finished", T0 + 1);
    router.job_ended("j1", "job one finished", T0);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 2);

    // A replay of the same job, in this router and in the one that takes over.
    router.job_ended("j1", "job one finished", T0);
    router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    let (mut second, second_epoch) = fixture.router(WakeMode::Jobs);
    second.job_ended("j2", "job two finished", T0 + 1);
    second.pass(second_epoch, T0 + 3 * MINUTE, false).unwrap();
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 2);
    assert_eq!(fixture.desktop(cx).len(), 2);

    // A window attached since before the notices toasts both.
    let rows = fixture.store.rows.lock().unwrap().alerts.clone();
    let mut tracker = ToastTracker::attach(&[]);
    let toasts = tracker.feed(&rows);
    let texts: Vec<&str> = toasts.iter().map(|toast| toast.text.as_str()).collect();
    assert_eq!(texts, vec!["job one finished", "job two finished"]);
}

#[gpui::test]
fn alerts_to_the_person_are_only_recorded_in_jobs_mode(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router(WakeMode::Jobs);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    let row = fixture.row(&alert_key(1)).unwrap();
    assert_eq!(row.state, AlertState::Shown);
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());
    assert_eq!(
        fixture.store.rows.lock().unwrap().wake,
        Some(WakeMode::Jobs)
    );
}

fn woke_person_row(seq: u64, state: AlertState) -> (String, AlertRow) {
    (
        alert_key(seq),
        AlertRow {
            line: person_line(seq),
            state,
            routed_to: RoutedTo::Person,
            at: T0,
        },
    )
}

#[test]
fn a_client_window_toasts_a_new_woke_person_row_only() {
    let attach = vec![woke_person_row(1, AlertState::Woke)];
    let mut tracker = ToastTracker::attach(&attach);
    assert!(ToastTracker::concerns(&["supervision".to_string()]));
    assert!(!ToastTracker::concerns(&["heal".to_string()]));

    // The attach-time row is not shown again; a muted and an again row are not shown at all.
    let rows = vec![
        woke_person_row(1, AlertState::Woke),
        woke_person_row(2, AlertState::Again),
        woke_person_row(3, AlertState::Muted { heal_id: None }),
        woke_person_row(4, AlertState::Woke),
    ];
    let toasts = tracker.feed(&rows);
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].key, alert_key(4));
    assert_eq!(toasts[0].text, "alert 4");
    // Fed again, nothing is new.
    assert!(tracker.feed(&rows).is_empty());

    // A router-made alert has its own numbering.
    let mut synthetic = woke_person_row(1, AlertState::Woke);
    synthetic.0 = synthetic_alert_key(1);
    let mut rows = rows;
    rows.push(synthetic);
    assert_eq!(tracker.feed(&rows).len(), 1);
}

#[gpui::test]
fn a_failed_transaction_changes_nothing_and_the_rerun_routes_once(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    fixture.append(&person_line(2));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);

    *fixture.store.fail_next.lock().unwrap() = true;
    assert!(router.pass(epoch, T0 + MINUTE, false).is_err());
    assert_eq!(fixture.offset(), None);
    assert!(fixture.store.rows.lock().unwrap().alerts.is_empty());
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());

    let routed = router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(routed.len(), 2);
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 2);
    let offset = fixture.offset().unwrap();
    assert_eq!(offset.seq, 2);
    assert_eq!(
        offset.offset,
        std::fs::metadata(fixture.alerts_path()).unwrap().len()
    );

    assert!(
        router
            .pass(epoch, T0 + 3 * MINUTE, false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 2);
}

#[gpui::test]
fn a_new_writer_continues_from_the_stored_offset(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut first, first_epoch) = fixture.router(WakeMode::Alerts);
    first.pass(first_epoch, T0 + MINUTE, false).unwrap();

    fixture.append(&person_line(2));
    let (mut second, second_epoch) = fixture.router(WakeMode::Alerts);
    let routed = second.pass(second_epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(routed.len(), 1);
    assert_eq!(routed[0].key, alert_key(2));
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 2);
}

#[gpui::test]
fn a_pass_of_a_stopped_router_routes_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.seal();
    assert!(router.pass(epoch, T0, false).unwrap().is_empty());
    assert_eq!(fixture.offset(), None);
}

#[gpui::test]
fn a_cut_alert_log_is_read_again_without_routing_anything_twice(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    for seq in 1..=3 {
        fixture.append(&person_line(seq));
    }
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();

    // The watcher host cut the routed prefix, keeping the last routed line, and appended one.
    std::fs::write(
        fixture.alerts_path(),
        format!("{}\n", person_line(3).to_json()),
    )
    .unwrap();
    fixture.append(&person_line(4));
    let routed = router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(routed.len(), 1);
    assert_eq!(routed[0].key, alert_key(4));
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 4);
}

#[gpui::test]
fn a_healer_alert_is_only_shown_when_healing_is_off(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&line(1, To::Healer, Target::Run("r1".into()), "stalled"));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(fixture.row(&alert_key(1)).unwrap().state, AlertState::Shown);
    assert!(fixture.project.healer_alerts().is_empty());

    fixture.project.set(|answers| answers.healing_on = true);
    fixture.append(&line(
        2,
        To::Healer,
        Target::Run("r1".into()),
        "stalled again",
    ));
    router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(fixture.project.healer_alerts(), vec!["stall:2".to_string()]);
    assert_eq!(
        fixture.row(&alert_key(2)).unwrap().routed_to,
        RoutedTo::Healer
    );
}

#[gpui::test]
fn an_environment_alert_never_reaches_the_healer(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.project.set(|answers| answers.healing_on = true);
    fixture.append(&line(
        1,
        To::Environment,
        Target::Run("r1".into()),
        "no disk",
    ));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(
        fixture.project.environment_alerts(),
        vec!["stall:1".to_string()]
    );
    assert!(fixture.project.healer_alerts().is_empty());
}

#[gpui::test]
fn a_failed_run_makes_one_halt_alert_for_the_healer(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.project.set(|answers| answers.healing_on = true);
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.run_failed("r9", "build failed", "run r9 failed", T0);
    router.run_failed("r9", "build failed", "run r9 failed", T0);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    router.run_failed("r9", "build failed", "run r9 failed", T0);
    router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(fixture.project.healer_alerts().len(), 1);
}

#[gpui::test]
fn a_rerun_under_the_same_run_id_that_fails_again_alerts_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.project.set(|answers| answers.healing_on = true);
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.run_failed("r9", "build failed", "run r9 failed", T0);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    router.run_failed("r9", "build failed", "run r9 failed again", T0 + 5 * MINUTE);
    router.run_failed("r9", "build failed", "run r9 failed again", T0 + 5 * MINUTE);
    router.pass(epoch, T0 + 6 * MINUTE, false).unwrap();
    assert_eq!(fixture.project.healer_alerts().len(), 2);
    // A replay of either failure adds nothing.
    router.run_failed("r9", "build failed", "run r9 failed", T0);
    router.run_failed("r9", "build failed", "run r9 failed again", T0 + 5 * MINUTE);
    router.pass(epoch, T0 + 7 * MINUTE, false).unwrap();
    assert_eq!(fixture.project.healer_alerts().len(), 2);
}

#[gpui::test]
fn never_mode_records_person_alerts_and_makes_no_job_notices(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router(WakeMode::Never);
    router.job_ended("j1", "job one finished", T0);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(fixture.row(&alert_key(1)).unwrap().state, AlertState::Shown);
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());
    assert!(fixture.row(&synthetic_alert_key(1)).is_none());
    assert_eq!(
        fixture.store.rows.lock().unwrap().wake,
        Some(WakeMode::Never)
    );
}

#[gpui::test]
fn a_cut_with_expired_rows_does_not_route_the_kept_last_line_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    for seq in 1..=3 {
        fixture.append(&person_line(seq));
    }
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 3);

    // The host cut the file down to the last routed line and the retention deleted every row.
    std::fs::write(
        fixture.alerts_path(),
        format!("{}\n", person_line(3).to_json()),
    )
    .unwrap();
    fixture.store.rows.lock().unwrap().alerts.clear();
    fixture.append(&person_line(4));
    let routed = router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(routed.len(), 1);
    assert_eq!(routed[0].key, alert_key(4));
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 4);
}

#[gpui::test]
fn the_seq_of_the_offset_goes_into_its_cell(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    fixture.append(&person_line(2));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    let cell = Arc::new(std::sync::atomic::AtomicU64::new(0));
    router.set_seq_cell(cell.clone());
    router.pass(epoch, T0, false).unwrap();
    assert_eq!(cell.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[gpui::test]
fn a_muted_run_is_recorded_as_muted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture
        .store
        .rows
        .lock()
        .unwrap()
        .mutes
        .insert("r1".to_string());
    fixture.append(&line(1, To::Person, Target::Run("r1".into()), "noisy"));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(
        fixture.row(&alert_key(1)).unwrap().state,
        AlertState::Muted { heal_id: None }
    );
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());
}

#[gpui::test]
fn desktop_only_when_no_client_is_attached_and_notices_are_written_whole(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    // A window process is its own client.
    let (mut router, epoch) = fixture.router_in(WakeMode::Alerts, true);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert!(fixture.desktop(cx).is_empty());
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 1);
    assert!(fixture.notices().contains("alert 1"));

    // The writer moves to a process with no window, which continues from the stored offset.
    drop(router);
    let (mut router, epoch) = fixture.router_in(WakeMode::Alerts, false);
    fixture.append(&person_line(2));
    router.pass(epoch, T0 + 2 * MINUTE, false).unwrap();
    assert_eq!(
        fixture.desktop(cx),
        vec!["alert 2".to_string()]
    );
    let notices = fixture.notices();
    assert!(notices.contains("alert 1") && notices.contains("alert 2"));

    // Rewritten through a temporary file in the same folder, which is gone after the rename.
    let leftovers: Vec<_> = std::fs::read_dir(notices_path(&fixture.state_dir).parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, vec!["notices.md".to_string()]);
}

#[gpui::test]
fn a_desktop_notification_is_keyed_like_its_inbox_item(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(7));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(
        fixture.desktop_keys(cx),
        vec![("supervision-alert".to_string(), "stall:7".to_string())]
    );
    let inbox = fixture.recorder.inbox.lock().unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, "supervision-alert");
    assert!(inbox[0].body.ends_with("(stall:7)"), "{}", inbox[0].body);
}

#[gpui::test]
fn a_line_the_host_already_notified_is_not_delivered_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let mut notified = person_line(1);
    notified.notified = true;
    fixture.append(&notified);
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    assert_eq!(
        fixture.row(&alert_key(1)).unwrap().routed_to,
        RoutedTo::Notified
    );
    assert!(fixture.desktop(cx).is_empty());
}

#[gpui::test]
fn rows_older_than_the_retention_are_deleted_once_a_day(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    router.pass(epoch, T0, false).unwrap();
    assert!(fixture.row(&alert_key(1)).is_some());
    router.pass(epoch, T0 + 8 * 86_400_000, false).unwrap();
    assert!(fixture.row(&alert_key(1)).is_none());
}

#[gpui::test]
fn the_offset_goes_into_the_cell_the_snapshot_reads(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router(WakeMode::Alerts);
    let cell = Arc::new(std::sync::atomic::AtomicU64::new(0));
    router.set_offset_cell(cell.clone());
    router.pass(epoch, T0, false).unwrap();
    assert_eq!(
        cell.load(std::sync::atomic::Ordering::Relaxed),
        std::fs::metadata(fixture.alerts_path()).unwrap().len()
    );
}

fn location(root: &Path) -> Location {
    let folder = root.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

/// The recorded bytes of the alert rows the real store writes: the on-disk format stays pinned.
#[test]
fn the_state_writer_store_writes_alert_rows_as_recorded_bytes() {
    let root = TempDir::new().unwrap();
    let writer = Arc::new(
        StateStore::open_writer_with_hooks(&location(root.path()), &StateApplyHooks::new())
            .unwrap(),
    );
    let store = StateWriterStore(writer.clone());
    store
        .commit(&RouterCommit {
            puts: vec![
                woke_person_row(1, AlertState::Woke),
                woke_person_row(
                    2,
                    AlertState::Muted {
                        heal_id: Some("heal-1".into()),
                    },
                ),
            ],
            ..RouterCommit::default()
        })
        .unwrap();
    let entries = writer
        .read(|read| read.kv("supervision").scan("supervision/"))
        .unwrap();
    let written: Vec<(String, String)> = entries
        .iter()
        .map(|(key, value)| {
            let json = value.get("json").and_then(|json| json.as_str());
            (key.clone(), json.unwrap_or_default().to_string())
        })
        .collect();
    let expected = [
        (
            "supervision/alert/1",
            r#"{"line":{"schema":"watch-alert 1","seq":1,"at":1800000000001,"watcher":"stall","kind":"alert","key":"stall:1","target":"project","severity":"alert","to":"person","text":"alert 1","late":false,"again":false},"state":"woke","routed_to":"person","at":1800000000000}"#,
        ),
        (
            "supervision/alert/2",
            r#"{"line":{"schema":"watch-alert 1","seq":2,"at":1800000000002,"watcher":"stall","kind":"alert","key":"stall:2","target":"project","severity":"alert","to":"person","text":"alert 2","late":false,"again":false},"state":{"muted":{"heal_id":"heal-1"}},"routed_to":"person","at":1800000000000}"#,
        ),
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(key, json)| (key.to_string(), json.to_string()))
        .collect();
    assert_eq!(written, expected);
}

#[test]
fn the_state_writer_store_commits_every_row_in_one_transaction() {
    let root = TempDir::new().unwrap();
    let writer = Arc::new(
        StateStore::open_writer_with_hooks(&location(root.path()), &StateApplyHooks::new())
            .unwrap(),
    );
    let store = StateWriterStore(writer.clone());
    let (key, row) = woke_person_row(5, AlertState::Muted { heal_id: None });
    store
        .commit(&RouterCommit {
            offset: Some(StoredOffset {
                offset: 120,
                seq: 5,
            }),
            puts: vec![(key.clone(), row.clone())],
            wake: Some(WakeMode::Jobs),
            deletes: Vec::new(),
        })
        .unwrap();
    writer
        .transact(|tx| {
            tx.kv("supervision").put(
                &mute_key("r1"),
                crate::router::router_store::mute_value(&MuteRow {
                    by: "me".into(),
                    at: T0,
                }),
            )
        })
        .unwrap();
    let rows = store.load().unwrap();
    assert_eq!(
        rows.offset,
        Some(StoredOffset {
            offset: 120,
            seq: 5
        })
    );
    assert_eq!(rows.alerts, vec![(key.clone(), row)]);
    assert_eq!(rows.wake, Some(WakeMode::Jobs));
    assert_eq!(rows.mutes, BTreeSet::from(["r1".to_string()]));

    store
        .commit(&RouterCommit {
            deletes: vec![key],
            ..RouterCommit::default()
        })
        .unwrap();
    assert!(store.load().unwrap().alerts.is_empty());
}

#[test]
fn the_wake_setting_names_three_policies() {
    use crate::supervision_settings::Wake;
    assert_eq!(Wake::parse("alerts"), Wake::Alerts);
    assert_eq!(Wake::parse(" Jobs "), Wake::Jobs);
    assert_eq!(Wake::parse("never"), Wake::Never);
    assert_eq!(Wake::parse("other"), Wake::Alerts);
}

/// One person alert routed by a process that is a window (`window`) or not, over the app's
/// notifier with a fake sink; the fixture and what the sink was given.
fn one_person_alert(
    window: bool,
    refuse_inbox: u32,
    cx: &mut TestAppContext,
) -> (Fixture, Vec<bongos_notify::Notification>) {
    let (notifications, notifier) = setup(inbox_on(), cx);
    let fixture = Fixture::over(notifier, Recorded::default());
    *fixture.recorder.refuse.lock().unwrap() = refuse_inbox;
    fixture.append(&person_line(1));
    let (mut router, epoch) = fixture.router_in(WakeMode::Alerts, window);
    router.pass(epoch, T0 + MINUTE, false).unwrap();
    settle(&notifications, cx);
    let delivered = notifications.sink.delivered();
    (fixture, delivered)
}

fn person_rows(fixture: &Fixture) -> Vec<(AlertState, RoutedTo)> {
    fixture
        .store
        .rows
        .lock()
        .unwrap()
        .alerts
        .iter()
        .map(|(_, row)| (row.state.clone(), row.routed_to))
        .collect()
}

#[gpui::test]
fn with_no_client_window_an_alert_gives_one_row_one_inbox_item_and_one_desktop_notice(
    cx: &mut TestAppContext,
) {
    let (fixture, delivered) = one_person_alert(false, 0, cx);
    assert_eq!(
        person_rows(&fixture),
        vec![(AlertState::Woke, RoutedTo::Person)]
    );
    let inbox = fixture.recorder.inbox.lock().unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].summary, "alert 1");
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].title(), "bongos");
    assert_eq!(delivered[0].body(), "alert 1");
}

#[gpui::test]
fn with_a_client_window_an_alert_gives_no_desktop_notice(cx: &mut TestAppContext) {
    let (fixture, delivered) = one_person_alert(true, 0, cx);
    assert_eq!(
        person_rows(&fixture),
        vec![(AlertState::Woke, RoutedTo::Person)]
    );
    assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 1);
    assert!(delivered.is_empty(), "{delivered:?}");
}

#[gpui::test]
fn a_failed_inbox_delivery_keeps_the_row_and_the_desktop_notice(cx: &mut TestAppContext) {
    let (fixture, delivered) = one_person_alert(false, 1, cx);
    assert_eq!(
        person_rows(&fixture),
        vec![(AlertState::Woke, RoutedTo::Person)]
    );
    assert!(fixture.recorder.inbox.lock().unwrap().is_empty());
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body(), "alert 1");
}
