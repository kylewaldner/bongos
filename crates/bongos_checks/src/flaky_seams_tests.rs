use std::cell::Cell;
use std::rc::Rc;

use bongos_checks_model::flaky::Platform;
use bongos_pools_model::ItemState;
use gpui::TestAppContext;

use crate::ChecksError;
use crate::flaky_seams::{FlakyQueueRegistry, HostedRunner, ItemRef, NO_QUEUE, Sighting};
use crate::test_support::fakes::FakeQueue;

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
        platform: Platform::default(),
    }
}

fn item() -> ItemRef {
    ItemRef {
        queue: "flaky".to_string(),
        id: "flaky#1".to_string(),
        state: Some(ItemState::Open),
        attempts: 0,
        sightings: 1,
    }
}

#[test]
fn an_item_ref_is_written_with_the_name_of_its_state() {
    let cases = [
        (Some(ItemState::Open), "Open"),
        (Some(ItemState::Claimed), "Claimed"),
        (Some(ItemState::Done), "Done"),
        (Some(ItemState::Exhausted), "Exhausted"),
        (Some(ItemState::Closed), "Closed"),
        (None, "Missing"),
    ];
    for (state, name) in cases {
        let written = serde_json::to_string(&ItemRef { state, ..item() }).unwrap();
        assert_eq!(
            written,
            format!(
                r#"{{"queue":"flaky","id":"flaky#1","state":"{name}","attempts":0,"sightings":1}}"#
            )
        );
        let read: ItemRef = serde_json::from_str(&written).unwrap();
        assert_eq!(read.state, state);
    }
}

#[gpui::test]
async fn the_default_queue_refuses_every_call(cx: &mut TestAppContext) {
    let queue = cx.update(|cx| FlakyQueueRegistry::get(cx));
    let refusal = Err(NO_QUEUE.to_string());
    let said = |result: Result<ItemRef, ChecksError>| result.map_err(|error| error.to_string());
    assert_eq!(
        said(queue.file("flaky", &sighting()).await),
        refusal.clone()
    );
    assert_eq!(said(queue.item("flaky", "flaky#1").await), refusal.clone());
    assert_eq!(
        said(queue.reopen_counted("flaky", "flaky#1", "why").await),
        refusal.clone()
    );
    assert_eq!(
        said(queue.close("flaky", "flaky#1", "why").await),
        refusal.clone()
    );
    assert_eq!(said(queue.note("flaky", "flaky#1", "why").await), refusal);
    assert_eq!(
        queue
            .done_items("flaky")
            .await
            .map_err(|error| error.to_string()),
        Err(NO_QUEUE.to_string())
    );

    let called = Rc::new(Cell::new(false));
    queue.changed(Box::new({
        let called = called.clone();
        move |_| called.set(true)
    }));
    assert!(!called.get());
}

#[gpui::test]
async fn a_set_queue_replaces_the_default(cx: &mut TestAppContext) {
    cx.update(|cx| FlakyQueueRegistry::set(Rc::new(FakeQueue::default().answer_all(item())), cx));
    let queue = cx.update(|cx| FlakyQueueRegistry::get(cx));
    assert_eq!(queue.file("flaky", &sighting()).await.ok(), Some(item()));
    assert_eq!(queue.done_items("flaky").await.ok(), Some(Vec::new()));
}

#[gpui::test]
fn the_hosted_runner_is_off_until_set(cx: &mut TestAppContext) {
    assert!(!cx.update(|cx| HostedRunner::get(cx)));
    cx.update(|cx| HostedRunner::set(true, cx));
    assert!(cx.update(|cx| HostedRunner::get(cx)));
    cx.update(|cx| HostedRunner::set(false, cx));
    assert!(!cx.update(|cx| HostedRunner::get(cx)));
}

const LINUX_SIGHTING: &str = r#"{"check":"tests","key":"suite::case","group":null,"signature":"sig-a","task":"t1","run":null,"evidence":"r1","first_time":true,"note":null}"#;

#[test]
fn a_linux_sighting_never_writes_its_platform() {
    let written = serde_json::to_string(&sighting()).unwrap();
    assert!(!written.contains("platform"), "{written}");
    assert_eq!(written, LINUX_SIGHTING);
}

#[test]
fn a_sighting_written_before_platforms_reads_as_linux() {
    let read: Sighting = serde_json::from_str(LINUX_SIGHTING).unwrap();
    assert_eq!(read.platform, Platform::LinuxX86_64);
    assert_eq!(read, sighting());
}

#[test]
fn a_sighting_of_another_platform_writes_its_platform() {
    let other = Sighting {
        platform: Platform::TestOther,
        ..sighting()
    };
    let written = serde_json::to_string(&other).unwrap();
    assert!(
        written.ends_with(r#","platform":"test-other"}"#),
        "{written}"
    );
    assert_eq!(serde_json::from_str::<Sighting>(&written).unwrap(), other);
}
