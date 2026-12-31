//! PRD 42: without the inbox bridge a heal notice, a promotion and an alert each reach the view
//! data, a desktop notification and `notices.md`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired, StopSource};
use bongos_notify::Notifier;
use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::router::{
    AlertRow, AlertState, RoutedTo, WakeMode, alert_key, fix_queue_owed, synthetic_alert_key,
};
use bongos_supervision_model::watchers::{Severity, Target, To};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::core::heal_error::HealError;
use crate::desktop_notify_tests::{Recorded, recording};
use crate::router::alert_router::{
    PassStep, Router, RouterConfig, RouterSeams, notices_path, run_pass,
};
use crate::router::notices::{NoticeRoute, PersonRoute, deliver_to_inbox, promotion_notice};
use crate::router::router_seams::{FixQueueFiler, INBOX_KIND, InboxAlert, InboxSink};
use crate::router::router_store::{RouterCommit, RouterRows, RouterStore};
use crate::sections::{SectionsInput, SupervisionSections};
use crate::sections_tests::T0;
use crate::supervision_rows::SupervisionRows;
use crate::test_support::FakeProject;
use crate::watch::watcher_host::HostPaths;

#[derive(Default)]
struct MemoryStore(Mutex<RouterRows>);

impl RouterStore for MemoryStore {
    fn load(&self) -> Result<RouterRows, HealError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn commit(&self, commit: &RouterCommit) -> Result<(), HealError> {
        let mut rows = self.0.lock().unwrap();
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

fn heal_notice() -> InboxAlert {
    InboxAlert {
        kind: INBOX_KIND,
        target: "run:r1".into(),
        summary: "build is not healed: a human must look".into(),
        body: "build (boom): a human must look".into(),
        at: T0,
    }
}

#[gpui::test]
fn without_the_inbox_a_heal_notice_a_promotion_and_an_alert_still_reach_the_person(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let state_dir: PathBuf = root.path().join("state");
    std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
    let store = Arc::new(MemoryStore::default());
    let (notifier, desktop) = recording(cx);
    let person = PersonRoute::new(false, None, notifier);
    let fanout = NoticeRoute::new(&state_dir, store.clone(), person.clone());

    // The inbox is off: the fan-out has none, and the router has none to deliver to.
    assert!(deliver_to_inbox(None, "p1", &heal_notice()).is_err());

    fanout.deliver("p1", &heal_notice()).unwrap();
    fanout
        .deliver(
            "p1",
            &promotion_notice(
                "project:p1",
                "build copied to your workflows",
                "body",
                T0 + 1000,
            ),
        )
        .unwrap();

    let mut router = Router::new(
        &state_dir,
        RouterConfig {
            project: "p1".into(),
            heartbeat_minutes: 10,
            debounce_seconds: 30,
            repeat_minutes: 30,
            retention_days: 7,
            initial_wake: WakeMode::Alerts,
        },
        RouterSeams {
            project: Arc::new(FakeProject::default()),
            person,
        },
    );
    router.set_store(Some(store.clone()));
    let epoch = router.open();
    let line = AlertLine {
        schema: ALERT_SCHEMA.into(),
        seq: 1,
        at: T0 + 2000,
        watcher: "stall".into(),
        kind: Severity::Alert,
        key: "stall:1".into(),
        target: Target::Project,
        severity: Severity::Alert,
        to: To::Person,
        text: "the dispatcher is stalled".into(),
        late: false,
        again: false,
        notified: false,
    };
    std::fs::write(
        HostPaths::new(&state_dir).alerts(),
        format!("{}\n", line.to_json()),
    )
    .unwrap();
    router.pass(epoch, T0 + 3000, false).unwrap();

    let texts = [
        "build is not healed: a human must look",
        "build copied to your workflows",
        "the dispatcher is stalled",
    ];
    // A desktop notification each.
    assert_eq!(desktop.bodies(cx), texts);
    // `notices.md` lists each.
    let notices = std::fs::read_to_string(notices_path(&state_dir)).unwrap();
    for text in texts {
        assert!(notices.contains(text), "{notices}");
    }
    // The view's data lists each.
    let rows = SupervisionRows {
        alerts: store.load().unwrap().alerts,
        ..SupervisionRows::default()
    };
    let sections = SupervisionSections::build(&SectionsInput {
        rows,
        now: T0 + 4000,
        ..SectionsInput::default()
    });
    for text in texts {
        assert!(
            sections.alerts.iter().any(|alert| alert.text == text),
            "{text}"
        );
    }
}

/// An inbox whose every delivery fails.
struct BrokenInbox;

impl InboxSink for BrokenInbox {
    fn deliver(&self, _: &str, _: &InboxAlert) -> Result<(), HealError> {
        Err(HealError::InboxDelivery(std::io::Error::other(
            "the inbox cannot be written",
        )))
    }
}

#[gpui::test]
fn a_heal_notice_whose_inbox_fails_keeps_its_row_and_desktop_notice(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let state_dir: PathBuf = root.path().join("state");
    std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
    let store = Arc::new(MemoryStore::default());
    let (notifier, desktop) = recording(cx);
    let route = NoticeRoute::new(
        &state_dir,
        store.clone(),
        PersonRoute::new(false, Some(Arc::new(BrokenInbox)), notifier),
    );

    let error = route.deliver("p1", &heal_notice()).unwrap_err();
    assert!(matches!(error, HealError::InboxDelivery(_)), "{error}");
    let rows = store.load().unwrap().alerts;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.line.text, heal_notice().summary);
    assert_eq!(desktop.bodies(cx), vec![heal_notice().summary]);
    let events = desktop.events(cx);
    assert_eq!(events[0].key, format!("inbox:{INBOX_KIND}:1"));
}

#[gpui::test]
fn a_heal_notice_in_a_window_process_sends_no_desktop_notice(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let state_dir: PathBuf = root.path().join("state");
    std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
    let store = Arc::new(MemoryStore::default());
    let (notifier, desktop) = recording(cx);
    let route = NoticeRoute::new(
        &state_dir,
        store.clone(),
        PersonRoute::new(true, None, notifier),
    );

    route.deliver("p1", &heal_notice()).unwrap();
    assert_eq!(store.load().unwrap().alerts.len(), 1);
    assert!(
        std::fs::read_to_string(notices_path(&state_dir))
            .unwrap()
            .contains(&heal_notice().summary)
    );
    assert!(desktop.bodies(cx).is_empty());
}

// D13: with self-healing on, the person alerts of six watchers (and an untaken halt) are filed in
// the fix queue instead of telling the person.

const FIX: &str = "fixes";

/// A fix queue that dedupes stops by signature, as the real one does.
#[derive(Default)]
struct FakeQueue {
    /// `Some(FIX)` while self-healing is on.
    queue: Option<String>,
    /// Items by signature: the item and its stops.
    items: Mutex<Vec<(String, String, Vec<StopFacts>)>>,
    /// Filings to fail before the next one succeeds.
    fail: Mutex<u32>,
    /// Every filed item is person-only.
    person: Mutex<bool>,
    calls: Mutex<u32>,
    /// The router lock each filing checks; whether it was free at each filing.
    router: Mutex<Option<Weak<Mutex<Router>>>>,
    lock_free: Mutex<Vec<bool>>,
    /// The stops the alert triggers were fired for.
    fired: Mutex<Vec<StopFacts>>,
}

impl FakeQueue {
    fn on() -> Arc<Self> {
        Arc::new(Self {
            queue: Some(FIX.into()),
            ..Self::default()
        })
    }

