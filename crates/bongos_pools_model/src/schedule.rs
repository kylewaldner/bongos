//! Schedules of timer triggers: `at` times of day with optional weekdays, or an `every` interval.
//! Pure parsing of the text; nothing here reads a clock.

use std::time::Duration;

use chrono::{DateTime, Datelike, LocalResult, NaiveDate, TimeZone};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimeOfDay {
    pub hour: u8,
    pub minute: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    /// The listed local times, on the listed days (every day when `days` is `None`).
    At {
        times: Vec<TimeOfDay>,
        days: Option<Vec<Weekday>>,
    },
    /// An interval of at least one minute.
    Every(Duration),
}

/// `HH:MM`, two digits each, 00:00 to 23:59.
pub fn parse_time(text: &str) -> Result<TimeOfDay, String> {
    let bad = || format!("\"{text}\" is not a time of day written HH:MM");
    let (hour, minute) = text.split_once(':').ok_or_else(bad)?;
    let two_digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hour) || !two_digits(minute) {
        return Err(bad());
    }
    let hour: u8 = hour.parse().map_err(|_| bad())?;
    let minute: u8 = minute.parse().map_err(|_| bad())?;
    if hour > 23 || minute > 59 {
        return Err(bad());
    }
    Ok(TimeOfDay { hour, minute })
}

/// A weekday name: `mon` to `sun` or the full English name, in any case.
pub fn parse_weekday(text: &str) -> Result<Weekday, String> {
    let day = match text.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Weekday::Mon,
        "tue" | "tuesday" => Weekday::Tue,
        "wed" | "wednesday" => Weekday::Wed,
        "thu" | "thursday" => Weekday::Thu,
        "fri" | "friday" => Weekday::Fri,
        "sat" | "saturday" => Weekday::Sat,
        "sun" | "sunday" => Weekday::Sun,
        _ => return Err(format!("\"{text}\" is not a weekday name (mon to sun)")),
    };
    Ok(day)
}

/// `<n>s|m|h|d` with `n >= 1`, as `max_hold` and hook timeouts are written.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("\"{text}\" is not a duration like 30s, 10m, 4h or 2d");
    let unit = text.chars().last().ok_or_else(bad)?;
    let seconds_per_unit: u64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(bad()),
    };
    let digits = &text[..text.len() - 1];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let count: u64 = digits.parse().map_err(|_| bad())?;
    if count == 0 {
        return Err(format!("\"{text}\" must be at least one"));
    }
    count
        .checked_mul(seconds_per_unit)
        .map(Duration::from_secs)
        .ok_or_else(bad)
}

/// `<n>m|h|d` with a result of at least one minute (seconds are refused).
pub fn parse_every(text: &str) -> Result<Duration, String> {
    if text.ends_with('s') {
        return Err(format!("every \"{text}\" is below one minute"));
    }
    parse_duration(text)
}

