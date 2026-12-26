//! The inbox as a source of desktop notifications: an item that arrives in `new/` notifies once,
//! through [`bongos_notify::notify`], which applies the settings (master switch, the inbox switch
//! and the item's kind) and collapses a burst into one summary.
//!
//! The window process subscribes to the global [`Inbox`] and compares the names in `new/` of each
//! snapshot with those of the snapshot before. The first snapshot, and the first after the inbox
//! was turned off, is a baseline and notifies nothing, so starting the app never announces what
//! is already there. While notifications are off the baseline still advances, so turning them on
//! never announces what arrived meanwhile. An item that only moves from `new/` to `cur/` is not
//! new. A failed first scan stores an empty placeholder snapshot, which is not a baseline (see
//! `InboxState::showing_failed_scan`); a later failed scan emits no event, so the baseline is
//! kept. Nothing is read or written here: the entity already holds the scanned items.

use std::collections::HashSet;

use bongos_inbox_model::format::Item;
use bongos_inbox_model::maildir::Dir;
use bongos_notify::{Event, Source, Target, TargetOpeners};
use gpui::{App, Entity, Subscription, WindowHandle};
use settings::Settings as _;
use workspace::MultiWorkspace;

use crate::view::{self, InboxView};
use crate::{Inbox, InboxEvent, InboxSettings, InboxState};

/// A file in `new/` and what it parsed to; `None` for an unreadable file.
type Arrival<'a> = (String, Option<&'a Item>);

/// Starts notifying for the global inbox and registers the opener of the notifications' targets.
pub(crate) fn init(cx: &mut App) {
    TargetOpeners::register(open_notification, cx);
    if let Some(inbox) = Inbox::global(cx) {
        watch(&inbox, cx).detach();
    }
}

/// Subscribes to `inbox`: one subscription, which owns the baseline.
pub(crate) fn watch(inbox: &Entity<InboxState>, cx: &mut App) -> Subscription {
    let mut baseline: Option<HashSet<String>> = None;
    cx.subscribe(inbox, move |inbox, _: &InboxEvent, cx| {
        let state = inbox.read(cx);
        // Turned off (no snapshot) or the empty placeholder of a failed first scan: forget the
        // baseline, so the next real snapshot is a baseline again.
        let snapshot = match state.snapshot() {
            Some(snapshot) if !state.showing_failed_scan() => snapshot,
            _ => {
                baseline = None;
                return;
            }
        };
        let notifying = bongos_notify::enabled(Source::Inbox, cx);
        let current: Vec<Arrival> = (0..snapshot.len())
            .filter_map(|index| {
                let entry = &snapshot.items()[index].0;
                (entry.dir == Dir::New).then(|| {
                    let name = entry.path.file_name()?.to_string_lossy().into_owned();
                    Some((name, snapshot.item(index)))
                })?
            })
            .collect();
        let names: HashSet<String> = current.iter().map(|(name, _)| name.clone()).collect();
        // While notifications are off the baseline still advances, so turning them on (which
        // emits no event) does not announce what arrived meanwhile.
        let before = baseline.replace(names);
        if !notifying {
            return;
        }
        if let Some(before) = before {
            for (name, item) in diff(&before, current) {
                // An unreadable file has no summary to show.
                if let Some(item) = item {
                    bongos_notify::notify(event(&name, item), cx);
                }
            }
        }
    })
}

/// The arrivals whose names are not in `baseline`, in order.
pub(crate) fn diff<T>(baseline: &HashSet<String>, current: Vec<(String, T)>) -> Vec<(String, T)> {
    current
        .into_iter()
        .filter(|(name, _)| !baseline.contains(name))
        .collect()
}

/// The event for the item in file `name`. Only the summary is shown, never the body. A finished or
/// failed run takes the run's key and target, so it is the same notification as the run's own.
pub(crate) fn event(name: &str, item: &Item) -> Event {
    let run = item.target.as_deref().and_then(|t| t.strip_prefix("run:"));
    let outcome = match item.kind.replace('_', "-").as_str() {
        "run-finished" => Some("finished"),
        "run-failed" => Some("failed"),
        _ => None,
    };
    let (key, target) = match (run, outcome) {
        (Some(run), Some(outcome)) if !run.is_empty() => {
            (
                bongos_notify::run_key(run, outcome == "failed"),
                Target::Run(run.to_string()),
            )
        }
        _ => (format!("inbox:{name}"), Target::InboxItem(name.to_string())),
    };
    Event {
        source: Source::Inbox,
        kind: Some(item.kind.clone()),
        title: "Inbox".into(),
        body: item.summary.clone(),
        target: Some(target),
        key,
    }
}

/// Opens the inbox for a notification, in the active window (else the first one), with the item
/// under the cursor when the target names one. False for any other target, while the inbox is off,
/// or when no window is open.
fn open_notification(target: &Target, cx: &mut App) -> bool {
    let name = match target {
        Target::InboxItem(name) => Some(name.clone()),
        Target::Inbox => None,
        _ => return false,
    };
    if !InboxSettings::get_global(cx).enabled {
        return false;
    }
    let Some(window) = notification_window(cx) else {
        return false;
    };
    window
        .update(cx, |multi, window, cx| {
            window.activate_window();
            multi.workspace().update(cx, |workspace, cx| {
                view::open(workspace, window, cx);
                let shown = workspace.items_of_type::<InboxView>(cx).next();
                if let (Some(name), Some(inbox_view)) = (name, shown) {
                    inbox_view.update(cx, |inbox_view, cx| select(inbox_view, &name, cx));
                }
            });
        })
        .is_ok()
}

fn notification_window(cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    cx.active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<MultiWorkspace>())
        })
}

/// Puts the cursor on the row of the item in file `name`, when the list shows it.
fn select(view: &mut InboxView, name: &str, cx: &mut gpui::Context<InboxView>) {
    let unique = name.split_once(":2,").map_or(name, |(unique, _)| unique);
    let Some(cursor) = view.cursor() else {
        return;
    };
    let Some(row) = view
        .rows()
        .iter()
        .position(|row| row.item.as_ref().is_some_and(|(u, _)| u == unique))
    else {
        return;
    };
    view.move_cursor(row as isize - cursor as isize, cx);
}
