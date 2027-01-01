//! Tests of the flaky tests list buffer: it lists the rows of `flaky::rows`, `enter` opens the
//! item in the queue view at the item once the queue has loaded, `e` opens the latest evidence or
//! says it is not on this machine, and its actions are hidden while `flaky_registry` is off. The
//! clock and the sources are the test's; nothing sleeps and no process starts.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::Result;
use bongos_checks::host::FlakyListing;
use bongos_checks_model::flaky::{
    self, Entry, FlakeHistory, FlakeId, ItemStatus, Platform, Registry,
};
use bongos_pools_model::{Item, ItemState, Stamp};
use bongos_pools_ui::queue_view::{QueueData, QueueSource, QueueView};
use chrono::{DateTime, TimeZone as _, Utc};
use command_palette_hooks::CommandPaletteFilter;
use futures::channel::oneshot;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Task, TestAppContext,
    VisualTestContext, Window,
};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{FLAKY_OFF_MESSAGE, LastToast};
use crate::flaky_view::{
    FlakySource, FlakyTestsView, FlakyViewEvent, NO_EVIDENCE_MESSAGE, row_text, show_flaky_view,
};

const NAMES: &[&str] = &[
    "checks::FlakyTests",
    "checks::FlakyOpenItem",
    "checks::FlakyEvidence",
    "checks::FlakyRefresh",
];

fn entry(check: &str, key: &str, item: Option<&str>, evidence: &[&str]) -> Entry {
    Entry {
        check: check.to_string(),
        key: key.to_string(),
        group: None,
        first_seen: Some("2026-03-01".to_string()),
        evidence: evidence.iter().map(|id| id.to_string()).collect(),
        item: item.map(str::to_string),
        platform: Platform::default(),
        line: 0,
    }
}

/// Two registered tests: `slow` with its item `fixes#3` claimed and 4 flakes in 20 runs, and
/// `other` with no item.
fn listing() -> FlakyListing {
    let registry = Registry {
        queue: "fixes".to_string(),
        tests: vec![
            entry(
                "unit",
                "crate::a::slow",
                Some("fixes#3"),
                &["rec-0", "rec-1"],
            ),
            entry("unit", "crate::b::other", None, &["rec-9"]),
        ],
    };
    let slow = Registry::signature(&FlakeId::new("unit", "crate::a::slow"), Platform::default());
    let items = BTreeMap::from([(slow, ItemStatus::Claimed)]);
    let mut outcomes = vec![false; 16];
    outcomes.extend([true; 4]);
    let histories: FlakeHistory =
        BTreeMap::from([(FlakeId::new("unit", "crate::a::slow"), outcomes)]);
    let evidence = registry
        .tests
        .iter()
        .filter_map(|entry| {
            Some((
                Registry::signature(&FlakeId::new(&entry.check, &entry.key), Platform::default()),
                entry.evidence.last()?.clone(),
            ))
        })
        .collect();
    FlakyListing {
        rows: flaky::rows(&registry, &items, &histories),
        evidence,
    }
}

fn clock() -> Rc<dyn Fn() -> DateTime<Utc>> {
    Rc::new(|| Utc.with_ymd_and_hms(2026, 3, 2, 8, 30, 0).unwrap())
}