    fn items(&self) -> Vec<(String, String, Vec<StopFacts>)> {
        self.items.lock().unwrap().clone()
    }

    fn calls(&self) -> u32 {
        *self.calls.lock().unwrap()
    }
}

impl FixQueueFiler for FakeQueue {
    fn fix_queue(&self, _project: &str) -> Option<String> {
        self.queue.clone()
    }

    fn fire_triggers(&self, _project: &str, stop: &StopFacts) -> Result<Vec<StopFired>, HealError> {
        self.fired.lock().unwrap().push(stop.clone());
        Ok(Vec::new())
    }

    fn file(&self, _project: &str, stop: &StopFacts) -> Result<Filed, HealError> {
        *self.calls.lock().unwrap() += 1;
        if let Some(router) = self.router.lock().unwrap().as_ref().and_then(Weak::upgrade) {
            let free = router.try_lock().is_ok();
            self.lock_free.lock().unwrap().push(free);
        }
        let mut fail = self.fail.lock().unwrap();
        if *fail > 0 {
            *fail -= 1;
            return Err(HealError::StopRefused(
                "the fix queue cannot be reached".into(),
            ));
        }
        let mut items = self.items.lock().unwrap();
        let signature = stop.signature();
        let found = items
            .iter()
            .position(|(existing, _, _)| *existing == signature);
        let (index, new) = match found {
            Some(index) => (index, false),
            None => {
                let item = format!("{FIX}#{}", items.len() + 1);
                items.push((signature, item, Vec::new()));
                (items.len() - 1, true)
            }
        };
        items[index].2.push(stop.clone());
        let stops = items[index].2.len() as u32;
        Ok(Filed {
            id: format!("{}.{stops}", items[index].1),
            item: items[index].1.clone(),
            new,
            person: *self.person.lock().unwrap(),
            stops,
        })
    }
}

/// A store whose commit number `fail_at` (counting from 1) fails.
#[derive(Default)]
struct FlakyStore {
    inner: MemoryStore,
    commits: Mutex<usize>,
    fail_at: Mutex<Option<usize>>,
}

impl RouterStore for FlakyStore {
    fn load(&self) -> Result<RouterRows, HealError> {
        self.inner.load()
    }

