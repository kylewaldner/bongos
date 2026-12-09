//! PRD 42: without the inbox bridge a heal notice, a promotion and an alert each reach the view
//! data, a desktop notification and `notices.md`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::router::WakeMode;
use bongos_supervision_model::watchers::{Severity, Target, To};
use tempfile::TempDir;

use crate::alert_router::{Router, RouterConfig, RouterSeams, notices_path};
use crate::notices::{InboxOff, NoticeFanout, promotion_notice};
use crate::router_seams::{
    ClientPresence, DesktopNotifier, EnvironmentSink, HealAlertSink, HealingPolicy, INBOX_KIND,
    InboxAlert, InboxSink,
};
use crate::router_store::{RouterCommit, RouterRows, RouterStore};
use crate::sections::{SectionsInput, SupervisionSections};
use crate::sections_tests::T0;
use crate::supervision_rows::SupervisionRows;
use crate::watcher_host::HostPaths;

#[derive(Default)]
struct MemoryStore(Mutex<RouterRows>);

impl RouterStore for MemoryStore {
    fn load(&self) -> Result<RouterRows, String> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn commit(&self, commit: &RouterCommit) -> Result<(), String> {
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

#[derive(Default)]
struct Seams {
    desktop: Mutex<Vec<String>>,
}

impl HealAlertSink for Seams {
    fn alert(&self, _: &str, _: &bongos_supervision_model::router::AlertRow) {}
}
impl EnvironmentSink for Seams {
    fn alert(&self, _: &str, _: &bongos_supervision_model::router::AlertRow) {}
}
impl HealingPolicy for Seams {
    fn healing_on(&self, _: &str, _: &str) -> bool {
        false
    }
}
impl ClientPresence for Seams {
    fn client_attached(&self, _: &str) -> bool {
        false
    }
}
impl DesktopNotifier for Seams {
    fn notify(&self, _: &str, body: &str) {
        self.desktop.lock().unwrap().push(body.to_string());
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

#[test]
fn without_the_inbox_a_heal_notice_a_promotion_and_an_alert_still_reach_the_person() {
    let root = TempDir::new().unwrap();
    let state_dir: PathBuf = root.path().join("state");
    std::fs::create_dir_all(HostPaths::new(&state_dir).dir).unwrap();
    let store = Arc::new(MemoryStore::default());
    let seams = Arc::new(Seams::default());
    let fanout = NoticeFanout::new(
        &state_dir,
        store.clone(),
        seams.clone(),
        seams.clone(),
        None,
    );

    // The inbox is off: the fan-out has none, and the router's inbox refuses every item.
    let off: Arc<dyn InboxSink> = Arc::new(InboxOff);
    assert!(off.deliver("p1", &heal_notice()).is_err());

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
            healing: seams.clone(),
            healer: seams.clone(),
            environment: seams.clone(),
            presence: seams.clone(),
            desktop: seams.clone(),
            inbox: off,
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
    assert_eq!(*seams.desktop.lock().unwrap(), texts);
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