fn queue_item(seq: u64) -> Item {
    Item {
        id: format!("id-fixes-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: BTreeMap::new(),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kyle".to_string(),
            at: "2026-03-01T08:30:00Z".to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        scope: None,
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

/// A queue that loads when the test sends its items.
struct HeldQueue {
    release: RefCell<Option<oneshot::Receiver<Vec<u64>>>>,
}

impl QueueSource for HeldQueue {
    fn load(&self, queue: &str, cx: &mut App) -> Task<Result<QueueData>> {
        let release = self.release.borrow_mut().take().expect("loaded once");
        let queue = queue.to_string();
        cx.spawn(async move |_| {
            let seqs = release.await?;
            Ok(QueueData {
                queue,
                items: seqs.into_iter().map(queue_item).collect(),
                max_attempts: 3,
                reasons: BTreeMap::new(),
                retry_rounds: None,
            })
        })
    }
}

struct FakeFlaky {
    listing: FlakyListing,
    /// The record ids this engine has, with their task and check.
    records: BTreeMap<String, (String, String)>,
    queue: RefCell<Option<Rc<HeldQueue>>>,
}

impl FakeFlaky {
    fn new(records: &[(&str, &str, &str)]) -> Rc<Self> {
        Rc::new(Self {
            listing: listing(),
            records: records
                .iter()
                .map(|(id, task, check)| (id.to_string(), (task.to_string(), check.to_string())))
                .collect(),
            queue: RefCell::new(None),
        })
    }
}

impl FlakySource for FakeFlaky {
    fn load(&self, _: &mut App) -> Task<Result<FlakyListing>> {
        Task::ready(Ok(self.listing.clone()))
    }

    fn locate(&self, record_id: &str, _: &App) -> Option<(String, String)> {
        self.records.get(record_id).cloned()
    }

    fn open_queue_item(
        &self,
        queue: &str,
        seq: u64,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let reader = self.queue.borrow().clone().expect("a queue to read");
        bongos_pools_ui::show_queue_item_from(queue, seq, reader, clock(), workspace, window, cx);
    }
}

fn events_of(
    view: &Entity<FlakyTestsView>,
    cx: &mut TestAppContext,
) -> Rc<RefCell<Vec<FlakyViewEvent>>> {
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|cx| {
        cx.subscribe(view, move |_, event: &FlakyViewEvent, _| {
            seen.borrow_mut().push(event.clone())
        })
        .detach()
    });
    events
}

#[gpui::test]
async fn flaky_view_lists_the_rows_of_flaky_rows(cx: &mut TestAppContext) {
    let source = FakeFlaky::new(&[]);
    let view = cx.new(|cx| FlakyTestsView::new(source.clone(), cx));
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.rows(), source.listing.rows.as_slice());
        assert_eq!(view.rows().len(), 2);
        assert_eq!(
            row_text(&view.rows()[0]),
            "crate::a::slow  unit  first seen 2026-03-01  flaked 4 of 20  fixes#3 claimed"
        );
        assert_eq!(view.error(), None);
    });
}

#[gpui::test]
async fn flaky_view_evidence_opens_the_latest_record_or_says_it_is_not_on_this_machine(
    cx: &mut TestAppContext,
) {
    // The latest sighting of `slow` is rec-1, which this engine has; `other`'s rec-9 it does not.
    let source = FakeFlaky::new(&[("rec-1", "task-7", "unit")]);
    let view = cx.new(|cx| FlakyTestsView::new(source, cx));
    cx.run_until_parked();
    let events = events_of(&view, cx);

    // Rows are sorted by key: `slow` is first.
    view.update(cx, |view, cx| view.show_evidence(cx));
    assert_eq!(
        *events.borrow(),
        [FlakyViewEvent::OpenEvidence {
            task_id: "task-7".to_string(),
            check: "unit".to_string()
        }]
    );
    view.read_with(cx, |view, _| assert_eq!(view.notice(), None));

    view.update(cx, |view, cx| view.move_point(1, cx));
    view.update(cx, |view, cx| view.show_evidence(cx));
    assert_eq!(events.borrow().len(), 1, "nothing more was opened");
    view.read_with(cx, |view, _| {
        assert_eq!(view.notice(), Some(NO_EVIDENCE_MESSAGE));
    });
}

