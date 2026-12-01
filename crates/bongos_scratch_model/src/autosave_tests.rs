use std::time::{Duration, Instant};

use crate::autosave::Autosave;

const DELAY: Duration = Duration::from_secs(1);

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn is_due(autosave: &Autosave, now: Instant) -> bool {
    autosave.due(now).is_some_and(|due| due <= now)
}

/// Starts and finishes a write at `now`; returns whether a write was due.
fn write_if_due(autosave: &mut Autosave, now: Instant, ok: bool) -> bool {
    if !is_due(autosave, now) {
        return false;
    }
    autosave.write_started(autosave.version());
    autosave.write_finished(ok, now);
    true
}

#[test]
fn hundred_edits_fifty_ms_apart_write_at_most_three_times() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    let mut writes = 0;
    for step in 0..200u64 {
        let now = base + ms(50 * step);
        if write_if_due(&mut autosave, now, true) {
            writes += 1;
        }
        if step < 100 {
            autosave.edited(now);
        }
    }
    assert!(writes <= 3, "{writes} writes");
    assert!(writes >= 1);
    assert!(!autosave.pending());
}

#[test]
fn one_edit_writes_after_the_delay() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    assert!(autosave.pending());
    assert_eq!(autosave.due(base), Some(base + DELAY));
    assert!(!is_due(&autosave, base + DELAY - ms(1)));
    assert!(is_due(&autosave, base + DELAY));
    assert!(write_if_due(&mut autosave, base + DELAY, true));
    assert!(!autosave.pending());
    assert_eq!(autosave.due(base + DELAY * 10), None);
}

#[test]
fn continuous_typing_writes_at_twice_the_delay() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    let mut step = 0;
    while base + ms(100 * step) < base + DELAY * 2 {
        let now = base + ms(100 * step);
        autosave.edited(now);
        assert_eq!(autosave.due(now), Some((now + DELAY).min(base + DELAY * 2)));
        assert!(!is_due(&autosave, now));
        step += 1;
    }
    assert!(!is_due(&autosave, base + DELAY * 2 - ms(1)));
    assert!(write_if_due(&mut autosave, base + DELAY * 2, true));

    // Typing on, the next write comes twice the delay after the first edit past the write.
    autosave.edited(base + DELAY * 2 + ms(100));
    autosave.edited(base + DELAY * 3);
    autosave.edited(base + DELAY * 4);
    assert_eq!(
        autosave.due(base + DELAY * 4),
        Some(base + DELAY * 4 + ms(100))
    );
}

#[test]
fn flush_makes_a_write_due_now() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    autosave.flush();
    let now = base + ms(10);
    assert!(autosave.due(now).is_some_and(|due| due <= now));
    assert!(write_if_due(&mut autosave, now, true));
    assert!(!autosave.pending());
}

#[test]
fn edit_during_write_gives_exactly_one_more_write() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    autosave.write_started(autosave.version());
    assert_eq!(autosave.due(base + DELAY), None);
    autosave.edited(base + DELAY + ms(100));
    autosave.edited(base + DELAY + ms(200));
    assert_eq!(autosave.due(base + DELAY + ms(200)), None);
    autosave.write_finished(true, base + DELAY + ms(300));
    assert!(autosave.pending());
    assert_eq!(
        autosave.due(base + DELAY + ms(300)),
        Some(base + DELAY * 2 + ms(200))
    );

    let mut writes = 0;
    for step in 0..100u64 {
        if write_if_due(&mut autosave, base + DELAY + ms(300 + 50 * step), true) {
            writes += 1;
        }
    }
    assert_eq!(writes, 1);
    assert!(!autosave.pending());
}

#[test]
fn failed_write_stays_pending_and_is_due_one_delay_later() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    // Edits long enough ago that a stale cap would make the retry due at once.
    autosave.edited(base);
    autosave.edited(base + ms(900));
    autosave.write_started(autosave.version());
    let failed_at = base + DELAY * 5;
    autosave.write_finished(false, failed_at);
    assert!(autosave.pending());
    assert_eq!(autosave.due(failed_at), Some(failed_at + DELAY));
    assert!(!is_due(&autosave, failed_at + DELAY - ms(1)));
    assert!(write_if_due(&mut autosave, failed_at + DELAY, true));
    assert!(!autosave.pending());
}

#[test]
fn no_edit_no_write() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    assert!(!autosave.pending());
    for step in 0..100u64 {
        assert_eq!(autosave.due(base + ms(100 * step)), None);
    }
    autosave.flush();
    assert_eq!(autosave.due(base + DELAY * 20), None);
}

#[test]
fn edit_during_failed_write_keeps_everything_and_retries_one_delay_later() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    autosave.write_started(autosave.version());
    autosave.edited(base + ms(500));
    let failed_at = base + ms(600);
    autosave.write_finished(false, failed_at);
    assert_eq!(autosave.due(failed_at), Some(failed_at + DELAY));

    // The retry covers both edits.
    autosave.write_started(autosave.version());
    autosave.write_finished(true, failed_at + DELAY);
    assert!(!autosave.pending());
}

#[test]
fn flush_during_write_makes_later_edits_due_when_it_finishes() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    autosave.write_started(autosave.version());
    autosave.edited(base + ms(100));
    autosave.flush();
    assert_eq!(autosave.due(base + ms(100)), None);
    let finished = base + ms(200);
    autosave.write_finished(true, finished);
    assert!(autosave.due(finished).is_some_and(|due| due <= finished));
}

#[test]
fn flush_during_write_with_no_later_edits_writes_nothing_more() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.edited(base);
    autosave.write_started(autosave.version());
    autosave.flush();
    autosave.write_finished(true, base + ms(100));
    assert!(!autosave.pending());
    assert_eq!(autosave.due(base + ms(100)), None);
}

#[test]
fn write_finished_with_nothing_in_flight_is_a_no_op() {
    let base = Instant::now();
    let mut autosave = Autosave::new(DELAY);
    autosave.write_finished(true, base);
    autosave.write_finished(false, base);
    assert!(!autosave.pending());
    assert_eq!(autosave.due(base), None);

    autosave.edited(base);
    autosave.write_finished(true, base + ms(10));
    assert!(autosave.pending());
    assert_eq!(autosave.due(base + ms(10)), Some(base + DELAY));
}
