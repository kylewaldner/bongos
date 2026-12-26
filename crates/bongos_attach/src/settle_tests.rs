//! `attach_wait_settled` against test windows, on the test executor's fake clock.

use std::cell::Cell;
use std::rc::Rc;

use bongos_work_model::AgentDrivenWindows;
use gpui::{AnyWindowHandle, AppContext as _, TestAppContext};
use serde_json::json;

use super::*;
use crate::input::tests::open_probe;

fn id(window: AnyWindowHandle) -> u64 {
    window.window_id().as_u64()
}

async fn settle(cx: &mut TestAppContext, input: Value) -> Result<AttachSettleOutput, String> {
    let outcome = cx.update(|cx| wait_settled(input, cx)).await?;
    let text = outcome[0]["text"].as_str().unwrap_or_default().to_string();
    Ok(serde_json::from_str(&text).unwrap())
}

fn draw_count(cx: &mut TestAppContext, window: AnyWindowHandle) -> u64 {
    cx.update_window(window, |_, window, _| window.draw_count())
        .unwrap()
}

fn marked(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update(|cx| {
        cx.try_global::<AgentDrivenWindows>()
            .is_some_and(|marks| marks.contains(window.window_id()))
    })
}

/// Keeps `window` dirty, refreshing it every 10 ms of fake time, until `stop` is set.
fn keep_dirty(cx: &mut TestAppContext, window: AnyWindowHandle, stop: Rc<Cell<bool>>) {
    cx.update(|cx| {
        let executor = cx.background_executor().clone();
        cx.spawn(async move |cx| {
            while !stop.get() {
                if cx
                    .update_window(window, |_, window, _| window.refresh())
                    .is_err()
                {
                    break;
                }
                executor.timer(Duration::from_millis(10)).await;
            }
        })
        .detach();
    });
}

#[gpui::test]
async fn a_still_window_settles_at_the_second_quiet_look(cx: &mut TestAppContext) {
    let (window, _) = open_probe(cx);
    let before = draw_count(cx, window);
    let answer = settle(cx, json!({ "window": id(window) })).await.unwrap();
    assert!(answer.settled);
    assert!(
        answer.waited_ms <= 2 * POLL.as_millis() as u64,
        "{answer:?}"
    );
    assert!(draw_count(cx, window) <= before + 1);
    assert!(!marked(cx, window), "settling is not agent input");
}

#[gpui::test]
async fn a_window_kept_dirty_does_not_settle_and_says_how_long_it_waited(cx: &mut TestAppContext) {
    let (window, _) = open_probe(cx);
    let stop = Rc::new(Cell::new(false));
    keep_dirty(cx, window, stop.clone());
    let before = draw_count(cx, window);
    let answer = settle(cx, json!({ "window": id(window), "timeout_ms": 300 }))
        .await
        .unwrap();
    assert!(!answer.settled);
    assert_eq!(answer.waited_ms, 300);
    assert!(
        draw_count(cx, window) > before,
        "each look drew the refresh"
    );
    stop.set(true);
    cx.run_until_parked();

    let answer = settle(cx, json!({ "window": id(window) })).await.unwrap();
    assert!(answer.settled, "still once the refreshes stop");
}

/// The test app draws a window as it opens, so a window with no frame cannot be made here; a
/// window opened in the same update as the call has a frame and settles.
#[gpui::test]
async fn a_window_opened_with_the_call_has_a_frame_and_settles(cx: &mut TestAppContext) {
    let task = cx.update(|cx| {
        let window = cx
            .open_window(Default::default(), |_, cx| {
                cx.new(crate::input::tests::ProbeView::new)
            })
            .unwrap();
        wait_settled(json!({ "window": id(window.into()) }), cx)
    });
    let content = task.await.unwrap();
    let answer: AttachSettleOutput =
        serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert!(answer.settled);
    let window = cx.update(|cx| cx.windows()[0]);
    assert!(draw_count(cx, window) >= 1);
}

#[gpui::test]
async fn running_attach_work_keeps_a_window_unsettled_and_a_timeout_leaves_nothing_running(
    cx: &mut TestAppContext,
) {
    let (window, _) = open_probe(cx);
    let (release, released) = smol::channel::bounded::<()>(1);
    let tracked = cx.update(|cx| {
        let work = cx.spawn(async move |_| {
            released.recv().await.ok();
            Ok(Vec::new())
        });
        track(work, cx)
    });
    assert_eq!(cx.update(|cx| running_work(cx)), 1);

    let answer = settle(cx, json!({ "window": id(window), "timeout_ms": 200 }))
        .await
        .unwrap();
    assert!(!answer.settled);
    assert_eq!(answer.waited_ms, 200);
    assert_eq!(
        cx.update(|cx| running_work(cx)),
        1,
        "the timeout ended only the settle call"
    );

    release.send(()).await.unwrap();
    assert_eq!(tracked.await, Ok(Vec::new()));
    assert_eq!(cx.update(|cx| running_work(cx)), 0);
    let answer = settle(cx, json!({ "window": id(window) })).await.unwrap();
    assert!(answer.settled);
    assert!(!marked(cx, window), "settling is not agent input");
}

#[gpui::test]
async fn dropped_attach_work_stops_counting(cx: &mut TestAppContext) {
    let tracked = cx.update(|cx| track(Task::ready(Ok(Vec::new())), cx));
    assert_eq!(cx.update(|cx| running_work(cx)), 1);
    drop(tracked);
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| running_work(cx)), 0);
}

/// The server answers one call at a time, so a call queued behind a settle call waits at most
/// the longest timeout.
#[gpui::test]
async fn a_settle_call_waits_at_most_the_longest_timeout(cx: &mut TestAppContext) {
    let (window, _) = open_probe(cx);
    let stop = Rc::new(Cell::new(false));
    keep_dirty(cx, window, stop.clone());
    let long =
        cx.update(|cx| wait_settled(json!({ "window": id(window), "timeout_ms": 1_000_000 }), cx));
    let short =
        cx.update(|cx| wait_settled(json!({ "window": id(window), "timeout_ms": 100 }), cx));
    let mut waited = Vec::new();
    for task in [short, long] {
        let content = task.await.unwrap();
        let answer: AttachSettleOutput =
            serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert!(!answer.settled);
        waited.push(answer.waited_ms);
    }
    stop.set(true);
    cx.run_until_parked();
    assert_eq!(
        waited,
        vec![100, MAX_TIMEOUT_MS],
        "the short call is not held by the long one, and the long one is cut to the maximum"
    );
}

#[gpui::test]
async fn a_closed_window_is_not_found(cx: &mut TestAppContext) {
    let (window, _) = open_probe(cx);
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        settle(cx, json!({ "window": id(window) }))
            .await
            .unwrap_err(),
        WINDOW_NOT_FOUND
    );
}