async fn workspace_with_flaky(
    source: Rc<FakeFlaky>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(AppState::test);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        show_flaky_view(source, workspace, window, cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

/// Opens the item at point of the list and sends the queue's items once its view is waiting for
/// them; returns the queue view after its load.
async fn open_item_with_queue(
    seqs: Vec<u64>,
    cx: &mut TestAppContext,
) -> (Entity<QueueView>, &mut VisualTestContext) {
    let (send, receive) = oneshot::channel();
    let source = FakeFlaky::new(&[]);
    *source.queue.borrow_mut() = Some(Rc::new(HeldQueue {
        release: RefCell::new(Some(receive)),
    }));
    let (workspace, cx) = workspace_with_flaky(source, cx).await;
    let view = workspace.read_with(cx, |workspace, cx| {
        crate::flaky_view::open_view(workspace, cx).expect("the list is open")
    });
    // `slow`, the first row, has the item fixes#3.
    view.update(cx, |view, cx| view.open_item(cx));
    cx.run_until_parked();
    let queue_view = workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<QueueView>(cx)
            .next()
            .expect("the queue view is open")
    });
    queue_view.read_with(cx, |view, _| {
        assert_eq!(view.point(), 0, "before the load point is at the top");
        assert_eq!(view.notice(), None);
    });
    send.send(seqs).expect("the queue view is waiting");
    cx.run_until_parked();
    (queue_view, cx)
}

#[gpui::test]
async fn flaky_view_enter_opens_the_queue_view_with_point_on_the_item(cx: &mut TestAppContext) {
    let (queue_view, cx) = open_item_with_queue(vec![1, 2, 3, 4], cx).await;
    queue_view.read_with(cx, |view, _| {
        assert_eq!(view.queue(), "fixes");
        assert_eq!(view.point(), 2);
        assert_eq!(view.item_at_point().map(|item| item.seq), Some(3));
        assert_eq!(view.notice(), None);
    });
}

#[gpui::test]
async fn flaky_view_enter_on_an_item_no_longer_listed_leaves_point_at_the_top(
    cx: &mut TestAppContext,
) {
    let (queue_view, cx) = open_item_with_queue(vec![1, 2, 4], cx).await;
    queue_view.read_with(cx, |view, _| {
        assert_eq!(view.point(), 0);
        assert_eq!(view.notice(), Some("fixes#3 is not in the queue"));
    });
}

fn set_flaky(cx: &mut gpui::App, enabled: bool, flaky: bool) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            let checks = content.task_checks.get_or_insert_default();
            checks.enabled = Some(enabled);
            checks.flaky_registry = Some(flaky);
        });
    });
}

fn hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx.build_action(name, None).expect("the action exists");
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

#[gpui::test]
async fn flaky_view_actions_are_hidden_while_the_registry_or_task_checks_are_off(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| command_palette_hooks::init(cx));
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        bongos_checks::init(cx);
        crate::init(cx);
        crate::init_palette(cx);
    });
    for name in NAMES {
        assert!(!hidden(name, cx), "{name} shows by default");
    }
    cx.update(|cx| set_flaky(cx, true, true));
    for name in NAMES {
        assert!(!hidden(name, cx), "{name} shows while both are on");
    }
    cx.update(|cx| set_flaky(cx, true, false));
    for name in NAMES {
        assert!(
            hidden(name, cx),
            "{name} is hidden while flaky_registry is off"
        );
    }
    cx.update(|cx| set_flaky(cx, false, true));
    for name in NAMES {
        assert!(hidden(name, cx), "{name} is hidden while enabled is off");
    }
}

#[gpui::test]
async fn flaky_view_command_toasts_and_opens_nothing_while_the_registry_is_off(
    cx: &mut TestAppContext,
) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        bongos_checks::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.update(|_, cx| set_flaky(cx, true, false));
    cx.run_until_parked();
    let action = cx.update(|_, cx| cx.build_action("checks::FlakyTests", None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, FLAKY_OFF_MESSAGE));
    workspace.read_with(cx, |workspace, cx| {
        assert!(crate::flaky_view::open_view(workspace, cx).is_none());
    });
}
