//! Tests of how a wait notice reaches a person: a toast in a window, else the notifier.

use std::sync::Arc;

use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink};
use bongos_unattended::wait_keeping::{notify, set_notifier};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

struct Notifications {
    clock: FakeClock,
    sink: FakeSink,
}

impl Notifications {
    fn settle(&self, cx: &mut TestAppContext) {
        self.clock.advance(BURST_WINDOW);
        cx.executor().advance_clock(BURST_WINDOW);
        cx.run_until_parked();
    }

    fn delivered(&self) -> Vec<(String, String)> {
        self.sink
            .delivered()
            .iter()
            .map(|n| (n.title().to_string(), n.body().to_string()))
            .collect()
    }
}

/// The window half of wait keeping installed over a fake sink, notifications on.
fn setup(cx: &mut TestAppContext) -> (Notifications, Arc<AppState>) {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let notifications = content.notifications.get_or_insert_default();
                notifications.enabled = Some(true);
                notifications.lane_gates = Some(true);
            });
        });
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
        set_notifier(crate::wait_keeping_window::notify, cx);
        app_state
    });
    (Notifications { clock, sink }, app_state)
}

async fn open_window<'a>(
    app_state: &Arc<AppState>,
    cx: &'a mut TestAppContext,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    (workspace, cx)
}

#[gpui::test]
fn with_no_window_a_wait_notice_goes_to_the_notifier(cx: &mut TestAppContext) {
    let (notifications, _app_state) = setup(cx);
    cx.update(|cx| notify("Run waits", "the environment is down", cx));
    notifications.settle(cx);
    assert_eq!(
        notifications.delivered(),
        [(
            "Run waits".to_string(),
            "the environment is down".to_string()
        )]
    );
}

#[gpui::test]
async fn in_a_window_a_wait_notice_is_a_toast_and_not_a_notification(cx: &mut TestAppContext) {
    let (notifications, app_state) = setup(cx);
    let (workspace, cx) = open_window(&app_state, cx).await;
    // Outside any window update, as the wait keeper calls it.
    cx.cx
        .update(|cx| notify("Run waits", "the environment is down", cx));
    cx.run_until_parked();
    let toasts = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
    assert_eq!(toasts, 1);
    notifications.clock.advance(BURST_WINDOW);
    cx.executor().advance_clock(BURST_WINDOW);
    cx.run_until_parked();
    assert!(notifications.delivered().is_empty());
}

#[gpui::test]
fn the_master_switch_off_sends_no_wait_notice(cx: &mut TestAppContext) {
    let (notifications, _app_state) = setup(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notifications.get_or_insert_default().enabled = Some(false);
            });
        });
        notify("Run waits", "the environment is down", cx);
    });
    notifications.settle(cx);
    assert!(notifications.delivered().is_empty());
}
