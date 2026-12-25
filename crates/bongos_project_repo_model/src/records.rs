//! Record logs: append-only logs of JSON records kept in the repository under
//! `definitions/records/<name>/<YYYY-MM-DD>.jsonl`, one segment per UTC day, one record per line.
//! Pure functions over lines, names, sizes, retention and the `[records]` table of `project.toml`;
//! nothing here reads or writes files.

use std::fmt;

use bongos_work_model::ProjectFile;
use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde_json::{Map, Value};

use crate::definitions::Problem;
use crate::layout::PROJECT_FILE;

/// The folder of record logs, from the repository root.
pub const RECORD_DIR: &str = "definitions/records";
/// The largest `fields` object of one record, as compact JSON bytes.
pub const DEFAULT_FIELDS_LIMIT: usize = 4096;
/// The same as [`DEFAULT_FIELDS_LIMIT`], kept under its old name.
pub const FIELDS_LIMIT: usize = DEFAULT_FIELDS_LIMIT;
/// The `fields` limit a project may set, in bytes, both ends included.
pub const FIELDS_LIMIT_BOUNDS: std::ops::RangeInclusive<usize> = DEFAULT_FIELDS_LIMIT..=65536;
/// The longest encoded line (without its newline) of a log with the default limit. A later step
/// removes it.
pub const LINE_LIMIT: usize = 8192;
/// The longest encoded line (without its newline) for a `fields` limit: room for the escaping
/// and the `seq`, `at` and `id` keys.
pub const fn line_limit(limit: usize) -> usize {
    2 * limit + 512
}
/// The longest encoded line any log may hold, whatever its `fields` limit.
pub const MAX_LINE_LIMIT: usize = line_limit(*FIELDS_LIMIT_BOUNDS.end());
/// The most logs a project may have.
pub const MAX_LOGS: usize = 100;
/// Days a record is kept when the project says nothing.
pub const DEFAULT_RETENTION_DAYS: u32 = 90;
/// The retention a project may set, in days, both ends included.
pub const RETENTION_BOUNDS: std::ops::RangeInclusive<u32> = 1..=365;
/// How many records a query returns when it says nothing.
pub const DEFAULT_LAST: usize = 20;
/// The most records one query returns.
pub const MAX_LAST: usize = 200;
/// The table of `project.toml` holding the settings.
pub const RECORDS_TABLE: &str = "records";

const NAME_RULE: &str =
    "a log name is 1 to 64 characters of a-z, 0-9 and -, starting with a letter";

/// The name of a log.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LogName(String);