    fn commit(&self, commit: &RouterCommit) -> Result<(), HealError> {
        let mut commits = self.commits.lock().unwrap();
        *commits += 1;
        if *self.fail_at.lock().unwrap() == Some(*commits) {
            return Err(HealError::Failed(anyhow::anyhow!("the transaction failed")));
        }
        self.inner.commit(commit)
    }
}

/// The person's side: the inbox items, and the desktop notices the app's notifier took in.
struct People {
    notifier: Notifier,
    desktop: Recorded,
    inbox: Mutex<Vec<String>>,
}

impl People {
    fn new(cx: &mut TestAppContext) -> Self {
        let (notifier, desktop) = recording(cx);
        Self {
            notifier,
            desktop,
            inbox: Mutex::default(),
        }
    }

    /// The person route of a process with no window, with these people as its inbox.
    fn route(self: &Arc<Self>) -> PersonRoute {
        PersonRoute::new(false, Some(self.clone()), self.notifier.clone())
    }

    fn desktop(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.desktop.bodies(cx)
    }
}

impl InboxSink for People {
    fn deliver(&self, _: &str, item: &InboxAlert) -> Result<(), HealError> {
        self.inbox.lock().unwrap().push(item.summary.clone());
        Ok(())
    }
}

struct Engine {
    _root: TempDir,
    state_dir: PathBuf,
    store: Arc<FlakyStore>,
    people: Arc<People>,
    project: Arc<FakeProject>,
    queue: Arc<FakeQueue>,
}

impl Engine {
    fn new(queue: Arc<FakeQueue>, cx: &mut TestAppContext) -> Self {
        let root = TempDir::new().unwrap();
        let state_dir = root.path().join("state");
        std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
        let project = Arc::new(FakeProject::default());
        project.file_through(queue.clone());
        Self {
            _root: root,
            state_dir,
            store: Arc::new(FlakyStore::default()),
            people: Arc::new(People::new(cx)),
            project,
            queue,
        }
    }

    fn router(&self, wake: WakeMode) -> (Router, u64) {
        let people = self.people.clone();
        let mut router = Router::new(
            &self.state_dir,
            RouterConfig {
                project: "p1".into(),
                heartbeat_minutes: 10,
                debounce_seconds: 30,
                repeat_minutes: 30,
                retention_days: 0,
                initial_wake: wake,
            },
            RouterSeams {
                project: self.project.clone(),
                person: people.route(),
            },
        );
        router.set_store(Some(self.store.clone()));
        let epoch = router.open();
        (router, epoch)
    }

    fn append(&self, lines: &[AlertLine]) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(HostPaths::new(&self.state_dir).alerts())
            .unwrap();
        for line in lines {
            writeln!(file, "{}", line.to_json()).unwrap();
        }
    }

    fn row(&self, key: &str) -> AlertRow {
        self.store
            .load()
            .unwrap()
            .alerts
            .into_iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, row)| row)
            .expect("the alert row")
    }

    fn notices(&self) -> String {
        std::fs::read_to_string(notices_path(&self.state_dir)).unwrap_or_default()
    }

    fn told(&self, cx: &mut TestAppContext) -> (usize, usize) {
        (
            self.people.desktop(cx).len(),
            self.people.inbox.lock().unwrap().len(),
        )
    }
}

fn watcher_line(seq: u64, watcher: &str, key: &str, target: Target) -> AlertLine {
    AlertLine {
        schema: ALERT_SCHEMA.into(),
        seq,
        at: T0 + seq as i64,
        watcher: watcher.into(),
        kind: Severity::Alert,
        key: key.into(),
        target,
        severity: Severity::Alert,
        to: To::Person,
        text: format!("{watcher} alert {seq}"),
        late: false,
        again: false,
        notified: false,
    }
}

fn run(id: &str) -> Target {
    Target::Run(id.into())
}

fn six_lines() -> Vec<AlertLine> {
    vec![
        watcher_line(1, "starved", "starved:task:t9", Target::Project),
        watcher_line(2, "queue-exhausted", "queue:other:other#3", Target::Project),
        watcher_line(3, "waiting-too-long", "waiting:network:r1", run("r1")),
        watcher_line(4, "stuck-holder", "stuck:t1:pool-a", run("r2")),
        watcher_line(5, "dead-process", "dead:run:build:compile", run("r3")),
        watcher_line(6, "heartbeat", "heartbeat", Target::Project),
    ]
}

