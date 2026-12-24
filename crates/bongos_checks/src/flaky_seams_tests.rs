use std::cell::Cell;
use std::rc::Rc;

use gpui::{App, Task, TestAppContext};

use crate::flaky_seams::{
    FlakyItemState, FlakyQueue, FlakyQueueRegistry, HostedRunner, ItemRef, NO_QUEUE, Sighting,
};

fn sighting() -> Sighting {
    Sighting {
        check: "tests".to_string(),
        key: "suite::case".to_string(),
        group: None,
        signature: "sig-a".to_string(),
        task: "t1".to_string(),
        run: None,
        evidence: "r1".to_string(),
        first_time: true,
        note: None,
    }
}

fn item() -> ItemRef {
    ItemRef {
        queue: "flaky".to_string(),
        id: "flaky#1".to_string(),
        state: FlakyItemState::Open,
        attempts: 0,
        sightings: 1,
    }
}

#[gpui::test]
async fn the_default_queue_refuses_every_call(cx: &mut TestAppContext) {
    let queue = cx.update(|cx| FlakyQueueRegistry::get(cx));
    let refusal = Err(NO_QUEUE.to_string());
    assert_eq!(queue.file("flaky", &sighting()).await, refusal.clone());
    assert_eq!(queue.item("flaky", "flaky#1").await, refusal.clone());
    assert_eq!(
        queue.reopen_counted("flaky", "flaky#1", "why").await,
        refusal.clone()
    );
    assert_eq!(queue.close("flaky", "flaky#1", "why").await, refusal);
    assert_eq!(queue.done_items("flaky").await, Err(NO_QUEUE.to_string()));

    let called = Rc::new(Cell::new(false));
    queue.changed(Box::new({
        let called = called.clone();
        move |_| called.set(true)
    }));
    assert!(!called.get());
}

struct FixedQueue;

impl FlakyQueue for FixedQueue {
    fn file(&self, _queue: &str, _sighting: &Sighting) -> Task<Result<ItemRef, String>> {
        Task::ready(Ok(item()))
    }
    fn item(&self, _queue: &str, _id: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Ok(item()))
    }
    fn reopen_counted(&self, _queue: &str, _id: &str, _why: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Ok(item()))
    }
    fn close(&self, _queue: &str, _id: &str, _why: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Ok(item()))
    }
    fn note(&self, _queue: &str, _id: &str, _note: &str) -> Task<Result<ItemRef, String>> {
        Task::ready(Ok(item()))
    }
    fn done_items(&self, _queue: &str) -> Task<Result<Vec<(ItemRef, String)>, String>> {
        Task::ready(Ok(Vec::new()))
    }
    fn changed(&self, _callback: Box<dyn Fn(&mut App)>) {}
}

#[gpui::test]
async fn a_set_queue_replaces_the_default(cx: &mut TestAppContext) {
    cx.update(|cx| FlakyQueueRegistry::set(Rc::new(FixedQueue), cx));
    let queue = cx.update(|cx| FlakyQueueRegistry::get(cx));
    assert_eq!(queue.file("flaky", &sighting()).await, Ok(item()));
    assert_eq!(queue.done_items("flaky").await, Ok(Vec::new()));
}

#[gpui::test]
fn the_hosted_runner_is_off_until_set(cx: &mut TestAppContext) {
    assert!(!cx.update(|cx| HostedRunner::get(cx)));
    cx.update(|cx| HostedRunner::set(true, cx));
    assert!(cx.update(|cx| HostedRunner::get(cx)));
    cx.update(|cx| HostedRunner::set(false, cx));
    assert!(!cx.update(|cx| HostedRunner::get(cx)));
}
