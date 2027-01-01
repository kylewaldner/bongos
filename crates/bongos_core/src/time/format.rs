//! Durations and ages as the bongos views write them.

use std::time::Duration;

use super::Timestamp;
use super::timestamp::duration_millis;

const MS_PER_MINUTE: i64 = 60_000;

/// How [`format_duration`] writes a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DurationStyle {
    /// To the nearest minute with spaced units: "0 m", "50 m", "2 h", "1 h 40 m".
    Spaced,
    /// Milliseconds under a second, then seconds, then minutes and seconds: "0ms", "450ms",
    /// "45s", "1m 5s", "125m 0s".
    MillisMinSec,
    /// The largest unit and the next one down, dropped when zero, with minutes alone under an
    /// hour: "45s", "12m", "1h", "1h 20m", "2d 3h".
    Compact,
    /// The largest whole unit of minutes, hours or days: "0m", "59m", "2h", "3d".
    Coarse,
    /// Seconds, then minutes and padded seconds, then hours and padded minutes: "7s", "1m 05s",
    /// "1h 02m".
    Padded,
    /// Whole minutes and padded seconds: "0:07", "2:14", "75:00".
    Clock,
}

/// How [`format_age`] writes how long ago an instant was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgeStyle {
    /// "just now" under a minute, then "1 minute ago", "3 hours ago", "2 days ago", "1 month
    /// ago" (30 days), "2 years ago" (365 days).
    Words,
    /// "0 s ago", "1 min ago", "2 h ago", "2 d ago".
    SpacedUnits,
    /// "5s ago", "5m ago", "2h ago", "3d ago".
    Short,
    /// Whole minutes only: "0 min ago", "60 min ago".
    Minutes,
    /// [`DurationStyle::Spaced`] and "ago": "0 m ago", "3 h 20 m ago". With
    /// [`format_optional_age`] a missing instant reads "never".
    SpacedOrNever,
    /// Whole hours, or minutes under an hour, with no "ago": "3 h", "12 min".
    HoursOrMinutes,
}

/// `duration` in `style`.
pub fn format_duration(duration: Duration, style: DurationStyle) -> String {
    match style {
        DurationStyle::Spaced => spaced(duration_millis(duration)),
        DurationStyle::MillisMinSec => {
            let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
            let secs = ms / 1000;
            match (secs / 60, secs % 60) {
                (0, 0) => format!("{ms}ms"),
                (0, s) => format!("{s}s"),
                (m, s) => format!("{m}m {s}s"),
            }
        }
        DurationStyle::Compact => {
            let seconds = duration.as_secs();
            let (big, small, big_unit, small_unit) = match seconds {
                0..=59 => return format!("{seconds}s"),
                60..=3599 => return format!("{}m", seconds / 60),
                3600..=86_399 => (seconds / 3600, seconds % 3600 / 60, 'h', 'm'),
                _ => (seconds / 86_400, seconds % 86_400 / 3600, 'd', 'h'),
            };
            if small == 0 {
                format!("{big}{big_unit}")
            } else {
                format!("{big}{big_unit} {small}{small_unit}")
            }
        }
        DurationStyle::Coarse => {
            let minutes = duration_millis(duration) / MS_PER_MINUTE;
            match minutes {
                0..60 => format!("{minutes}m"),
                60..1440 => format!("{}h", minutes / 60),
                _ => format!("{}d", minutes / 1440),
            }
        }
        DurationStyle::Padded => {
            let seconds = duration.as_secs();
            if seconds < 60 {
                format!("{seconds}s")
            } else if seconds < 3600 {
                format!("{}m {:02}s", seconds / 60, seconds % 60)
            } else {
                format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
            }
        }
        DurationStyle::Clock => {
            let seconds = duration.as_secs();
            format!("{}:{:02}", seconds / 60, seconds % 60)
        }
    }
}

/// `duration` as [`DurationStyle::Compact`]: "45s", "3m", "2h 5m".
pub fn format_duration_short(duration: Duration) -> String {
    format_duration(duration, DurationStyle::Compact)
}

/// How long before `now` `then` was, in `style`. A `then` after `now` reads as no time ago.
pub fn format_age(then: Timestamp, now: Timestamp, style: AgeStyle) -> String {
    let ms = now.unix_millis().saturating_sub(then.unix_millis()).max(0);
    let seconds = ms.unsigned_abs() / 1000;
    match style {
        AgeStyle::Words => {
            let (count, unit) = if seconds < 60 {
                return "just now".to_string();
            } else if seconds < 3600 {
                (seconds / 60, "minute")
            } else if seconds < 86_400 {
                (seconds / 3600, "hour")
            } else if seconds < 30 * 86_400 {
                (seconds / 86_400, "day")
            } else if seconds < 365 * 86_400 {
                (seconds / (30 * 86_400), "month")
            } else {
                (seconds / (365 * 86_400), "year")
            };
            let plural = if count == 1 { "" } else { "s" };
            format!("{count} {unit}{plural} ago")
        }
        AgeStyle::SpacedUnits => match seconds {
            0..=59 => format!("{seconds} s ago"),
            60..=3599 => format!("{} min ago", seconds / 60),
            3600..=86399 => format!("{} h ago", seconds / 3600),
            _ => format!("{} d ago", seconds / 86400),
        },
        AgeStyle::Short => match seconds {
            0..=59 => format!("{seconds}s ago"),
            60..=3599 => format!("{}m ago", seconds / 60),
            3600..=86_399 => format!("{}h ago", seconds / 3600),
            _ => format!("{}d ago", seconds / 86_400),
        },
        AgeStyle::Minutes => format!("{} min ago", seconds / 60),
        AgeStyle::SpacedOrNever => format!("{} ago", spaced(ms)),
        AgeStyle::HoursOrMinutes => {
            if seconds >= 3600 {
                format!("{} h", seconds / 3600)
            } else {
                format!("{} min", seconds / 60)
            }
        }
    }
}

/// [`format_age`] of `then`, or "never" when there is none.
pub fn format_optional_age(then: Option<Timestamp>, now: Timestamp, style: AgeStyle) -> String {
    then.map_or_else(|| "never".to_string(), |then| format_age(then, now, style))
}

/// `ms` to the nearest minute as "1 h 40 m"; hours are dropped under one hour and minutes when
/// zero.
fn spaced(ms: i64) -> String {
    let minutes = ms.max(0).saturating_add(30_000) / MS_PER_MINUTE;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} m"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} m"),
    }
}
