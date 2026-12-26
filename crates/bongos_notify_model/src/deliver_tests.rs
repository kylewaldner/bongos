use super::*;
use crate::event::{Event, Source};
use crate::fake::FakeSink;

fn note() -> Notification {
    Notification::from_event(
        &Event {
            source: Source::Runs,
            kind: None,
            title: "Run done".into(),
            body: "all green".into(),
            target: None,
            key: "k".into(),
        },
        false,
    )
}

fn failing(reason: Undelivered) -> FakeSink {
    let sink = FakeSink::new();
    sink.fail_with(Some(reason));
    sink
}

#[test]
fn chain_returns_first_success() {
    let a = failing(Undelivered::NoDaemon);
    let b = FakeSink::new();
    let c = FakeSink::new();
    let chain = Chain::new(vec![Arc::new(a), Arc::new(b.clone()), Arc::new(c.clone())]);
    assert_eq!(chain.deliver(&note()), Ok(()));
    assert_eq!(b.delivered().len(), 1);
    assert!(c.delivered().is_empty());
}

#[test]
fn a_fallback_delivery_keeps_the_earlier_reason() {
    let b = FakeSink::new();
    let chain = Chain::new(vec![
        Arc::new(failing(Undelivered::PermissionDenied)),
        Arc::new(b.clone()),
    ]);
    assert_eq!(
        chain.deliver_noted(&note()),
        Ok(Some(Undelivered::PermissionDenied))
    );
    assert_eq!(b.delivered().len(), 1);
    let clean = Chain::new(vec![Arc::new(FakeSink::new())]);
    assert_eq!(clean.deliver_noted(&note()), Ok(None));
}

#[test]
fn all_failing_returns_first_reason() {
    let chain = Chain::new(vec![
        Arc::new(failing(Undelivered::NoSessionBus)),
        Arc::new(failing(Undelivered::NoDaemon)),
    ]);
    assert_eq!(chain.deliver(&note()), Err(Undelivered::NoSessionBus));
    assert_eq!(log_line(&note()), "notifications: Run done: all green");
}

#[test]
fn empty_chain_fails_with_no_sink() {
    let chain = Chain::new(Vec::new());
    assert_eq!(
        chain.deliver(&note()),
        Err(Undelivered::Failed("no sink".into()))
    );
}
