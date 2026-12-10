//! How a modified time reads in a row.

use std::time::SystemTime;

use chrono::{DateTime, Datelike, FixedOffset, Utc};

/// `then` as `14:02` on the same local day as `now`, `Yesterday`, a three-letter weekday within
/// the last week, `Nov 3` earlier this year, and `Nov 3, 2025` in an earlier year. `offset_secs`
/// is the local UTC offset in seconds; a time after `now` reads as a date.
pub fn format_modified(then: SystemTime, now: SystemTime, offset_secs: i32) -> String {
    let offset = FixedOffset::east_opt(offset_secs).unwrap_or_else(|| {
        FixedOffset::east_opt(0).unwrap_or_else(|| unreachable!("a zero offset is valid"))
    });
    let then = DateTime::<Utc>::from(then).with_timezone(&offset);
    let now = DateTime::<Utc>::from(now).with_timezone(&offset);
    let days = (now.date_naive() - then.date_naive()).num_days();
    match days {
        0 => then.format("%H:%M").to_string(),
        1 => "Yesterday".to_string(),
        2..=6 => then.format("%a").to_string(),
        _ if then.year() == now.year() => then.format("%b %-d").to_string(),
        _ => then.format("%b %-d, %Y").to_string(),
    }
}
