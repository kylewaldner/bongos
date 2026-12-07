use std::time::SystemTime;

use chrono::{TimeZone, Utc};

use crate::format_modified;

fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> SystemTime {
    SystemTime::from(
        Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .expect("valid date"),
    )
}

#[test]
fn format_modified_words_each_age() {
    // Tuesday 2026-11-10, 15:00 UTC; the local offset is UTC+2, so it is 17:00 there.
    let now = at(2026, 11, 10, 15, 0);
    let offset = 2 * 3600;
    assert_eq!(
        format_modified(at(2026, 11, 10, 12, 2), now, offset),
        "14:02"
    );
    // 22:30 UTC on the 9th is 00:30 on the 10th locally: still today.
    assert_eq!(
        format_modified(at(2026, 11, 9, 22, 30), now, offset),
        "00:30"
    );
    assert_eq!(
        format_modified(at(2026, 11, 9, 12, 0), now, offset),
        "Yesterday"
    );
    assert_eq!(format_modified(at(2026, 11, 8, 12, 0), now, offset), "Sun");
    assert_eq!(format_modified(at(2026, 11, 4, 12, 0), now, offset), "Wed");
    assert_eq!(
        format_modified(at(2026, 11, 3, 12, 0), now, offset),
        "Nov 3"
    );
    assert_eq!(
        format_modified(at(2026, 1, 15, 12, 0), now, offset),
        "Jan 15"
    );
    assert_eq!(
        format_modified(at(2025, 11, 3, 12, 0), now, offset),
        "Nov 3, 2025"
    );
}
