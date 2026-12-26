//! The inbox as a notification source, over a real maildir in a temporary directory and the
//! notifier's fake clock and sink.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use bongos_notify::{Event, NotificationSettings, Source, Target};
use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink, InboxKinds, Policy};
use gpui::TestAppContext;
use settings::Settings as _;
use tempfile::TempDir;

use super::notify::{diff, event, watch};
use super::tests::{item, set_enabled, wait_for};
use super::*;

struct Harness {
    clock: FakeClock,
    sink: FakeSink,
    inbox: Entity<InboxState>,
    root: PathBuf,
    _temp: TempDir,
}

fn on() -> Policy {
    Policy {
        enabled: true,
        inbox: true,
        runs: true,
        ..Policy::default()
    }
}

fn set_policy(policy: Policy, cx: &mut TestAppContext) {
    cx.update(|cx| NotificationSettings::override_global(NotificationSettings { policy }, cx));
}

/// An enabled inbox over a temporary maildir that already holds `existing` items, watched by the
/// notification source from before its first scan. Returns once that scan is in.
async fn harness(existing: &[Item], cx: &mut TestAppContext) -> Harness {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    cx.update(|cx| {
        workspace::AppState::test(cx);
        InboxSettings::register(cx);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
    });
    set_enabled(cx, true);
    set_policy(on(), cx);
    assert!(cx.update(|cx| bongos_notify::enabled(Source::Inbox, cx)));
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("inbox");
    for item in existing {
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        std::fs::create_dir_all(root.join(NEW)).unwrap();
        maildir::deliver(&root, item).unwrap();
    }
    let inbox = super::tests::real_inbox(cx, &root);
    cx.update(|cx| watch(&inbox, cx).detach());
    wait_for(cx, &inbox, "the first scan", |inbox| {
        inbox.snapshot().is_some()
    })
    .await;
    Harness {
        clock,
        sink,
        inbox,
        root,
        _temp: temp,
    }
}

impl Harness {
    fn deliver(&self, item: &Item) -> PathBuf {
        maildir::deliver(&self.root, item).unwrap()
    }

    async fn wait_items(&self, count: usize, cx: &mut TestAppContext) {
        wait_for(cx, &self.inbox, &format!("{count} items"), |inbox| {
            inbox
                .snapshot()
                .is_some_and(|snapshot| snapshot.len() == count)
        })
        .await;
    }

