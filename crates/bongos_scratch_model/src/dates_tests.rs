use chrono::{DateTime, FixedOffset, TimeZone, Utc};

use crate::dates::{format_date, full_timestamp};

fn offset() -> FixedOffset {
    FixedOffset::east_opt(2 * 3600).unwrap()
}

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
}

// Local now: Wed 2026-11-11 15:30 at +02:00.
fn now() -> DateTime<Utc> {
    utc(2026, 11, 11, 13, 30)
}

#[test]
fn wordings_by_age() {
    let fmt = |then| format_date(then, now(), offset());
    assert_eq!(fmt(utc(2026, 11, 11, 12, 2)), "Today 14:02");
    assert_eq!(fmt(utc(2026, 11, 10, 7, 15)), "Yesterday 09:15");
    assert_eq!(fmt(utc(2026, 11, 9, 8, 0)), "Mon 10:00");
    assert_eq!(fmt(utc(2026, 11, 5, 8, 0)), "Thu 10:00");
    assert_eq!(fmt(utc(2026, 11, 4, 8, 0)), "Nov 4");
    assert_eq!(fmt(utc(2026, 1, 2, 8, 0)), "Jan 2");
    assert_eq!(fmt(utc(2025, 11, 3, 8, 0)), "Nov 3, 2025");
    assert_eq!(
        full_timestamp(
            utc(2026, 11, 3, 12, 2) + chrono::Duration::seconds(9),
            offset()
        ),
        "2026-11-03 14:02:09"
    );
}

#[test]
fn local_day_boundary_differs_from_utc_date() {
    // 23:30 UTC on Nov 10 is 01:30 on Nov 11 locally: today, although the UTC date is yesterday.
    assert_eq!(
        format_date(utc(2026, 11, 10, 23, 30), now(), offset()),
        "Today 01:30"
    );
    // 21:59 UTC on Nov 10 is 23:59 on Nov 10 locally: yesterday.
    assert_eq!(
        format_date(utc(2026, 11, 10, 21, 59), now(), offset()),
        "Yesterday 23:59"
    );
    // Just after local midnight at the new year reads as the previous year when now is later.
    let new_year_now = utc(2027, 1, 20, 12, 0);
    assert_eq!(
        format_date(utc(2026, 12, 31, 21, 30), new_year_now, offset()),
        "Dec 31, 2026"
    );
    assert_eq!(
        format_date(utc(2027, 1, 1, 22, 30), new_year_now, offset()),
        "Jan 2"
    );
}

#[test]
fn future_date_reads_as_today() {
    assert_eq!(
        format_date(utc(2026, 11, 11, 20, 5), now(), offset()),
        "Today 22:05"
    );
    assert_eq!(
        format_date(utc(2026, 12, 25, 9, 0), now(), offset()),
        "Today 11:00"
    );
}
