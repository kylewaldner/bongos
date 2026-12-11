//! What the environment handler does about a wait as it ages, and about a trigger that did not
//! fire: when a waiting run's pools are released, when a wait is long, and the step of a trigger
//! wait after one recheck. Pure: the caller reads the clock, the settings and the facts.

use chrono::{DateTime, Duration, Utc};

/// The settings a wait ages by (`unattended_runs.wait`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitSettings {
    /// How long a waiting run keeps the pools it cannot release at once
    /// (`wait.hold_limit_minutes`).
    pub hold_limit: Duration,
    /// How long before a wait is long (`wait.long_hours`).
    pub long: Duration,
}

impl Default for WaitSettings {
    fn default() -> Self {
        Self {
            hold_limit: Duration::minutes(30),
            long: Duration::hours(6),
        }
    }
}

/// Which of a waiting run's holds are released now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldRelease {
    /// Only the holds of pools declared `releasable`: at once.
    Releasable,
    /// Every hold: the run has waited `wait.hold_limit_minutes`.
    All,
}

/// Which holds a run waiting since `since` releases at `now`.
pub fn hold_release(
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    settings: &WaitSettings,
) -> HoldRelease {
    if now >= since + settings.hold_limit {
        HoldRelease::All
    } else {
        HoldRelease::Releasable
    }
}

/// How long a wait since `since` has waited at `now`, when that is past `wait.long_hours`: it is
/// long then. A long wait is only marked; it never fails or heals for that.
pub fn long_age(
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    settings: &WaitSettings,
) -> Option<Duration> {
    let age = now - since;
    (age >= settings.long).then_some(age)
}

/// An age as a person reads it: `6 h 5 min`, `45 min`, `2 d 3 h`.
pub fn age_text(age: Duration) -> String {
    let minutes = age.num_minutes().max(0);
    let (days, hours, minutes) = (minutes / (24 * 60), minutes / 60 % 24, minutes % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes} min"),
        (0, _) if minutes == 0 => format!("{hours} h"),
        (0, _) => format!("{hours} h {minutes} min"),
        (_, 0) => format!("{days} d"),
        _ => format!("{days} d {hours} h"),
    }
}

/// "long: waiting 6 h 5 min".
pub fn long_text(age: Duration) -> String {
    format!("long: waiting {}", age_text(age))
}

/// "Waiting on environment: trigger <name> did not fire at <slot>: <first problem>; fires once
/// the profile verifies".
pub fn trigger_wait_text(name: &str, slot: &str, first_problem: &str) -> String {
    format!(
        "Waiting on environment: trigger {name} did not fire at {slot}: {first_problem}; fires \
         once the profile verifies"
    )
}

/// What a trigger wait still listed after `wait.long_hours` with no next slot asks a person.
pub fn trigger_ask_text(name: &str, age: Duration) -> String {
    format!(
        "trigger {name} has no next slot and its profile still does not verify after {}; fire \
         it or dismiss it",
        age_text(age)
    )
}

/// "lanes did not start: <first problem>".
pub fn dispatcher_text(first_problem: &str) -> String {
    format!("lanes did not start: {first_problem}")
}

/// What one recheck of a trigger wait found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerCheck {
    /// The trigger fired by itself since it was refused: the slot that fired (or who fired it).
    pub fired_since: Option<String>,
    /// The profile's preflight of the trigger passed.
    pub passed: bool,
    /// The trigger is still declared at the verified commit (read only once the preflight
    /// passed).
    pub declared: bool,
    /// The trigger has a next scheduled slot (a timer).
    pub has_next_slot: bool,
    /// The wait was handed to a person already.
    pub asked: bool,
}

/// What happens to a trigger wait after a recheck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerStep {
    /// Keep the row and recheck at the next interval.
    Keep,
    /// Fire the trigger once, by hand, and drop the row.
    Fire,
    /// Drop the row without firing, saying why.
    Drop(String),
    /// Hand it to a person: it stays listed until they fire or dismiss it.
    Ask(String),
}

/// The step of the wait of trigger `name`, refused since `since`, after a recheck at `now`. A
/// trigger that fired by itself meanwhile is superseded; one whose profile verifies again fires
/// once unless it is no longer declared; one with no next slot asks a person after
/// `wait.long_hours`.
pub fn trigger_step(
    name: &str,
    check: &TriggerCheck,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    settings: &WaitSettings,
) -> TriggerStep {
    if let Some(fired) = &check.fired_since {
        return TriggerStep::Drop(format!("superseded by the {fired} firing"));
    }
    if check.passed {
        return if check.declared {
            TriggerStep::Fire
        } else {
            TriggerStep::Drop("trigger removed".to_string())
        };
    }
    if !check.has_next_slot
        && !check.asked
        && let Some(age) = long_age(since, now, settings)
    {
        return TriggerStep::Ask(trigger_ask_text(name, age));
    }
    TriggerStep::Keep
}