fn assert_filed(row: &AlertRow) {
    assert_eq!(
        (row.state.clone(), row.routed_to),
        (AlertState::Woke, RoutedTo::FixQueue),
        "{row:?}"
    );
}

#[gpui::test]
fn each_of_the_six_watchers_files_one_item_and_writes_no_person_row(cx: &mut TestAppContext) {
    for wake in [WakeMode::Alerts, WakeMode::Never] {
        let engine = Engine::new(FakeQueue::on(), cx);
        engine.append(&six_lines());
        let (mut router, epoch) = engine.router(wake);
        router.pass(epoch, T0 + 1000, false).unwrap();

        let items = engine.queue.items();
        assert_eq!(items.len(), 6, "{wake:?}");
        for (seq, line) in (1..).zip(six_lines()) {
            assert_filed(&engine.row(&alert_key(seq)));
            let stop = &items[seq as usize - 1].2[0];
            assert_eq!(stop.source, StopSource::Watcher(line.watcher.clone()));
            assert_eq!(stop.run, run_of(&line.target));
        }
        // The stuck holder names its task; the others name none.
        let tasks: Vec<Option<String>> = items
            .iter()
            .map(|(_, _, stops)| stops[0].task.clone())
            .collect();
        assert_eq!(tasks[3].as_deref(), Some("t1"));
        assert_eq!(tasks.iter().filter(|task| task.is_some()).count(), 1);
        // No person row, desktop notice or inbox item; `notices.md` lists none.
        assert_eq!(engine.told(cx), (0, 0));
        let rows = engine.store.load().unwrap().alerts;
        assert!(
            rows.iter()
                .all(|(_, row)| row.routed_to != RoutedTo::Person)
        );
        let notices = engine.notices();
        for line in six_lines() {
            assert!(!notices.contains(&line.text), "{notices}");
        }
    }
}

fn run_of(target: &Target) -> Option<String> {
    match target {
        Target::Run(id) => Some(id.clone()),
        _ => None,
    }
}

#[gpui::test]
fn a_person_only_filing_writes_the_item_and_todays_person_row(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.person.lock().unwrap() = true;
    let line = watcher_line(1, "starved", "starved:task:t9", Target::Project);
    engine.append(std::slice::from_ref(&line));
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();

    assert_eq!(engine.queue.items().len(), 1);
    let row = engine.row(&alert_key(1));
    assert_eq!(
        (row.state, row.routed_to),
        (AlertState::Woke, RoutedTo::Person)
    );
    assert_eq!(engine.people.desktop(cx), vec![line.text.clone()]);
    assert_eq!(
        *engine.people.inbox.lock().unwrap(),
        vec![line.text.clone()]
    );
    assert!(engine.notices().contains(&line.text));

    // Delivered once: a later pass neither files it again nor tells the person again.
    router.pass(epoch, T0 + 2000, false).unwrap();
    assert_eq!(engine.queue.calls(), 1);
    assert_eq!(engine.told(cx), (1, 1));
}

#[gpui::test]
fn a_repeat_of_the_same_alert_folds_into_one_item(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    let first = watcher_line(1, "stuck-holder", "stuck:t1:pool-a", run("r2"));
    let repeat = AlertLine {
        seq: 2,
        at: T0 + 40 * 60_000,
        text: "stuck again".into(),
        ..first.clone()
    };
    engine.append(&[first]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    engine.append(&[repeat]);
    router.pass(epoch, T0 + 41 * 60_000, false).unwrap();

    let items = engine.queue.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].2.len(), 2);
    assert_filed(&engine.row(&alert_key(1)));
    assert_filed(&engine.row(&alert_key(2)));
}

#[gpui::test]
fn two_engines_alerting_fold_into_one_item(cx: &mut TestAppContext) {
    let queue = FakeQueue::on();
    let line = watcher_line(1, "dead-process", "dead:run:build:compile", run("r3"));
    for engine in [
        Engine::new(queue.clone(), cx),
        Engine::new(queue.clone(), cx),
    ] {
        engine.append(std::slice::from_ref(&line));
        let (mut router, epoch) = engine.router(WakeMode::Alerts);
        router.pass(epoch, T0 + 1000, false).unwrap();
        assert_filed(&engine.row(&alert_key(1)));
        assert_eq!(engine.told(cx), (0, 0));
    }
    let items = queue.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].2.len(), 2);
}

#[gpui::test]
fn the_fix_queues_own_exhaustion_is_not_filed(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    let own = watcher_line(1, "queue-exhausted", "queue:fixes:fixes#4", Target::Project);
    engine.append(std::slice::from_ref(&own));
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();

    assert_eq!(engine.queue.calls(), 0);
    let row = engine.row(&alert_key(1));
    assert_eq!(
        (row.state, row.routed_to),
        (AlertState::Woke, RoutedTo::Person)
    );
    assert_eq!(engine.told(cx), (1, 1));
    assert!(engine.notices().contains(&own.text));
}