impl LogName {
    /// 1 to 64 characters of `[a-z0-9-]`, the first a lowercase letter.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut chars = text.chars();
        let valid = text.len() <= 64
            && chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(Self(text.to_string()))
        } else {
            Err(format!("invalid log name {text:?}: {NAME_RULE}"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LogName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One record of a log.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordLine {
    /// 1 for the first record of a log, then strictly increasing.
    pub seq: u64,
    /// When the record was appended, to the second, UTC.
    pub at: DateTime<Utc>,
    pub id: String,
    pub fields: Map<String, Value>,
}

impl RecordLine {
    /// The compact JSON line, keys in the order `seq`, `at`, `id`, `fields`, with `at` as RFC 3339
    /// to the second ending in `Z` (a sub-second part is dropped) and no trailing newline; a
    /// segment file adds `\n` after each line.
    pub fn encode(&self) -> String {
        let mut line = String::from("{\"seq\":");
        line.push_str(&self.seq.to_string());
        line.push_str(",\"at\":\"");
        line.push_str(&self.at.to_rfc3339_opts(SecondsFormat::Secs, true));
        line.push_str("\",\"id\":");
        line.push_str(&Value::String(self.id.clone()).to_string());
        line.push_str(",\"fields\":");
        line.push_str(&Value::Object(self.fields.clone()).to_string());
        line.push('}');
        line
    }

    /// Reads one line (a trailing newline is allowed). Any malformed line is an `Err`.
    pub fn decode(line: &str) -> Result<Self, String> {
        let line = line.strip_suffix('\n').unwrap_or(line);
        if line.len() > MAX_LINE_LIMIT {
            return Err(format!(
                "record line too long: {} bytes, limit {MAX_LINE_LIMIT}",
                line.len()
            ));
        }
        let value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
        let Value::Object(mut object) = value else {
            return Err("record line is not an object".to_string());
        };
        let seq = object
            .remove("seq")
            .and_then(|v| v.as_u64())
            .ok_or("record line needs an unsigned integer seq")?;
        let at = object
            .remove("at")
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or("record line needs a text at")?;
        let at = DateTime::parse_from_rfc3339(&at)
            .map_err(|error| format!("bad at {at:?}: {error}"))?
            .with_timezone(&Utc);
        let id = match object.remove("id") {
            Some(Value::String(id)) => id,
            _ => return Err("record line needs a text id".to_string()),
        };
        let fields = match object.remove("fields") {
            Some(Value::Object(fields)) => fields,
            _ => return Err("record line needs an object fields".to_string()),
        };
        if let Some(key) = object.keys().next() {
            return Err(format!("record line has an unknown key {key:?}"));
        }
        Ok(Self {
            seq,
            at,
            id,
            fields,
        })
    }
}

/// The compact JSON byte length of `fields`.
pub fn fields_size(fields: &Value) -> usize {
    fields.to_string().len()
}

/// Refuses `fields` that are not an object or are over [`FIELDS_LIMIT`] bytes (exactly
/// [`FIELDS_LIMIT`] is accepted).
pub fn check_size(name: &LogName, fields: &Value) -> Result<(), String> {
    if !fields.is_object() {
        return Err(format!(
            "record fields for \"{name}\" must be a JSON object"
        ));
    }
    let size = fields_size(fields);
    if size > DEFAULT_FIELDS_LIMIT {
        return Err(format!(
            "record too large for \"{name}\": {size} bytes, limit {DEFAULT_FIELDS_LIMIT}"
        ));
    }
    Ok(())
}

/// Like [`check_size`], with the `fields` limit of the project.
pub fn check_size_with(name: &LogName, fields: &Value, limit: usize) -> Result<(), String> {
    if !fields.is_object() {
        return Err(format!(
            "record fields for \"{name}\" must be a JSON object"
        ));
    }
    let size = fields_size(fields);
    if size > limit {
        return Err(format!(
            "record too large for \"{name}\": {size} bytes, limit {limit} (workflows.record_limit_bytes)"
        ));
    }
    Ok(())
}

/// `definitions/records/<name>/<YYYY-MM-DD>.jsonl`, the segment holding `at`'s UTC day.
pub fn segment_path(name: &LogName, at: DateTime<Utc>) -> String {
    segment_path_for_day(name, at.date_naive())
}

/// The segment of a given day.
pub fn segment_path_for_day(name: &LogName, day: NaiveDate) -> String {
    format!("{RECORD_DIR}/{name}/{}.jsonl", day.format("%Y-%m-%d"))
}

/// What a query asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Query {
    /// The newest n records.
    Last(usize),
    /// The records whose `at` is at or after the time (`>=`).
    Since(DateTime<Utc>),
}

impl Default for Query {
    fn default() -> Self {
        Query::Last(DEFAULT_LAST)
    }
}

impl Query {
    /// `Last(n)` with n capped at [`MAX_LAST`]; 0 is refused.
    pub fn last(n: usize) -> Result<Self, String> {
        if n == 0 {
            return Err("last must be at least 1".to_string());
        }
        Ok(Query::Last(n.min(MAX_LAST)))
    }
}

/// Whether a record appended at `at` is past its retention at `now`: `at + days <= now`.
fn is_expired(at: DateTime<Utc>, retention_days: u32, now: DateTime<Utc>) -> bool {
    at + Duration::days(i64::from(retention_days)) <= now
}

/// The records of `lines` (oldest first) a query returns, oldest first. A record whose
/// `at + retention_days <= now` is dropped first; then `Last(n)` takes the newest n and
/// `Since(t)` the records with `at >= t`.
pub fn select(
    lines: &[RecordLine],
    query: Query,
    retention_days: u32,
    now: DateTime<Utc>,
) -> Vec<RecordLine> {
    let mut live: Vec<RecordLine> = lines
        .iter()
        .filter(|line| !is_expired(line.at, retention_days, now))
        .cloned()
        .collect();
    match query {
        Query::Last(n) => {
            let skip = live.len().saturating_sub(n);
            live.drain(..skip);
        }
        Query::Since(since) => live.retain(|line| line.at >= since),
    }
    live
}

/// The position of the next record: seq one past the newest (1 for an empty log) and `at` the
/// later of `now` and the newest `at`, so `at` never goes back when the clock does. Returns
/// `None` when the newest seq is `u64::MAX`, because no seq follows it.
pub fn next_position(
    newest: Option<(u64, DateTime<Utc>)>,
    now: DateTime<Utc>,
) -> Option<(u64, DateTime<Utc>)> {
    match newest {
        None => Some((1, now)),
        Some((seq, at)) => Some((seq.checked_add(1)?, now.max(at))),
    }
}

/// The segments of one log to delete. A segment of day D holds records up to the end of D, so it
/// has expired when `now` is strictly after `D + 1 day + retention_days + 1 day` (one day of
/// slack): kept at exactly that instant, pruned one second later. The log's newest segment (its
/// latest day) is always kept. `days` may come in any order; the paths come back oldest day first.
pub fn expired_segments(
    name: &LogName,
    days: &[NaiveDate],
    retention_days: u32,
    now: DateTime<Utc>,
) -> Vec<String> {
    let Some(newest) = days.iter().max() else {
        return Vec::new();
    };
    let mut expired: Vec<NaiveDate> = days
        .iter()
        .copied()
        .filter(|day| day != newest)
        .filter(|day| {
            let end =
                Utc.from_utc_datetime(&day.succ_opt().unwrap_or(*day).and_time(Default::default()));
            end + Duration::days(i64::from(retention_days) + 1) < now
        })
        .collect();
    expired.sort();
    expired.dedup();
    expired
        .into_iter()
        .map(|day| segment_path_for_day(name, day))
        .collect()
}

/// The `[records]` settings of `project.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordsConfig {
    pub retention_days: u32,
    pub per_log: Vec<(LogName, u32)>,
}

impl Default for RecordsConfig {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_RETENTION_DAYS,
            per_log: Vec::new(),
        }
    }
}

