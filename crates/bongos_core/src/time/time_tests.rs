use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::time::{
    AgeStyle, AsyncClock, Clock, DurationStyle, FakeClock, Timestamp, format_age, format_duration,
    format_duration_short, format_optional_age, parse_duration,
};

#[test]
fn durations_allow_seconds() {
    assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
    assert_eq!(parse_duration("4h"), Ok(Duration::from_secs(14_400)));
    assert!(parse_duration("0h").is_err());
    assert!(parse_duration("h").is_err());
    assert!(parse_duration("99999999999999999999d").is_err());
}

#[test]
fn every_duration_style_writes_the_text_of_its_view() {
    let ms = Duration::from_millis;
    let secs = Duration::from_secs;
    let rows = [
        // The supervision estimates, to the nearest minute.
        (DurationStyle::Spaced, ms(0), "0 m"),
        (DurationStyle::Spaced, ms(29_999), "0 m"),
        (DurationStyle::Spaced, ms(30_000), "1 m"),
        (DurationStyle::Spaced, secs(50 * 60), "50 m"),
        (DurationStyle::Spaced, secs(2 * 3600), "2 h"),
        (DurationStyle::Spaced, secs(100 * 60), "1 h 40 m"),
        (DurationStyle::Spaced, secs(200 * 60), "3 h 20 m"),
        // The checks section.
        (DurationStyle::MillisMinSec, ms(0), "0ms"),
        (DurationStyle::MillisMinSec, ms(450), "450ms"),
        (DurationStyle::MillisMinSec, ms(45_900), "45s"),
        (DurationStyle::MillisMinSec, ms(65_000), "1m 5s"),
        (DurationStyle::MillisMinSec, secs(7500), "125m 0s"),
        // The pools views.
        (DurationStyle::Compact, ms(999), "0s"),
        (DurationStyle::Compact, secs(45), "45s"),
        (DurationStyle::Compact, secs(12 * 60 + 59), "12m"),
        (DurationStyle::Compact, secs(3600), "1h"),
        (DurationStyle::Compact, secs(80 * 60), "1h 20m"),
        (DurationStyle::Compact, secs(86_400), "1d"),
        (
            DurationStyle::Compact,
            secs(2 * 86_400 + 3 * 3600 + 59),
            "2d 3h",
        ),
        // The runners layout.
        (DurationStyle::Coarse, secs(59), "0m"),
        (DurationStyle::Coarse, secs(59 * 60), "59m"),
        (DurationStyle::Coarse, secs(2 * 3600 + 59 * 60), "2h"),
        (DurationStyle::Coarse, secs(3 * 86_400), "3d"),
        // The extensions status item.
        (DurationStyle::Padded, secs(7), "7s"),
        (DurationStyle::Padded, secs(65), "1m 05s"),
        (DurationStyle::Padded, secs(3600 + 2 * 60 + 30), "1h 02m"),
        (DurationStyle::Padded, secs(26 * 3600), "26h 00m"),
        // Minutes and seconds.
        (DurationStyle::Clock, secs(7), "0:07"),
        (DurationStyle::Clock, secs(134), "2:14"),
        (DurationStyle::Clock, secs(75 * 60), "75:00"),
    ];
    for (style, duration, expected) in rows {
        assert_eq!(
            format_duration(duration, style),
            expected,
            "{style:?} {duration:?}"
        );
    }
    assert_eq!(format_duration_short(secs(3 * 60)), "3m");
    assert_eq!(format_duration_short(secs(2 * 3600 + 5 * 60)), "2h 5m");
}

