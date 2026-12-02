use chrono::{DateTime, FixedOffset, Utc};

/// Formats `then` for the note list in local time at `offset`, relative to `now`: `Today 14:02`,
/// `Yesterday 09:15`, a weekday and time within the last week (`Mon 10:00`), `Nov 3` earlier in
/// the same local year, and `Nov 3, 2025` before that. A `then` after `now` reads as today.
pub fn format_date(then: DateTime<Utc>, now: DateTime<Utc>, offset: FixedOffset) -> String {
    let then = then.with_timezone(&offset);
    let now = now.with_timezone(&offset);
    let days = (now.date_naive() - then.date_naive()).num_days();
    match days {
        i64::MIN..=0 => then.format("Today %H:%M").to_string(),
        1 => then.format("Yesterday %H:%M").to_string(),
        2..=6 => then.format("%a %H:%M").to_string(),
        _ if then.format("%Y").to_string() == now.format("%Y").to_string() => {
            then.format("%b %-d").to_string()
        }
        _ => then.format("%b %-d, %Y").to_string(),
    }
}

/// The full local timestamp, such as `2026-11-03 14:02:09`, for tooltips.
pub fn full_timestamp(then: DateTime<Utc>, offset: FixedOffset) -> String {
    then.with_timezone(&offset)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}