impl RecordsConfig {
    /// Reads the settings; a bad entry is left out (see [`records_problems`]).
    pub fn from_project(project: &ProjectFile) -> Self {
        let mut config = Self::default();
        let Some(table) = project.extra.get(RECORDS_TABLE).and_then(|v| v.as_table()) else {
            return config;
        };
        if let Some(days) = table.get("retention_days").and_then(retention_value) {
            config.retention_days = days;
        }
        if let Some(per_log) = table.get("retention").and_then(|v| v.as_table()) {
            for (key, value) in per_log {
                if let (Ok(name), Some(days)) = (LogName::parse(key), retention_value(value)) {
                    config.per_log.push((name, days));
                }
            }
        }
        config
    }

    /// The retention of a log: its own entry, else the project's, else the default.
    pub fn retention_for(&self, name: &LogName) -> u32 {
        self.per_log
            .iter()
            .find(|(own, _)| own == name)
            .map_or(self.retention_days, |(_, days)| *days)
    }
}

fn retention_value(value: &toml::Value) -> Option<u32> {
    let days = u32::try_from(value.as_integer()?).ok()?;
    RETENTION_BOUNDS.contains(&days).then_some(days)
}

/// One line per bad entry of `[records]`, naming its key.
pub fn records_problems(project: &ProjectFile) -> Vec<Problem> {
    let mut reasons = Vec::new();
    if let Some(value) = project.extra.get(RECORDS_TABLE) {
        match value.as_table() {
            None => reasons.push(format!("{RECORDS_TABLE} must be a table")),
            Some(table) => {
                for (key, value) in table {
                    let at = format!("{RECORDS_TABLE}.{key}");
                    match key.as_str() {
                        "retention_days" => check_days(&at, value, &mut reasons),
                        "retention" => match value.as_table() {
                            None => reasons.push(format!("{at} must be a table")),
                            Some(per_log) => {
                                for (name, value) in per_log {
                                    let at = format!("{at}.{name}");
                                    if let Err(error) = LogName::parse(name) {
                                        reasons.push(format!("{at}: {error}"));
                                    }
                                    check_days(&at, value, &mut reasons);
                                }
                            }
                        },
                        _ => reasons.push(format!("{at} is not a known setting")),
                    }
                }
            }
        }
    }
    reasons
        .into_iter()
        .map(|reason| Problem {
            path: PROJECT_FILE.to_string(),
            reason,
        })
        .collect()
}

fn check_days(at: &str, value: &toml::Value, reasons: &mut Vec<String>) {
    if retention_value(value).is_none() {
        reasons.push(format!(
            "{at}: retention must be a whole number of days from 1 to 365"
        ));
    }
}
