use super::*;

#[test]
fn records_deliveries_in_order_and_clones_share() {
    let sink = FakeSink::new();
    let clone = sink.clone();
    let a = Notification::test();
    assert_eq!(sink.deliver(&a), Ok(()));
    assert_eq!(clone.deliver(&a), Ok(()));
    assert_eq!(sink.delivered(), vec![a.clone(), a]);
}

#[test]
fn fail_with_returns_error_without_recording_and_can_be_cleared() {
    let sink = FakeSink::new();
    sink.fail_with(Some(Undelivered::NoDaemon));
    assert_eq!(
        sink.deliver(&Notification::test()),
        Err(Undelivered::NoDaemon)
    );
    assert!(sink.delivered().is_empty());
    sink.fail_with(None);
    assert_eq!(sink.deliver(&Notification::test()), Ok(()));
    assert_eq!(sink.delivered().len(), 1);
}
