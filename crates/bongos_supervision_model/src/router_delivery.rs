//! What the router adds around [`crate::router::route`]: the silence check on the watcher host,
//! finished-job notices, the notices file and retention.

use std::collections::BTreeSet;

use crate::alert::{ALERT_SCHEMA, AlertLine, RepeatState};
use crate::router::{
    AlertRow, AlertState, Delivery, Incoming, JOB_KEY_PREFIX, JOBS_WATCHER, Routed, RoutedTo,
    parse_alert_key,
};
use crate::snapshot::Timestamp;
use crate::watchers::{Severity, Target, To};

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;
/// The notices file keeps this many of the newest notices.
pub const NOTICES_CAP: usize = 200;

pub const SILENCE_KEY: &str = "silence:watcher-host";
pub const SILENCE_WATCHER: &str = "watcher-host";

/// An alert before it has a sequence number or a repeat verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertDraft {
    pub watcher: String,
    pub kind: Severity,
    pub key: String,
    pub target: Target,
    pub severity: Severity,
    pub to: To,
    pub text: String,
}

impl AlertDraft {
    /// Makes the line: the same repeat rule as the watcher host. A wake of the same key and
    /// target within `repeat_minutes` of the last one that was not `again` is `again`; only a
    /// wake that is not `again` restarts the window. `n` is the line's sequence number.
    pub fn finalize(
        self,
        repeat: &mut RepeatState,
        repeat_minutes: u64,
        now: Timestamp,
        n: u64,
    ) -> AlertLine {
        let woke_key = format!("{}@{}", self.key, self.target.id());
        let again = repeat
            .last_woke
            .get(&woke_key)
            .is_some_and(|last| now - last < repeat_minutes as i64 * MINUTE_MS);
        if !again {
            repeat.last_woke.insert(woke_key, now);
        }
        AlertLine {
            schema: ALERT_SCHEMA.into(),
            seq: n,
            at: now,
            watcher: self.watcher,
            kind: self.kind,
            key: self.key,
            target: self.target,
            severity: self.severity,
            to: self.to,
            text: self.text,
            late: false,
            again,
            notified: false,
        }
    }

    /// The draft as a router input with synthetic number `n`.
    pub fn into_incoming(
        self,
        repeat: &mut RepeatState,
        repeat_minutes: u64,
        now: Timestamp,
        n: u64,
    ) -> Incoming {
        Incoming::synthetic(n, self.finalize(repeat, repeat_minutes, now, n))
    }
}

/// The person alert for a silent watcher host, when work is `live` and the last heartbeat or the
/// host's last pass is strictly more than `heartbeat_minutes + debounce_seconds` old. A time
/// that is `None` (never recorded) is not judged. The text names the older stale time.
pub fn silence_alert(
    now: Timestamp,
    last_heartbeat_at: Option<Timestamp>,
    host_last_pass: Option<Timestamp>,
    heartbeat_minutes: u64,
    debounce_seconds: u64,
    live: bool,
) -> Option<AlertDraft> {
    if !live {
        return None;
    }
    let limit = heartbeat_minutes as i64 * MINUTE_MS + debounce_seconds as i64 * 1000;
    let since = [last_heartbeat_at, host_last_pass]
        .into_iter()
        .flatten()
        .filter(|at| now - at > limit)
        .min()?;
    Some(AlertDraft {
        watcher: SILENCE_WATCHER.into(),
        kind: Severity::Alert,
        key: SILENCE_KEY.into(),
        target: Target::Project,
        severity: Severity::Alert,
        to: To::Person,
        text: format!(
            "the watcher host has been silent since {}",
            format_time(since)
        ),
    })
}

/// A job that finished, for [`job_notices`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedJob {
    pub id: String,
    pub text: String,
    pub at: Timestamp,
}

/// In [`crate::router::WakeMode::Jobs`]: one notice per finished job, to the person. A notice is
/// a report (kind `Report`) in state `Woke`, routed to the person, so attached windows toast it
/// and `notices.md` lists it. A job in `delivered` (see [`delivered_job_ids`]) or repeated in `jobs` is skipped,
/// so a replay delivers once. Row keys are `router-<first_n>`, `router-<first_n + 1>` and so on.
pub fn job_notices(
    jobs: &[FinishedJob],
    delivered: &BTreeSet<String>,
    now: Timestamp,
    first_n: u64,
) -> Vec<Routed> {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::new();
    for job in jobs {
        if delivered.contains(&job.id) || !seen.insert(&job.id) {
            continue;
        }
        let n = first_n + out.len() as u64;
        let line = AlertLine {
            schema: ALERT_SCHEMA.into(),
            seq: n,
            at: job.at,
            watcher: JOBS_WATCHER.into(),
            kind: Severity::Report,
            key: format!("{JOB_KEY_PREFIX}{}", job.id),
            target: Target::Project,
            severity: Severity::Report,
            to: To::Person,
            text: job.text.clone(),
            late: false,
            again: false,
            notified: false,
        };
        let incoming = Incoming::synthetic(n, line.clone());
        out.push(Routed {
            key: incoming.row_key(),
            row: AlertRow {
                line,
                state: AlertState::Woke,
                routed_to: RoutedTo::Person,
                at: now,
            },
            deliveries: vec![Delivery::Person],
        });
    }
    out
}

/// The ids of the jobs that already have a notice row.
pub fn delivered_job_ids(rows: &[AlertRow]) -> BTreeSet<String> {
    rows.iter()
        .filter(|row| row.line.watcher == JOBS_WATCHER)
        .filter_map(|row| row.line.key.strip_prefix(JOB_KEY_PREFIX))
        .map(str::to_string)
        .collect()
}

/// `notices.md`: the newest [`NOTICES_CAP`] rows for the person (woke them, or the watcher host
/// already notified them), newest first, one line each. Heartbeat reports, repeats and muted
/// rows are not listed.
pub fn render_notices(rows: &[AlertRow]) -> String {
    let mut sorted: Vec<&AlertRow> = rows
        .iter()
        .filter(|row| {
            (row.state == AlertState::Woke && row.routed_to == RoutedTo::Person)
                || row.routed_to == RoutedTo::Notified
        })
        .collect();
    sorted.sort_by(|a, b| {
        (b.line.at, b.line.seq, &b.line.key).cmp(&(a.line.at, a.line.seq, &a.line.key))
    });
    let mut out = String::from("# bongos notices\n\n");
    for row in sorted.into_iter().take(NOTICES_CAP) {
        let line = &row.line;
        let severity = match line.severity {
            Severity::Report => "report",
            Severity::Alert => "alert",
        };
        out.push_str(&format!(
            "- {} {severity}: {} ({})\n",
            format_time(line.at),
            line.text.replace('\n', " "),
            line.key
        ));
    }
    out
}

/// The keys of the rows routed more than `retention_days` before `now`, from `(key, row)` pairs;
/// rows whose key is not an alert key are left alone. Keys come out in the input order.
pub fn expired_alert_rows(
    rows: &[(String, AlertRow)],
    now: Timestamp,
    retention_days: u64,
) -> Vec<String> {
    let limit = retention_days as i64 * DAY_MS;
    rows.iter()
        .filter(|(key, row)| parse_alert_key(key).is_some() && now - row.at > limit)
        .map(|(key, _)| key.clone())
        .collect()
}

/// `YYYY-MM-DD HH:MM` in UTC.
pub fn format_time(at: Timestamp) -> String {
    let minutes = at.div_euclid(MINUTE_MS);
    let days = minutes.div_euclid(1440);
    let of_day = minutes.rem_euclid(1440);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        of_day / 60,
        of_day % 60
    )
}