#[gpui::test]
fn healer_environment_stall_and_overrun_routes_are_unchanged(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    engine.project.set(|answers| answers.healing_on = true);
    let lines = vec![
        AlertLine {
            to: To::Healer,
            ..watcher_line(1, "stall", "stall:r1", run("r1"))
        },
        AlertLine {
            to: To::Environment,
            ..watcher_line(2, "waiting-too-long", "waiting:network:r1", run("r1"))
        },
        watcher_line(3, "stall", "stall:r2", Target::Project),
        watcher_line(4, "overrun", "overrun:r1", run("r1")),
    ];
    engine.append(&lines);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();

    assert_eq!(engine.queue.calls(), 0);
    let routes: Vec<RoutedTo> = (1..=4)
        .map(|seq| engine.row(&alert_key(seq)).routed_to)
        .collect();
    assert_eq!(
        routes,
        vec![
            RoutedTo::Healer,
            RoutedTo::Environment,
            RoutedTo::Person,
            RoutedTo::Person
        ]
    );
    assert_eq!(engine.project.healer_alerts(), vec!["stall:r1"]);
    assert_eq!(
        engine.project.environment_alerts(),
        vec!["waiting:network:r1"]
    );
    assert_eq!(engine.told(cx), (2, 2));
}

#[gpui::test]
fn with_self_healing_off_every_alert_goes_where_it_went_before(cx: &mut TestAppContext) {
    let mut lines = six_lines();
    lines.push(watcher_line(
        7,
        "queue-exhausted",
        "queue:fixes:fixes#4",
        Target::Project,
    ));
    let off = Engine::new(Arc::new(FakeQueue::default()), cx);
    off.append(&lines);
    let (mut router, epoch) = off.router(WakeMode::Alerts);
    let mut routed = router.pass(epoch, T0 + 1000, false).unwrap();
    router.run_failed("r9", "boom", "the run failed", T0 + 1500);
    routed.extend(router.pass(epoch, T0 + 2000, false).unwrap());

    assert_eq!(off.queue.calls(), 0);
    assert_eq!(routed.len(), 8);
    for item in &routed {
        let expected = if item.row.line.watcher == "halt" {
            (AlertState::Shown, RoutedTo::Shown)
        } else {
            (AlertState::Woke, RoutedTo::Person)
        };
        assert_eq!(
            (item.row.state.clone(), item.row.routed_to),
            expected,
            "{item:?}"
        );
    }
    assert_eq!(off.told(cx), (7, 7));
    for line in &lines {
        assert!(off.notices().contains(&line.text));
    }
}

#[gpui::test]
fn self_healing_off_matches_the_router_without_a_fix_queue_seam(cx: &mut TestAppContext) {
    let with_off_queue = Engine::new(Arc::new(FakeQueue::default()), cx);
    with_off_queue.append(&six_lines());
    let (mut router, epoch) = with_off_queue.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    // Both routers' notices reach the one notifier of the app: the first router's are these.
    let with_off_queue_desktop = with_off_queue.people.desktop(cx);

    let state = TempDir::new().unwrap();
    let state_dir = state.path().join("state");
    std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
    let store = Arc::new(MemoryStore::default());
    let people = Arc::new(People::new(cx));
    let project = Arc::new(FakeProject::default());
    let mut plain = Router::new(
        &state_dir,
        RouterConfig {
            project: "p1".into(),
            heartbeat_minutes: 10,
            debounce_seconds: 30,
            repeat_minutes: 30,
            retention_days: 0,
            initial_wake: WakeMode::Alerts,
        },
        RouterSeams {
            project,
            person: people.route(),
        },
    );
    plain.set_store(Some(store.clone()));
    let plain_epoch = plain.open();
    std::fs::copy(
        HostPaths::new(&with_off_queue.state_dir).alerts(),
        HostPaths::new(&state_dir).alerts(),
    )
    .unwrap();
    plain.pass(plain_epoch, T0 + 1000, false).unwrap();

    assert_eq!(store.load().unwrap(), with_off_queue.store.load().unwrap());
    let all = people.desktop(cx);
    assert_eq!(
        all[with_off_queue_desktop.len()..],
        with_off_queue_desktop[..]
    );
    assert_eq!(
        std::fs::read_to_string(notices_path(&state_dir)).unwrap(),
        with_off_queue.notices()
    );
}

