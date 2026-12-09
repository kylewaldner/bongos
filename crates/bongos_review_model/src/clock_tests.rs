use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::clock::{Clock, FakeClock};

#[test]
fn fake_clock_stays_until_told() {
    let clock = FakeClock::at_unix_seconds(1_000);
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    assert_eq!(clock.now(), start);
    assert_eq!(clock.now(), start);
    clock.advance(Duration::from_secs(180));
    assert_eq!(clock.now(), start + Duration::from_secs(180));
    assert_eq!(clock.now(), start + Duration::from_secs(180));
    clock.set(SystemTime::UNIX_EPOCH);
    assert_eq!(clock.now(), SystemTime::UNIX_EPOCH);
}

#[test]
fn fake_clock_ignores_an_overflowing_step() {
    let clock = FakeClock::at_unix_seconds(5);
    clock.advance(Duration::MAX);
    assert_eq!(clock.now(), SystemTime::UNIX_EPOCH + Duration::from_secs(5));
    assert_eq!(
        FakeClock::at_unix_seconds(u64::MAX).now(),
        SystemTime::UNIX_EPOCH
    );
}

#[test]
fn fake_clock_is_shared_as_a_trait_object() {
    let fake = Arc::new(FakeClock::at_unix_seconds(0));
    let clock: Arc<dyn Clock> = fake.clone();
    fake.advance(Duration::from_secs(60));
    assert_eq!(
        clock.now(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(60)
    );
}