#[test]
fn every_age_style_writes_the_text_of_its_view() {
    let now = Timestamp::from_unix_seconds(1_800_000_000);
    let ago = |seconds: i64| Timestamp::from_unix_millis(now.unix_millis() - seconds * 1000);
    let rows = [
        // The review top bar.
        (AgeStyle::Words, ago(0), "just now"),
        (AgeStyle::Words, ago(59), "just now"),
        (AgeStyle::Words, ago(-60), "just now"),
        (AgeStyle::Words, ago(60), "1 minute ago"),
        (AgeStyle::Words, ago(180), "3 minutes ago"),
        (AgeStyle::Words, ago(2 * 3600), "2 hours ago"),
        (AgeStyle::Words, ago(86_400), "1 day ago"),
        (AgeStyle::Words, ago(30 * 86_400), "1 month ago"),
        (AgeStyle::Words, ago(800 * 86_400), "2 years ago"),
        // The hosted pages.
        (AgeStyle::SpacedUnits, ago(0), "0 s ago"),
        (AgeStyle::SpacedUnits, ago(59), "59 s ago"),
        (AgeStyle::SpacedUnits, ago(60), "1 min ago"),
        (AgeStyle::SpacedUnits, ago(7200), "2 h ago"),
        (AgeStyle::SpacedUnits, ago(200_000), "2 d ago"),
        (AgeStyle::SpacedUnits, ago(-5), "0 s ago"),
        // The project repository authority.
        (AgeStyle::Short, ago(5), "5s ago"),
        (AgeStyle::Short, ago(3 * 60), "3m ago"),
        (AgeStyle::Short, ago(2 * 3600), "2h ago"),
        (AgeStyle::Short, ago(3 * 86_400), "3d ago"),
        (AgeStyle::Short, ago(-5), "0s ago"),
        // The hosted sync lines.
        (AgeStyle::Minutes, ago(5 * 60 + 59), "5 min ago"),
        (AgeStyle::Minutes, ago(3600), "60 min ago"),
        (AgeStyle::Minutes, ago(-60), "0 min ago"),
        // The supervision overrun lines.
        (AgeStyle::SpacedOrNever, ago(50 * 60), "50 m ago"),
        (AgeStyle::SpacedOrNever, ago(200 * 60), "3 h 20 m ago"),
        (AgeStyle::SpacedOrNever, ago(-60), "0 m ago"),
        // The hosted issue alerts.
        (AgeStyle::HoursOrMinutes, ago(3 * 3600 + 120), "3 h"),
        (AgeStyle::HoursOrMinutes, ago(12 * 60), "12 min"),
    ];
    for (style, then, expected) in rows {
        assert_eq!(format_age(then, now, style), expected, "{style:?} {then:?}");
    }
    assert_eq!(
        format_optional_age(None, now, AgeStyle::SpacedOrNever),
        "never"
    );
    assert_eq!(
        format_optional_age(Some(ago(50 * 60)), now, AgeStyle::SpacedOrNever),
        "50 m ago"
    );
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    #[serde(with = "crate::time::serde_as::unix_millis_i64")]
    signed_ms: Timestamp,
    #[serde(with = "crate::time::serde_as::unix_millis_u64")]
    unsigned_ms: Timestamp,
    #[serde(with = "crate::time::serde_as::unix_seconds_u64")]
    seconds: Timestamp,
}

#[test]
fn the_adapters_read_and_write_the_stored_forms() {
    let fixture = r#"{"signed_ms":-1500,"unsigned_ms":1767225600123,"seconds":1767225600}"#;
    let stored: Stored = serde_json::from_str(fixture).unwrap();
    assert_eq!(
        stored,
        Stored {
            signed_ms: Timestamp::from_unix_millis(-1500),
            unsigned_ms: Timestamp::from_unix_millis(1_767_225_600_123),
            seconds: Timestamp::from_unix_seconds(1_767_225_600),
        }
    );
    assert_eq!(serde_json::to_string(&stored).unwrap(), fixture);

    let before_epoch = r#"{"signed_ms":0,"unsigned_ms":-1,"seconds":0}"#;
    assert!(serde_json::from_str::<Stored>(before_epoch).is_err());
    let negative = Stored {
        signed_ms: Timestamp::default(),
        unsigned_ms: Timestamp::default(),
        seconds: Timestamp::from_unix_millis(-1),
    };
    assert!(serde_json::to_string(&negative).is_err());
}

