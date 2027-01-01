use super::*;
use bongos_core::time::Timestamp;
use std::time::Duration;

#[test]
fn fake_clock_starts_at_zero_and_advances() {
    let clock = FakeClock::new();
    assert_eq!(clock.elapsed(), Duration::ZERO);
    clock.advance(Duration::from_secs(2));
    clock.advance(Duration::from_millis(500));
    assert_eq!(clock.elapsed(), Duration::from_millis(2500));
}

#[test]
fn fake_clock_set_and_clones_share_time() {
    let clock = FakeClock::new();
    let other = clock.clone();
    clock.set(Timestamp::from_unix_millis(10_000));
    assert_eq!(other.now(), Timestamp::from_unix_millis(10_000));
    other.advance(Duration::from_secs(1));
    assert_eq!(clock.now(), Timestamp::from_unix_millis(11_000));
}

#[test]
fn fake_clock_is_usable_as_trait_object_across_threads() {
    let clock = FakeClock::new();
    let boxed: std::sync::Arc<dyn Clock> = std::sync::Arc::new(clock.clone());
    let handle = std::thread::spawn({
        let boxed = boxed.clone();
        move || boxed.now()
    });
    clock.set(Timestamp::from_unix_millis(1_000));
    let _ = handle.join().is_ok();
    assert_eq!(boxed.now(), Timestamp::from_unix_millis(1_000));
}
