//! Usage limits: reading one from an agent's stream, and the schedule of the wait that follows.
//!
//! A usage limit belongs to the account on the machine, not to one run or project, so it is kept
//! in one shared [`LimitRecord`] per runner (`limited-until-<runner>.json` under the data
//! directory). While its `until` is in the future no agent node starts; the one coordinator that
//! holds the runner's prober lock probes once `until` has passed, and a passing probe clears the
//! record (`until` empty, `at` the probe's time), which clears every wait that began before it.
//! Everything here is pure: the caller reads the clock, the record and the settings.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The statuses of a `rate_limit_event` that let the call go on; any other one is a limit.
pub const ALLOWED_STATUSES: &[&str] = &["allowed", "allowed_warning"];

/// The prompt of a usage probe: the smallest call the runner allows.
pub const PROBE_PROMPT: &str = "Reply with ok";

/// The prompt a session resumed after its usage limit reset is given.
pub const RESUME_PROMPT: &str =
    "The usage limit that stopped you has reset. Continue from where you stopped.";

/// A usage limit an agent stopped at, with when it resets when the agent said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageLimit {
    pub resets_at: Option<DateTime<Utc>>,
}

/// The usage limit an agent's try stopped at, read from its stream events (`events`, in order),
/// its stderr and its exit code; `None` when it did not stop at one. A limit is a
/// `rate_limit_event` whose `rate_limit_info.status` is not an allowed status, or an error result
/// (`is_error`, or a `subtype` other than `success`) whose text matches one of `patterns` (case
/// does not matter); with no result at all, a nonzero exit whose stderr matches. A clean success
/// is never a limit, whatever warning came before it. The reset time is the last `resetsAt` of a
/// rate limit event, in seconds or milliseconds since the epoch.
pub fn limit_from_stream(
    events: &[Value],
    stderr: &str,
    exit_code: Option<i32>,
    patterns: &[String],
) -> Option<UsageLimit> {
    let result = events
        .iter()
        .rev()
        .find(|event| event.get("type").and_then(Value::as_str) == Some("result"));
    if let Some(result) = result {
        let is_error = result
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subtype = result.get("subtype").and_then(Value::as_str).unwrap_or("");
        if !is_error && subtype == "success" {
            return None;
        }
    }
    let limit_events: Vec<&Value> = events
        .iter()
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("rate_limit_event"))
        .collect();
    let resets_at = limit_events
        .iter()
        .rev()
        .find_map(|event| reset_time(event.get("rate_limit_info")?.get("resetsAt")?));
    let rejected = limit_events.iter().any(|event| {
        event
            .get("rate_limit_info")
            .and_then(|info| info.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|status| !ALLOWED_STATUSES.contains(&status))
    });
    if rejected {
        return Some(UsageLimit { resets_at });
    }
    let text = match result {
        Some(result) => result_text(result),
        None if exit_code != Some(0) => stderr.to_string(),
        None => String::new(),
    };
    matches_pattern(&text, patterns).then_some(UsageLimit { resets_at })
}

/// The text of a result event: its `result` and its `errors`.
fn result_text(result: &Value) -> String {
    let mut text = result
        .get("result")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(errors) = result.get("errors").and_then(Value::as_array) {
        for error in errors.iter().filter_map(Value::as_str) {
            text.push('\n');
            text.push_str(error);
        }
    }
    text
}

fn matches_pattern(text: &str, patterns: &[String]) -> bool {
    let text = text.to_lowercase();
    patterns
        .iter()
        .map(|pattern| pattern.trim().to_lowercase())
        .any(|pattern| !pattern.is_empty() && text.contains(&pattern))
}

/// A `resetsAt` value: seconds since the epoch, or milliseconds when it is too large to be
/// seconds (past the year 5000).
pub fn reset_time(value: &Value) -> Option<DateTime<Utc>> {
    let number = value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))?;
    if number <= 0 {
        return None;
    }
    if number >= 100_000_000_000 {
        DateTime::from_timestamp_millis(number)
    } else {
        DateTime::from_timestamp(number, 0)
    }
}

/// The tokens of a `usage` object of a result event.
pub fn tokens_of(usage: &Value) -> Option<(u64, u64, u64, u64)> {
    let object = usage.as_object()?;
    let read = |name: &str| object.get(name).and_then(Value::as_u64).unwrap_or(0);
    Some((
        read("input_tokens"),
        read("output_tokens"),
        read("cache_read_input_tokens"),
        read("cache_creation_input_tokens"),
    ))
}

/// The usage wait settings (`unattended_runs.wait.*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageSchedule {
    /// Added after a stated reset time before trying again.
    pub margin: Duration,
    /// Between tries when no reset time is stated, and after a failed probe.
    pub retry: Duration,
    /// The longest one sleep of the wait.
    pub chunk: Duration,
    /// The most resumes of one node.
    pub max_resumes: u32,
    /// The longest a run waits on usage limits in all, and the furthest reset it waits for.
    pub ceiling: Duration,
}

impl Default for UsageSchedule {
    /// The values of `default.json`.
    fn default() -> Self {
        Self {
            margin: Duration::seconds(60),
            retry: Duration::minutes(15),
            chunk: Duration::minutes(5),
            max_resumes: 12,
            ceiling: Duration::hours(24),
        }
    }
}

impl UsageSchedule {
    /// When a wait that began `since` for a limit resetting at `resets_at` may try again: the
    /// reset plus the margin, or with no reset time `since` plus the retry interval.
    pub fn due(&self, resets_at: Option<DateTime<Utc>>, since: DateTime<Utc>) -> DateTime<Utc> {
        match resets_at {
            Some(reset) => reset + self.margin,
            None => since + self.retry,
        }
    }

