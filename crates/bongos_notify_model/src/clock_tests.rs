use super::*;
use std::time::Duration;

#[test]
fn fake_clock_starts_at_zero_and_advances() {
    let clock = FakeClock::new();
    assert_eq!(clock.now(), Duration::ZERO);
    clock.advance(Duration::from_secs(2));
    clock.advance(Duration::from_millis(500));
    assert_eq!(clock.now(), Duration::from_millis(2500));
}

#[test]
fn fake_clock_set_and_clones_share_time() {
    let clock = FakeClock::new();
    let other = clock.clone();
    clock.set(Duration::from_secs(10));
    assert_eq!(other.now(), Duration::from_secs(10));
    other.advance(Duration::from_secs(1));
    assert_eq!(clock.now(), Duration::from_secs(11));
}

#[test]
fn fake_clock_is_usable_as_trait_object_across_threads() {
    let clock = FakeClock::new();
    let boxed: std::sync::Arc<dyn Clock> = std::sync::Arc::new(clock.clone());
    let handle = std::thread::spawn({
        let boxed = boxed.clone();
        move || boxed.now()
    });
    clock.set(Duration::from_secs(1));
    let _ = handle.join().is_ok();
    assert_eq!(boxed.now(), Duration::from_secs(1));
}
