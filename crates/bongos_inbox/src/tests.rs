//! Helpers the view tests share: an inbox over a real directory and waits for it.

use super::*;
use bongos_inbox_model::format::{self, Item};
use chrono::{TimeZone as _, Utc};
use fs::RealFs;
use futures::channel::mpsc;
use futures::{FutureExt as _, StreamExt as _, select_biased};
use gpui::{AppContext as _, Entity, Task, TestAppContext, UpdateGlobal as _};
use std::path::Path;
use std::time::Duration;

/// How long a test waits for something it expects before failing, well past the watcher latency
/// and a scan on a loaded machine.
pub(crate) const HANG_GUARD: Duration = Duration::from_secs(10);

#[allow(dead_code)]
pub(crate) fn item_text(summary: &str) -> String {
    format::render(&item(summary))
}

pub(crate) fn item(summary: &str) -> Item {
    Item {
        version: 1,
        kind: "note".into(),
        created: Utc.with_ymd_and_hms(2026, 11, 11, 3, 12, 45).unwrap(),
        source: "agent/test".into(),
        group: None,
        target: None,
        summary: summary.into(),
        actions: vec!["accept".into()],
        extra: Vec::new(),
        body: format!("Body of {summary}.\n"),
        body_loaded: true,
    }
}

pub(crate) fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.inbox.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

pub(crate) fn real_inbox(cx: &mut TestAppContext, root: &Path) -> Entity<InboxState> {
    cx.executor().allow_parking();
    let fs: Arc<dyn Fs> = Arc::new(RealFs::new(None, cx.executor()));
    let root = root.to_path_buf();
    cx.new(|cx| {
        let timer: RescanTimer =
            Arc::new(|_: &gpui::BackgroundExecutor| futures::stream::pending().boxed());
        let mut state = InboxState::new(fs, InboxDirs::at(root), timer, cx);
        wire(&mut state);
        state
    })
}

/// Waits for `check` to hold, looking again after every `InboxEvent` (and every stats change,
/// which notifies), and fails after [`HANG_GUARD`].
pub(crate) async fn wait_for(
    cx: &mut TestAppContext,
    inbox: &Entity<InboxState>,
    what: &str,
    check: impl Fn(&InboxState) -> bool,
) {
    let (sender, mut receiver) = mpsc::unbounded::<()>();
    let _subscriptions = cx.update(|cx| {
        let on_event = sender.clone();
        [
            cx.subscribe(inbox, move |_, _: &InboxEvent, _| {
                on_event.unbounded_send(()).ok();
            }),
            cx.observe(inbox, move |_, _| {
                sender.unbounded_send(()).ok();
            }),
        ]
    });
    let mut guard = cx.executor().timer(HANG_GUARD).fuse();
    loop {
        if inbox.read_with(cx, |inbox, _| check(inbox)) {
            return;
        }
        select_biased! {
            _ = receiver.next() => {}
            _ = guard => panic!("timed out waiting for {what}"),
        }
    }
}

/// Waits for an operation to finish, failing after [`HANG_GUARD`].
pub(crate) async fn outcome_of(cx: &mut TestAppContext, task: Task<OpOutcome>) -> OpOutcome {
    let mut guard = cx.executor().timer(HANG_GUARD).fuse();
    let mut task = task.fuse();
    select_biased! {
        outcome = task => outcome,
        _ = guard => panic!("timed out waiting for an operation"),
    }
}

/// The unique and inode of the item with `summary` in the snapshot.
pub(crate) fn key_of(inbox: &InboxState, summary: &str) -> (String, u64) {
    let snapshot = inbox.snapshot().unwrap();
    let index = (0..snapshot.len())
        .find(|index| {
            snapshot
                .item(*index)
                .is_some_and(|item| item.summary == summary)
        })
        .unwrap_or_else(|| panic!("no item {summary}"));
    let entry = &snapshot.items()[index].0;
    (entry.unique.clone(), entry.inode)
}