    /// Moves the fake clock and the executor's together, then runs what became ready.
    fn advance(&self, by: Duration, cx: &mut TestAppContext) {
        self.clock.advance(by);
        cx.executor().advance_clock(by);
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

#[gpui::test]
async fn the_first_snapshot_is_a_baseline_and_sends_nothing(cx: &mut TestAppContext) {
    let h = harness(&[item("already here"), item("also here")], cx).await;
    h.wait_items(2, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert!(h.delivered().is_empty());
}

#[gpui::test]
async fn a_new_item_sends_its_summary_and_never_its_body(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    let mut new = item("Deploy finished");
    new.body = "SECRET-BODY-TEXT\n".into();
    new.extra = vec![("x-note".into(), "SECRET-EXTRA".into())];
    h.deliver(&new);
    h.wait_items(1, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(
        h.delivered(),
        [("Inbox".to_string(), "Deploy finished".to_string())]
    );
    let all = format!("{:?}", h.sink.delivered());
    assert!(!all.contains("SECRET"), "{all}");
}

#[gpui::test]
async fn moving_an_item_to_cur_sends_nothing(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    let path = h.deliver(&item("to be read"));
    h.wait_items(1, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(h.delivered().len(), 1);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    std::fs::rename(&path, h.root.join(CUR).join(format!("{name}:2,S"))).unwrap();
    wait_for(cx, &h.inbox, "the item in cur", |inbox| {
        inbox
            .snapshot()
            .is_some_and(|s| s.items().iter().all(|(e, _)| e.dir == maildir::Dir::Cur))
    })
    .await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(h.delivered().len(), 1);
}

#[gpui::test]
async fn a_kind_switched_off_sends_nothing(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    set_policy(
        Policy {
            inbox_kinds: InboxKinds {
                other: false,
                ..InboxKinds::default()
            },
            ..on()
        },
        cx,
    );
    h.deliver(&item("a note"));
    h.wait_items(1, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert!(h.delivered().is_empty());
}

#[gpui::test]
async fn a_finished_run_item_is_the_notification_of_the_run(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    cx.update(|cx| {
        bongos_notify::notify(
            Event {
                source: Source::Inbox,
                kind: Some("run-finished".into()),
                title: "Run".into(),
                body: "r1 finished".into(),
                target: Some(Target::Run("r1".into())),
                key: "run:r1:finished".into(),
            },
            cx,
        );
    });
    let mut done = item("r1 finished");
    done.kind = "run-finished".into();
    done.target = Some("run:r1".into());
    h.deliver(&done);
    h.wait_items(1, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(
        h.delivered(),
        [("Run".to_string(), "r1 finished".to_string())]
    );
}

#[gpui::test]
async fn notifications_switched_off_and_on_again_keep_older_items_quiet(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    set_policy(Policy::default(), cx);
    h.deliver(&item("while off"));
    h.wait_items(1, cx).await;
    // A settings change emits no inbox event.
    set_policy(on(), cx);
    h.advance(BURST_WINDOW * 2, cx);
    assert!(h.delivered().is_empty());
    h.deliver(&item("after on"));
    h.wait_items(2, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(
        h.delivered(),
        [("Inbox".to_string(), "after on".to_string())]
    );
}

#[gpui::test]
async fn a_kind_switched_back_on_keeps_older_items_quiet(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    set_policy(
        Policy {
            inbox_kinds: InboxKinds {
                other: false,
                ..InboxKinds::default()
            },
            ..on()
        },
        cx,
    );
    h.deliver(&item("while off"));
    h.wait_items(1, cx).await;
    set_policy(on(), cx);
    h.advance(BURST_WINDOW * 2, cx);
    assert!(h.delivered().is_empty());
    h.deliver(&item("after on"));
    h.wait_items(2, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(
        h.delivered(),
        [("Inbox".to_string(), "after on".to_string())]
    );
}

#[gpui::test]
async fn a_failed_first_scan_is_not_a_baseline(cx: &mut TestAppContext) {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    cx.update(|cx| {
        workspace::AppState::test(cx);
        InboxSettings::register(cx);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
    });
    set_enabled(cx, true);
    set_policy(on(), cx);
    let temp = TempDir::new().unwrap();
    // A file where the maildir should be: the first scan fails.
    let root = std::fs::canonicalize(temp.path()).unwrap().join("inbox");
    std::fs::write(&root, "not a directory").unwrap();
    let inbox = super::tests::real_inbox(cx, &root);
    cx.update(|cx| watch(&inbox, cx).detach());
    wait_for(cx, &inbox, "the failed first scan", |inbox| {
        inbox.snapshot().is_some()
    })
    .await;
    assert!(inbox.read_with(cx, |inbox, _| inbox.showing_failed_scan()));
    cx.run_until_parked();
    assert!(sink.delivered().is_empty());

    // The maildir recovers empty: that is the baseline. One delivery after it is announced.
    std::fs::remove_file(&root).unwrap();
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    std::fs::create_dir_all(root.join(NEW)).unwrap();
    inbox.update(cx, |inbox, _| inbox.refresh());
    wait_for(cx, &inbox, "the recovered scan", |inbox| {
        !inbox.showing_failed_scan()
    })
    .await;
    maildir::deliver(&root, &item("after recovery")).unwrap();
    wait_for(cx, &inbox, "the delivered item", |inbox| {
        inbox.snapshot().is_some_and(|snapshot| snapshot.len() == 1)
    })
    .await;
    clock.advance(BURST_WINDOW * 2);
    cx.executor().advance_clock(BURST_WINDOW * 2);
    cx.run_until_parked();
    assert_eq!(sink.delivered().len(), 1);
}

#[gpui::test]
async fn items_arriving_while_the_inbox_is_off_stay_quiet_when_it_comes_on(
    cx: &mut TestAppContext,
) {
    let h = harness(&[item("before")], cx).await;
    set_enabled(cx, false);
    set_policy(on(), cx);
    wait_for(cx, &h.inbox, "the inbox off", |inbox| {
        inbox.snapshot().is_none()
    })
    .await;
    h.deliver(&item("while off"));
    set_enabled(cx, true);
    set_policy(on(), cx);
    h.wait_items(2, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert!(h.delivered().is_empty());
    h.deliver(&item("after on"));
    h.wait_items(3, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(h.delivered().len(), 1);
}

#[gpui::test]
async fn five_items_give_one_summary(cx: &mut TestAppContext) {
    let h = harness(&[], cx).await;
    for n in 0..5 {
        h.deliver(&item(&format!("item {n}")));
    }
    h.wait_items(5, cx).await;
    h.advance(BURST_WINDOW * 2, cx);
    assert_eq!(
        h.delivered(),
        [("bongos".to_string(), "5 new inbox items".to_string())]
    );
}

#[test]
fn the_diff_lists_names_missing_from_the_baseline_in_order() {
    let baseline: HashSet<String> = ["a", "b"].map(String::from).into();
    let current = vec![
        ("c".to_string(), 3),
        ("a".to_string(), 1),
        ("d".to_string(), 4),
    ];
    assert_eq!(
        diff(&baseline, current),
        [("c".to_string(), 3), ("d".to_string(), 4)]
    );
    // A later failed scan emits no event, so the baseline is untouched and a later snapshot still
    // compares against it: what was there before is not new.
    assert!(diff(&baseline, vec![("b".to_string(), 2)]).is_empty());
}

#[test]
fn a_run_item_takes_the_run_key_and_other_items_the_inbox_key() {
    let mut run = item("done");
    run.kind = "run_failed".into();
    run.target = Some("run:r9".into());
    let e = event("name1", &run);
    assert_eq!(e.key, "run:r9:failed");
    assert_eq!(e.target, Some(Target::Run("r9".into())));
    assert_eq!(e.body, "done");
    run.kind = "note".into();
    let e = event("name1", &run);
    assert_eq!(e.key, "inbox:name1");
    assert_eq!(e.target, Some(Target::InboxItem("name1".into())));
    run.kind = "run-finished".into();
    run.target = None;
    assert_eq!(event("name2", &run).key, "inbox:name2");
}