    /// Why a new usage wait goes to a person at once, `None` when it waits by itself: its node
    /// resumed `resumes` times already (the next would pass `max_resumes`), or its reset is
    /// further away than the ceiling.
    pub fn bound(
        &self,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        resumes: u32,
    ) -> Option<String> {
        if resumes >= self.max_resumes {
            return Some(format!(
                "usage limit: the node resumed {resumes} times, wait.max_resumes is {}",
                self.max_resumes
            ));
        }
        let reset = resets_at?;
        if reset - now > self.ceiling {
            return Some(format!(
                "usage limit: reset in {} hours exceeds wait.usage_ceiling_hours",
                hours_up(reset - now)
            ));
        }
        None
    }

    /// How long to sleep from `now` before looking again at a wait whose next time is `until`:
    /// never longer than one chunk, never negative.
    pub fn sleep(&self, now: DateTime<Utc>, until: DateTime<Utc>) -> Duration {
        (until - now).clamp(Duration::zero(), self.chunk)
    }
}

/// Whole hours in `duration`, rounded up.
fn hours_up(duration: Duration) -> i64 {
    let seconds = duration.num_seconds().max(0);
    (seconds + 3599) / 3600
}

/// The shared record of a runner's usage limit (`limited-until-<runner>.json`): no agent node
/// starts while `until` is in the future. A passing probe clears it: `until` empty, `at` the
/// probe's time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// The run that saw the limit (or probed last).
    #[serde(default)]
    pub seen_by_run: String,
    /// When it was written.
    pub at: DateTime<Utc>,
}

impl LimitRecord {
    /// Whether a node starting at `now` waits on it.
    pub fn holds(&self, now: DateTime<Utc>) -> bool {
        self.until.is_some_and(|until| until > now)
    }

    /// Whether a probe cleared it after a wait that began `since`.
    pub fn cleared_since(&self, since: DateTime<Utc>) -> bool {
        self.until.is_none() && self.at >= since
    }
}

/// The record after noting a limit seen by `run` that holds until `until`, written at `now`: a
/// record that already holds as long or longer is kept as it is (`None`, nothing to write).
pub fn noted(
    record: Option<&LimitRecord>,
    until: DateTime<Utc>,
    run: &str,
    now: DateTime<Utc>,
) -> Option<LimitRecord> {
    if record
        .and_then(|record| record.until)
        .is_some_and(|held| held >= until)
    {
        return None;
    }
    Some(LimitRecord {
        until: Some(until),
        seen_by_run: run.to_string(),
        at: now,
    })
}

/// The record a probe by `run` at `now` leaves: cleared when it passed, else holding for the
/// retry interval.
pub fn probed(ok: bool, run: &str, now: DateTime<Utc>, schedule: &UsageSchedule) -> LimitRecord {
    LimitRecord {
        until: (!ok).then(|| now + schedule.retry),
        seen_by_run: run.to_string(),
        at: now,
    }
}

/// What a coordinator does about one usage wait now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageStep {
    /// A probe passed after the wait began: it clears.
    Clear,
    /// The run waited on usage limits past the ceiling: a person decides, with why.
    Ask(String),
    /// The record does not know this wait's limit yet (a crash before it was written): write
    /// it, holding until `until`, and keep waiting.
    Note { until: DateTime<Utc> },
    /// Keep waiting until `until`.
    Wait { until: DateTime<Utc> },
    /// The time has come: the prober probes.
    Probe,
}

/// What is done now about a usage wait that began `since` and is due at `due`, given the shared
/// record and the seconds the run waited on usage limits before this wait.
pub fn step(
    record: Option<&LimitRecord>,
    since: DateTime<Utc>,
    due: DateTime<Utc>,
    now: DateTime<Utc>,
    waited_before_seconds: u64,
    schedule: &UsageSchedule,
) -> UsageStep {
    if record.is_some_and(|record| record.cleared_since(since)) {
        return UsageStep::Clear;
    }
    let waited = Duration::seconds(i64::try_from(waited_before_seconds).unwrap_or(i64::MAX / 2))
        + (now - since).max(Duration::zero());
    if waited > schedule.ceiling {
        return UsageStep::Ask(format!(
            "usage limit: waited {} hours, past wait.usage_ceiling_hours",
            hours_up(waited)
        ));
    }
    match record.and_then(|record| record.until) {
        Some(until) if until > now => UsageStep::Wait { until },
        Some(_) => UsageStep::Probe,
        None if due > now => UsageStep::Note { until: due },
        None => UsageStep::Probe,
    }
}

/// What a person reads of a usage wait due at `due`.
pub fn wait_text(due: DateTime<Utc>) -> String {
    format!("resumes at {}", rfc3339(due))
}

/// `time` in RFC 3339, UTC, to the second.
pub fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// An RFC 3339 time, `None` when it cannot be read.
pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Whether a probe's output (the CLI's JSON, one object or JSON lines) says the call went
/// through, with what it cost. A probe stopped by the limit, or with no result, did not.
pub fn probe_outcome(output: &str, patterns: &[String]) -> (bool, f64) {
    let events: Vec<Value> = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .collect();
    let events = if events.is_empty() {
        serde_json::from_str::<Value>(output.trim())
            .ok()
            .into_iter()
            .collect()
    } else {
        events
    };
    let result = events
        .iter()
        .rev()
        .find(|event| event.get("type").and_then(Value::as_str) == Some("result"));
    let cost = result
        .and_then(|result| result.get("total_cost_usd"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let ok = result.is_some_and(|result| {
        !result
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }) && limit_from_stream(&events, "", Some(0), patterns).is_none();
    (ok, cost)
}