/// The value of a `timer` condition: `{ at = [..], days = [..] }` or `{ every = ".." }`.
pub fn parse_timer(table: &toml::Table) -> Result<Schedule, String> {
    for key in table.keys() {
        if !["at", "days", "every"].contains(&key.as_str()) {
            return Err(format!("unknown key \"{key}\" in timer"));
        }
    }
    match (table.get("at"), table.get("every")) {
        (Some(_), Some(_)) => Err("a timer has `at` or `every`, not both".to_string()),
        (None, None) => Err("a timer needs `at` or `every`".to_string()),
        (None, Some(every)) => {
            if table.contains_key("days") {
                return Err("`days` goes with `at`, not `every`".to_string());
            }
            let text = every
                .as_str()
                .ok_or("`every` must be a string like \"15m\"")?;
            parse_every(text).map(Schedule::Every)
        }
        (Some(at), None) => {
            let at = at.as_array().ok_or("`at` must be a list of HH:MM times")?;
            if at.is_empty() {
                return Err("`at` needs at least one time".to_string());
            }
            let times = at
                .iter()
                .map(|time| {
                    time.as_str()
                        .ok_or_else(|| "`at` holds HH:MM strings".to_string())
                        .and_then(parse_time)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let days = match table.get("days") {
                None => None,
                Some(days) => {
                    let days = days.as_array().ok_or("`days` must be a list of weekdays")?;
                    if days.is_empty() {
                        return Err("`days` needs at least one weekday".to_string());
                    }
                    Some(
                        days.iter()
                            .map(|day| {
                                day.as_str()
                                    .ok_or_else(|| "`days` holds weekday names".to_string())
                                    .and_then(parse_weekday)
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    )
                }
            };
            Ok(Schedule::At { times, days })
        }
    }
}

fn chrono_weekday(day: Weekday) -> chrono::Weekday {
    match day {
        Weekday::Mon => chrono::Weekday::Mon,
        Weekday::Tue => chrono::Weekday::Tue,
        Weekday::Wed => chrono::Weekday::Wed,
        Weekday::Thu => chrono::Weekday::Thu,
        Weekday::Fri => chrono::Weekday::Fri,
        Weekday::Sat => chrono::Weekday::Sat,
        Weekday::Sun => chrono::Weekday::Sun,
    }
}

/// The instant a listed local time has on `date`: a repeated time (clocks set back) is its first
/// occurrence, and a time that does not exist (clocks set forward) is the first existing minute
/// after it.
fn resolve_local<Tz: TimeZone>(tz: &Tz, date: NaiveDate, time: TimeOfDay) -> Option<DateTime<Tz>> {
    let mut local = date.and_hms_opt(u32::from(time.hour), u32::from(time.minute), 0)?;
    for _ in 0..=24 * 60 {
        match tz.from_local_datetime(&local) {
            LocalResult::Single(instant) => return Some(instant),
            LocalResult::Ambiguous(first, _) => return Some(first),
            LocalResult::None => local += chrono::Duration::minutes(1),
        }
    }
    None
}

/// The next slot of `schedule` strictly after `after`, in the time zone of `after`. `last_fired`
/// is the last slot that fired, or, when none has, the trigger's first evaluation (the first
/// `every` is counted from it); `At` ignores it. `None` only when no slot exists within a week
/// (an empty list of times or days) or the time overflows. Pure: nothing here reads a clock.
pub fn next_slot<Tz: TimeZone>(
    schedule: &Schedule,
    after: &DateTime<Tz>,
    last_fired: &DateTime<Tz>,
) -> Option<DateTime<Tz>> {
    match schedule {
        Schedule::Every(interval) => {
            let interval = chrono::Duration::from_std(*interval).ok()?;
            let step = interval.num_seconds();
            if step <= 0 {
                return None;
            }
            let elapsed = after
                .clone()
                .signed_duration_since(last_fired.clone())
                .num_seconds();
            let count = if elapsed < 0 { 1 } else { elapsed / step + 1 };
            let offset = step.checked_mul(count)?;
            last_fired
                .clone()
                .checked_add_signed(chrono::Duration::try_seconds(offset)?)
        }
        Schedule::At { times, days } => {
            let tz = after.timezone();
            let first_day = after.date_naive();
            for ahead in 0..=8u64 {
                let date = first_day.checked_add_days(chrono::Days::new(ahead))?;
                if let Some(days) = days
                    && !days
                        .iter()
                        .any(|day| chrono_weekday(*day) == date.weekday())
                {
                    continue;
                }
                let next = times
                    .iter()
                    .filter_map(|time| resolve_local(&tz, date, *time))
                    .filter(|slot| slot > after)
                    .min();
                if next.is_some() {
                    return next;
                }
            }
            None
        }
    }
}

/// The coalescing key of a firing: `<trigger>/<slot timestamp>` with the timestamp in whole
/// seconds since the Unix epoch, so the in-app timer and the OS entry firing one slot agree.
pub fn slot_key<Tz: TimeZone>(trigger: &str, slot: &DateTime<Tz>) -> String {
    format!("{trigger}/{}", slot.timestamp())
}

/// The note recorded for a slot that was missed and not caught up, such as
/// `missed 03:00, not caught up`.
pub fn missed_note<Tz: TimeZone>(slot: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!("missed {}, not caught up", slot.format("%H:%M"))
}

/// What to do with the slots that fell between `last_slot` and now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotDecision<Tz: TimeZone> {
    /// The slot to fire, once.
    pub fire: Option<DateTime<Tz>>,
    /// Slots older than the tolerance that were not fired, to record as missed.
    pub missed: Vec<DateTime<Tz>>,
    /// The value to store as `last_slot`.
    pub new_last_slot: Option<DateTime<Tz>>,
}

/// Due and missed slots. A slot after `last_slot`, not later than `now` and not older than
/// `tolerance_minutes` is due and fires (once, the latest); older ones are missed. Without
/// `catch_up` the missed ones are recorded; with it the latest missed one fires once when no slot
/// is due. `last_slot` moves to the latest slot dealt with, so it never passes a due slot that did
/// not fire. `slots` may be in any order.
pub fn decide_slots<Tz: TimeZone>(
    slots: &[DateTime<Tz>],
    last_slot: Option<&DateTime<Tz>>,
    now: &DateTime<Tz>,
    tolerance_minutes: u32,
    catch_up: bool,
) -> SlotDecision<Tz> {
    let oldest_due = now.clone() - chrono::Duration::minutes(i64::from(tolerance_minutes));
    let mut pending: Vec<DateTime<Tz>> = slots
        .iter()
        .filter(|slot| *slot <= now && last_slot.is_none_or(|last| *slot > last))
        .cloned()
        .collect();
    pending.sort();
    pending.dedup();
    let new_last_slot = pending.last().cloned().or_else(|| last_slot.cloned());
    let (mut missed, due): (Vec<_>, Vec<_>) =
        pending.into_iter().partition(|slot| *slot < oldest_due);
    let fire = match due.last() {
        Some(slot) => Some(slot.clone()),
        None if catch_up => missed.pop(),
        None => None,
    };
    SlotDecision {
        fire,
        missed,
        new_last_slot,
    }
}

/// A schedule a project profile gives a trigger, with its own `catch_up` when it sets one.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileSchedule {
    pub schedule: Schedule,
    pub catch_up: Option<bool>,
}

/// Where an effective schedule comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleLayer {
    Profile,
    Definition,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveSchedule {
    pub schedule: Schedule,
    pub catch_up: bool,
    pub layer: ScheduleLayer,
}

/// The profile's schedule (with its own `catch_up` when set, else the declaration's) wins over the
/// declaration's portable default.
pub fn effective_schedule(
    profile: Option<&ProfileSchedule>,
    default: &Schedule,
    default_catch_up: bool,
) -> EffectiveSchedule {
    match profile {
        Some(profile) => EffectiveSchedule {
            schedule: profile.schedule.clone(),
            catch_up: profile.catch_up.unwrap_or(default_catch_up),
            layer: ScheduleLayer::Profile,
        },
        None => EffectiveSchedule {
            schedule: default.clone(),
            catch_up: default_catch_up,
            layer: ScheduleLayer::Definition,
        },
    }
}

/// A machine pool's guard figure from a profile: the threshold and, for a disk guard, the path.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardFigure {
    pub figure: f64,
    pub path: Option<String>,
}