#[gpui::test]
fn an_untaken_halt_is_filed_and_a_taken_halt_stays_with_the_healer(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.run_failed("r9", "tests failed", "the run failed", T0);
    router.pass(epoch, T0 + 1000, false).unwrap();
    let untaken = engine.row(&synthetic_alert_key(1));
    assert_filed(&untaken);
    let items = engine.queue.items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].2[0].source, StopSource::Watcher("halt".into()));
    assert_eq!(items[0].2[0].run.as_deref(), Some("r9"));
    assert!(engine.project.healer_alerts().is_empty());

    engine.project.set(|answers| answers.healing_on = true);
    router.run_failed("r10", "tests failed", "the run failed", T0 + 2000);
    router.pass(epoch, T0 + 3000, false).unwrap();
    let taken = engine.row(&synthetic_alert_key(2));
    assert_eq!(taken.routed_to, RoutedTo::Healer);
    assert_eq!(engine.project.healer_alerts().len(), 1);
    assert_eq!(engine.queue.items().len(), 1);
    assert_eq!(engine.told(cx), (0, 0));
}

#[gpui::test]
fn with_no_alert_nothing_is_filed(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    assert!(router.pass(epoch, T0 + 1000, false).unwrap().is_empty());
    assert!(router.pass(epoch, T0 + 2000, false).unwrap().is_empty());
    assert_eq!(engine.queue.calls(), 0);
    assert!(engine.store.load().unwrap().alerts.is_empty());
    assert_eq!(engine.told(cx), (0, 0));
}

#[gpui::test]
fn a_failed_filing_leaves_the_row_owed_until_a_pass_files_it(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.fail.lock().unwrap() = 2;
    let line = watcher_line(1, "starved", "starved:task:t9", Target::Project);
    engine.append(std::slice::from_ref(&line));
    let (mut router, epoch) = engine.router(WakeMode::Alerts);

    for (pass, now) in [(1, T0 + 1000), (2, T0 + 2000)] {
        router.pass(epoch, now, false).unwrap();
        let row = engine.row(&alert_key(1));
        assert!(fix_queue_owed(&row), "pass {pass}: {row:?}");
        assert_eq!(engine.queue.calls(), pass);
        assert!(engine.queue.items().is_empty());
        // No person row meanwhile.
        assert_eq!(engine.told(cx), (0, 0));
        assert!(!engine.notices().contains(&line.text));
    }

    router.pass(epoch, T0 + 3000, false).unwrap();
    assert_filed(&engine.row(&alert_key(1)));
    assert_eq!(engine.queue.items().len(), 1);
    // Once filed it is delivered: no later pass files it again.
    router.pass(epoch, T0 + 4000, false).unwrap();
    assert_eq!(engine.queue.calls(), 3);
    assert_eq!(engine.told(cx), (0, 0));
}