#[test]
fn rfc3339_seconds_matches_chrono() {
    let rows = [
        (0, "1970-01-01T00:00:00Z"),
        (999, "1970-01-01T00:00:00Z"),
        (-1, "1969-12-31T23:59:59Z"),
        (1_709_164_800_000, "2024-02-29T00:00:00Z"),
        (1_709_251_199_000, "2024-02-29T23:59:59Z"),
        (951_782_400_000, "2000-02-29T00:00:00Z"),
        (253_402_300_799_000, "9999-12-31T23:59:59Z"),
    ];
    for (millis, expected) in rows {
        assert_eq!(
            Timestamp::from_unix_millis(millis).to_rfc3339_seconds(),
            expected,
            "{millis}"
        );
    }
}

#[test]
fn a_fake_clock_starts_at_the_epoch_and_concurrent_advances_sum() {
    let clock = FakeClock::new();
    assert_eq!(clock.now(), Timestamp::default());
    let start = clock.monotonic();

    let threads: Vec<_> = (0..2)
        .map(|_| {
            let clock = clock.clone();
            std::thread::spawn(move || {
                for _ in 0..1000 {
                    clock.advance(Duration::from_millis(1));
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    assert_eq!(clock.now(), Timestamp::from_unix_millis(2000));
    assert_eq!(clock.elapsed(), Duration::from_secs(2));
    assert_eq!(clock.monotonic() - start, Duration::from_secs(2));

    let later = FakeClock::starting_at(Timestamp::from_unix_seconds(100));
    assert_eq!(later.now().unix_seconds(), 100);
}

#[derive(Default)]
struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_manual_fake_clock_waits_for_an_advance_past_the_deadline() {
    let clock = FakeClock::manual();
    let counter = Arc::new(CountingWaker::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);

    let mut timer = clock.timer(Duration::from_secs(10));
    assert_eq!(timer.as_mut().poll(&mut cx), Poll::Pending);
    clock.advance(Duration::from_secs(4));
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    assert_eq!(timer.as_mut().poll(&mut cx), Poll::Pending);
    clock.advance(Duration::from_secs(6));
    assert_eq!(counter.0.load(Ordering::SeqCst), 2);
    assert_eq!(timer.as_mut().poll(&mut cx), Poll::Ready(()));

    let sleeper = {
        let clock = clock.clone();
        std::thread::spawn(move || {
            clock.sleep(Duration::from_secs(5));
            clock.elapsed()
        })
    };
    clock.wait_for_sleeps(2);
    clock.advance(Duration::from_secs(3));
    // Short of the deadline, so the sleeper cannot have returned.
    assert!(!sleeper.is_finished());
    clock.advance(Duration::from_secs(2));
    assert_eq!(sleeper.join().unwrap(), Duration::from_secs(15));
    assert_eq!(clock.now(), Timestamp::from_unix_seconds(15));
}

#[test]
fn a_fake_clock_records_sleeps_and_elapsed_time() {
    let clock = FakeClock::starting_at(Timestamp::from_unix_seconds(1000));
    clock.sleep(Duration::from_secs(5));
    let mut timer = clock.timer(Duration::from_millis(3500));
    assert_eq!(
        timer.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(())
    );
    clock.advance(Duration::from_secs(2));
    clock.set(Timestamp::from_unix_seconds(50));
    clock.sleep(Duration::from_secs(1));

    assert_eq!(
        clock.sleeps(),
        [
            Duration::from_secs(5),
            Duration::from_millis(3500),
            Duration::from_secs(1)
        ]
    );
    assert_eq!(clock.elapsed(), Duration::from_millis(11_500));
    assert_eq!(clock.now(), Timestamp::from_unix_seconds(51));
}