#[gpui::test]
fn an_owed_row_is_filed_by_the_router_that_takes_over(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.fail.lock().unwrap() = 1;
    engine.append(&[watcher_line(1, "heartbeat", "heartbeat", Target::Project)]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    assert!(fix_queue_owed(&engine.row(&alert_key(1))));
    drop(router);

    let (mut next, next_epoch) = engine.router(WakeMode::Alerts);
    next.pass(next_epoch, T0 + 2000, false).unwrap();
    assert_filed(&engine.row(&alert_key(1)));
    assert_eq!(engine.queue.items().len(), 1);
}

#[gpui::test]
fn the_filing_precedes_the_mark_and_a_lost_mark_folds_on_the_next_pass(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    // The first commit routes the line; the second, the mark after the filing, fails, as a
    // crash between the two would leave it.
    *engine.store.fail_at.lock().unwrap() = Some(2);
    engine.append(&[watcher_line(
        1,
        "waiting-too-long",
        "waiting:network:r1",
        run("r1"),
    )]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    assert_eq!(engine.queue.items().len(), 1);
    assert!(fix_queue_owed(&engine.row(&alert_key(1))));

    router.pass(epoch, T0 + 2000, false).unwrap();
    assert_filed(&engine.row(&alert_key(1)));
    let items = engine.queue.items();
    assert_eq!(
        items.len(),
        1,
        "the second filing folds into the first item"
    );
    assert_eq!(items[0].2.len(), 2);
    assert_eq!(engine.told(cx), (0, 0));
}

#[gpui::test]
fn an_owed_row_waits_while_self_healing_is_off(cx: &mut TestAppContext) {
    let queue = FakeQueue::on();
    *queue.fail.lock().unwrap() = 1;
    let engine = Engine::new(queue, cx);
    engine.append(&[watcher_line(
        1,
        "starved",
        "starved:task:t9",
        Target::Project,
    )]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    assert!(fix_queue_owed(&engine.row(&alert_key(1))));

    // Self-healing turned off: the same store under a router with no fix queue files nothing.
    let off = Engine {
        queue: Arc::new(FakeQueue::default()),
        ..engine
    };
    off.project.file_through(off.queue.clone());
    let (mut router, epoch) = off.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 2000, false).unwrap();
    assert_eq!(off.queue.calls(), 0);
    assert!(fix_queue_owed(&off.row(&alert_key(1))));
    assert_eq!(off.told(cx), (0, 0));
}

#[gpui::test]
fn the_fix_queue_is_filed_with_the_router_lock_released(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.fail.lock().unwrap() = 1;
    engine.append(&[watcher_line(
        1,
        "starved",
        "starved:task:t9",
        Target::Project,
    )]);
    let (router, epoch) = engine.router(WakeMode::Alerts);
    let router = Arc::new(Mutex::new(router));
    *engine.queue.router.lock().unwrap() = Some(Arc::downgrade(&router));

    // The first filing fails and the row stays owed; the second pass files the owed row.
    run_pass(&router, epoch, T0 + 1000, false).unwrap();
    assert!(fix_queue_owed(&engine.row(&alert_key(1))));
    run_pass(&router, epoch, T0 + 2000, false).unwrap();
    assert_filed(&engine.row(&alert_key(1)));
    assert_eq!(*engine.queue.lock_free.lock().unwrap(), vec![true, true]);
}

#[gpui::test]
fn a_concurrent_pass_that_marks_a_row_first_wins_and_nothing_is_delivered_twice(
    cx: &mut TestAppContext,
) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.person.lock().unwrap() = true;
    engine.append(&[watcher_line(
        1,
        "starved",
        "starved:task:t9",
        Target::Project,
    )]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    let PassStep::File(pending) = router.route_pass(epoch, T0 + 1000, false).unwrap() else {
        panic!("the pass has a row to file");
    };
    let filed = pending.file();
    // Another pass runs while the first files: it files the owed row again and marks it.
    router.pass(epoch, T0 + 1500, false).unwrap();
    assert_eq!(engine.told(cx), (1, 1));
    let marked = engine.row(&alert_key(1));
    assert_eq!(marked.routed_to, RoutedTo::Person);

    router.finish_pass(filed);
    assert_eq!(engine.row(&alert_key(1)), marked);
    assert_eq!(engine.told(cx), (1, 1), "the person is told once");
    let items = engine.queue.items();
    assert_eq!(items.len(), 1, "the double filing folds into one item");
    assert_eq!(items[0].2.len(), 2);
}

#[gpui::test]
fn a_pass_gone_stale_while_filing_leaves_its_rows_owed(cx: &mut TestAppContext) {
    let engine = Engine::new(FakeQueue::on(), cx);
    engine.append(&[watcher_line(
        1,
        "starved",
        "starved:task:t9",
        Target::Project,
    )]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    let PassStep::File(pending) = router.route_pass(epoch, T0 + 1000, false).unwrap() else {
        panic!("the pass has a row to file");
    };
    let filed = pending.file();
    let next_epoch = router.open();
    router.finish_pass(filed);
    assert!(fix_queue_owed(&engine.row(&alert_key(1))));

    router.pass(next_epoch, T0 + 2000, false).unwrap();
    assert_filed(&engine.row(&alert_key(1)));
    assert_eq!(engine.queue.items().len(), 1);
}

#[gpui::test]
fn a_failed_filing_keeps_the_person_row_a_concurrent_pass_marked_in_the_notices(
    cx: &mut TestAppContext,
) {
    let engine = Engine::new(FakeQueue::on(), cx);
    *engine.queue.person.lock().unwrap() = true;
    let line = watcher_line(1, "starved", "starved:task:t9", Target::Project);
    engine.append(std::slice::from_ref(&line));
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    let PassStep::File(pending) = router.route_pass(epoch, T0 + 1000, false).unwrap() else {
        panic!("the pass has a row to file");
    };
    // Another pass files the owed row, marks it person-only and writes `notices.md`.
    router.pass(epoch, T0 + 1500, false).unwrap();
    assert_eq!(engine.row(&alert_key(1)).routed_to, RoutedTo::Person);
    assert!(engine.notices().contains(&line.text));

    // The first pass's filing then fails: it marks nothing and keeps the row in the notices.
    *engine.queue.fail.lock().unwrap() = 1;
    router.finish_pass(pending.file());
    assert!(
        engine.notices().contains(&line.text),
        "{}",
        engine.notices()
    );
    assert_eq!(engine.told(cx), (1, 1));
}

#[gpui::test]
fn a_sealed_or_stale_pass_does_not_write_the_notices(cx: &mut TestAppContext) {
    for sealed in [true, false] {
        let engine = Engine::new(FakeQueue::on(), cx);
        engine.append(&[watcher_line(
            1,
            "starved",
            "starved:task:t9",
            Target::Project,
        )]);
        let (mut router, epoch) = engine.router(WakeMode::Alerts);
        let PassStep::File(pending) = router.route_pass(epoch, T0 + 1000, false).unwrap() else {
            panic!("the pass has a row to file");
        };
        let filed = pending.file();
        if sealed {
            router.seal();
        } else {
            router.open();
        }
        let _ = std::fs::remove_file(notices_path(&engine.state_dir));
        router.finish_pass(filed);
        assert!(
            !notices_path(&engine.state_dir).exists(),
            "sealed: {sealed}"
        );
    }
}

// The alert triggers fire for every watcher alert a pass routes, once, and whether or not
// self-healing is on.
#[gpui::test]
fn an_alert_fires_the_triggers_with_self_healing_on_or_off(cx: &mut TestAppContext) {
    for queue in [FakeQueue::on(), Arc::new(FakeQueue::default())] {
        let engine = Engine::new(queue, cx);
        engine.append(&[watcher_line(1, "starved", "starved:task:t9", run("r1"))]);
        let (mut router, epoch) = engine.router(WakeMode::Alerts);
        router.pass(epoch, T0 + 1000, false).unwrap();
        // A later pass finds nothing new: the same alert does not fire again.
        router.pass(epoch, T0 + 2000, false).unwrap();
        let fired = engine.queue.fired.lock().unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].source, StopSource::Watcher("starved".into()));
        assert_eq!(fired[0].run.as_deref(), Some("r1"));
    }
}

#[gpui::test]
fn an_automatic_end_fires_no_alert_trigger(cx: &mut TestAppContext) {
    let engine = Engine::new(Arc::new(FakeQueue::default()), cx);
    engine.append(&[watcher_line(1, "halt", "runner lost", run("r1"))]);
    let (mut router, epoch) = engine.router(WakeMode::Alerts);
    router.pass(epoch, T0 + 1000, false).unwrap();
    assert!(engine.queue.fired.lock().unwrap().is_empty());
}

// A halt alert and the hosted give-back of the same halt file one stop, so they fold into one
// item. The run id is this test's own: the recorded stops are kept per process.
#[test]
fn a_halt_alert_files_the_stop_the_give_back_files_for_the_same_run() {
    let run_id = "r-halt-and-give-back-fold";
    let give_back = StopFacts {
        run: Some(run_id.to_string()),
        workflow: Some("lane".to_string()),
        task: Some("t1".to_string()),
        reason: "tests_failed".to_string(),
        class: "task".to_string(),
        source: StopSource::Halt,
        evidence: Some(format!("hosted/evidence-{run_id}")),
        extra: bongos_hosted_model::healing::StopExtra::default(),
    };
    crate::router::notices::record_run_stop(run_id, give_back.clone());
    let row = AlertRow {
        line: AlertLine {
            to: To::Healer,
            ..watcher_line(
                1,
                bongos_supervision_model::router::HALT_WATCHER,
                "task:tests_failed:check",
                run(run_id),
            )
        },
        state: AlertState::Shown,
        routed_to: RoutedTo::FixQueue,
        at: T0,
    };
    assert_eq!(crate::router::notices::watcher_stop(&row), give_back);

    let queue = FakeQueue::on();
    let project = FakeProject::default();
    project.file_through(queue.clone());
    crate::router::notices::file_alert(&project, "p", &row);
    queue.file("p", &give_back).unwrap();
    let items = queue.items();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].2.len(), 2);
    // Another watcher's alert about the same run keeps its own stop.
    let other = AlertRow {
        line: watcher_line(2, "stuck-holder", "stuck:t1:pool-a", run(run_id)),
        ..row
    };
    assert_eq!(
        crate::router::notices::watcher_stop(&other).source,
        StopSource::Watcher("stuck-holder".to_string())
    );
}

#[test]
fn the_off_inbox_refuses_with_its_text() {
    let error = deliver_to_inbox(None, "p1", &heal_notice()).unwrap_err();
    assert_eq!(error.to_string(), "the inbox is off");
    assert_eq!(String::from(error), "the inbox is off");
}

#[test]
fn a_failed_filing_is_owed_with_the_filers_text() {
    let row = AlertRow {
        line: watcher_line(1, "starved", "starved:task:t9", Target::Project),
        state: AlertState::Shown,
        routed_to: RoutedTo::FixQueue,
        at: T0,
    };
    let queue = FakeQueue::on();
    *queue.fail.lock().unwrap() = 1;
    let project = FakeProject::default();
    project.file_through(queue);
    assert_eq!(
        crate::router::notices::file_alert(&project, "p", &row),
        crate::router::notices::FixQueueOutcome::Owed(
            "the fix queue cannot be reached".to_string()
        )
    );
    assert_eq!(
        crate::router::notices::file_alert(&FakeProject::default(), "p", &row),
        crate::router::notices::FixQueueOutcome::Owed("self-healing is off for p".to_string())
    );
}
