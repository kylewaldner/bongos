//! Person alerts: the needs that only a person can answer, the text of the issue each one is
//! told in, the hidden marker that names the issue's need, the throttle of follow-up comments,
//! and the record of the alert repository.
//!
//! Everything here is pure: no clock and no IO. Times are unix seconds passed in by the caller.
//! Every text written to the host goes through a scrub the caller passes in; the scrub runs over
//! the finished text, and the marker of a body is appended after it, so no scrub can alter it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// The record name of the alert record (`hosted/alerts`).
pub const ALERTS_RECORD: &str = "alerts";
/// The label every alert issue carries.
pub const ALERT_LABEL: &str = "bongos-alert";
/// At most this many evidence lines are kept.
pub const EVIDENCE_LINES: usize = 8;
/// At most this many characters of an evidence line are kept.
pub const EVIDENCE_LINE_CHARS: usize = 200;

const MARKER_PREFIX: &str = "<!-- bongos-alert v1 project=";
const MARKER_NEED: &str = " need=";
const MARKER_SUFFIX: &str = " -->";
const HASH_DIGITS: usize = 16;
/// The subject of the dispatch hold for a pause longer than its limit.
pub const PAUSE_OVER_LIMIT: &str = "pause-over-limit";
/// The subject of the needs about the verify run.
pub const VERIFY_SUBJECT: &str = "verify";

/// The kind of a need.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum NeedKind {
    /// A task halted with no item holding it, or held by an item a person must answer.
    NeedsYou,
    /// A fix-queue item ran out of repair attempts.
    RepairExhausted,
    /// The verify run failed.
    VerifyFailed,
    /// Dispatch is held, or a pause outlived its limit.
    DispatchHeld,
    /// A watcher saw something the pass cannot clear by itself.
    WatcherAlert,
    /// A fix-queue item holds a run that hit the job time limit.
    TimeLimit,
    /// A fix-queue item has been claimed longer than a hosted job can run.
    StaleClaim,
}

impl NeedKind {
    pub const ALL: [NeedKind; 7] = [
        NeedKind::NeedsYou,
        NeedKind::RepairExhausted,
        NeedKind::VerifyFailed,
        NeedKind::DispatchHeld,
        NeedKind::WatcherAlert,
        NeedKind::TimeLimit,
        NeedKind::StaleClaim,
    ];

    /// The word of the kind, the first part of a need's key.
    pub fn word(self) -> &'static str {
        match self {
            NeedKind::NeedsYou => "needs-you",
            NeedKind::RepairExhausted => "repair-exhausted",
            NeedKind::VerifyFailed => "verify-failed",
            NeedKind::DispatchHeld => "dispatch-held",
            NeedKind::WatcherAlert => "watcher",
            NeedKind::TimeLimit => "time-limit",
            NeedKind::StaleClaim => "stale-claim",
        }
    }

    /// The kind of a word, or `None` for a word that names no kind.
    pub fn from_word(word: &str) -> Option<NeedKind> {
        NeedKind::ALL.into_iter().find(|kind| kind.word() == word)
    }
}

/// Something only a person can answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub kind: NeedKind,
    /// The identity within the kind: a task id, an item (`fixes#3`), `verify`,
    /// `pause-over-limit`, or `<watcher>:<run>`.
    pub subject: String,
    /// One plain line.
    pub reason: String,
    /// At most 8 lines of at most 200 characters (see [`bound_evidence`]).
    pub evidence: Vec<String>,
    /// The one command that clears the need.
    pub clear: String,
    /// The window command that clears the need, as text (its name and keys), when there is one.
    /// It is told before `clear` and changes neither the key, the title nor the marker.
    pub window: Option<String>,
}

impl Need {
    /// A need with its evidence cut to its bound.
    pub fn new(
        kind: NeedKind,
        subject: impl Into<String>,
        reason: impl Into<String>,
        evidence: Vec<String>,
        clear: impl Into<String>,
    ) -> Need {
        Need {
            kind,
            subject: subject.into(),
            reason: reason.into(),
            evidence: bound_evidence(&evidence),
            clear: clear.into(),
            window: None,
        }
    }

    /// The need with `route`, the window command that clears it, told before the command.
    pub fn with_window(mut self, route: impl Into<String>) -> Need {
        self.window = Some(route.into());
        self
    }

    /// `<kind word>/<subject>`: the need's identity across passes.
    pub fn key(&self) -> String {
        format!("{}/{}", self.kind.word(), self.subject)
    }

    /// The issue title. It depends on the kind and subject only, never on the evidence, so it is
    /// the same on every pass, and two needs have the same title only when their keys match.
    pub fn title(&self) -> String {
        let subject = self.subject.as_str();
        match self.kind {
            NeedKind::NeedsYou => format!("Needs you: task {subject}"),
            NeedKind::RepairExhausted => format!("Repair out of attempts: {subject}"),
            NeedKind::VerifyFailed if subject == VERIFY_SUBJECT => "Verify failed".to_string(),
            NeedKind::VerifyFailed => format!("Verify failed: {subject}"),
            NeedKind::DispatchHeld if subject == PAUSE_OVER_LIMIT => {
                "Pause longer than its limit".to_string()
            }
            NeedKind::DispatchHeld if subject == VERIFY_SUBJECT => {
                "Dispatch held: verify not passed".to_string()
            }
            NeedKind::DispatchHeld => format!("Dispatch held: {subject}"),
            NeedKind::WatcherAlert => match subject.rsplit_once(':') {
                Some((watcher, run)) => format!("Watcher {watcher}: run {run}"),
                None => format!("Watcher {subject}"),
            },
            NeedKind::TimeLimit => format!("Job time limit: {subject}"),
            NeedKind::StaleClaim => format!("Claimed too long: {subject}"),
        }
    }
}

/// The first 8 lines of `evidence`, each cut to its first 200 characters (characters, never
/// bytes, so a cut never splits one).
pub fn bound_evidence(evidence: &[String]) -> Vec<String> {
    evidence
        .iter()
        .take(EVIDENCE_LINES)
        .map(|line| line.chars().take(EVIDENCE_LINE_CHARS).collect())
        .collect()
}

fn hash16(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(HASH_DIGITS / 2)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What a marker names: hashes of the project id and of the need's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    /// The first 16 hex digits of the SHA-256 of the project id.
    pub project: String,
    /// The first 16 hex digits of the SHA-256 of the need's key.
    pub need: String,
}

impl Marker {
    /// The marker of `key` in the project `project_id`.
    pub fn of(project_id: &str, key: &str) -> Marker {
        Marker {
            project: hash16(project_id),
            need: hash16(key),
        }
    }

    /// The marker's line.
    pub fn line(&self) -> String {
        format!(
            "{MARKER_PREFIX}{}{MARKER_NEED}{}{MARKER_SUFFIX}",
            self.project, self.need
        )
    }
}

/// The hidden line that ends an alert issue's body:
/// `<!-- bongos-alert v1 project=<16 hex> need=<16 hex> -->`. It names neither the project nor
/// the need in plain words.
pub fn marker(project_id: &str, key: &str) -> String {
    Marker::of(project_id, key).line()
}

fn is_hash(text: &str) -> bool {
    text.len() == HASH_DIGITS
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn parse_marker_line(line: &str) -> Option<Marker> {
    let rest = line.strip_prefix(MARKER_PREFIX)?;
    let rest = rest.strip_suffix(MARKER_SUFFIX)?;
    let (project, need) = rest.split_once(MARKER_NEED)?;
    (is_hash(project) && is_hash(need)).then(|| Marker {
        project: project.to_string(),
        need: need.to_string(),
    })
}

/// The marker of an issue body: its last well-formed marker line, or `None` when it has none (an
/// issue without one is never touched). A line is a marker only when it is exactly the marker
/// format, with lowercase hex digits; spaces at the ends of the line and a `\r` are ignored.
pub fn parse_marker(body: &str) -> Option<Marker> {
    body.lines()
        .rev()
        .find_map(|line| parse_marker_line(line.trim()))
}

/// Why a text could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// The rendered body does not end with its marker, so it would not be found again.
    MarkerLost,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::MarkerLost => write!(f, "the alert text lost its marker"),
        }
    }
}

impl std::error::Error for RenderError {}

/// The scrub every written text goes through: it takes the finished text and returns it with
/// every secret and private name replaced.
pub type Scrub<'a> = &'a dyn Fn(&str) -> String;

/// Unix seconds as `YYYY-MM-DD HH:MM UTC`, worked out without reading the clock.
pub fn format_utc(unix_seconds: u64) -> String {
    let days = unix_seconds / 86_400;
    let seconds = unix_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        seconds / 3600,
        (seconds % 3600) / 60
    )
}

/// The calendar date of a count of days since 1970-01-01 (the proleptic Gregorian calendar).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    (year, month, day)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn evidence_block(evidence: &[String]) -> String {
    let lines = bound_evidence(evidence);
    if lines.is_empty() {
        return "Evidence: no evidence\n".to_string();
    }
    let mut text = String::from("Evidence:\n\n```text\n");
    for line in &lines {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("```\n");
    text
}

/// The issue title, scrubbed.
pub fn render_title(need: &Need, scrub: Scrub<'_>) -> String {
    one_line(&scrub(&need.title()))
}

/// The issue body: the reason, the status line ("Seen on N passes, last at <UTC time>"), the
/// evidence and the clearing command (after the window command, when the need has one),
/// scrubbed, then the marker of the need in `project_id`.
/// The body is checked to end with its marker before it is returned.
pub fn render_body(
    project_id: &str,
    need: &Need,
    seen: u64,
    last_seen: u64,
    scrub: Scrub<'_>,
) -> Result<String, RenderError> {
    let passes = if seen == 1 { "pass" } else { "passes" };
    let lead = match &need.window {
        Some(route) => format!(
            "To clear it, in the window run {}, or run:",
            one_line(route)
        ),
        None => "To clear it, run:".to_string(),
    };
    let text = format!(
        "{reason}\n\nSeen on {seen} {passes}, last at {time}.\n\n{evidence}\n{lead}\n\n```text\n{clear}\n```\n",
        reason = one_line(&need.reason),
        time = format_utc(last_seen),
        evidence = evidence_block(&need.evidence),
        clear = one_line(&need.clear),
    );
    let mut body = scrub(&text);
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let expected = Marker::of(project_id, &need.key());
    let line = expected.line();
    body.push('\n');
    body.push_str(&line);
    if body.ends_with(&line) && parse_marker(&body).as_ref() == Some(&expected) {
        Ok(body)
    } else {
        Err(RenderError::MarkerLost)
    }
}

/// A follow-up comment on a need still open: "Still open: <reason>" and the current evidence,
/// scrubbed.
pub fn render_comment(need: &Need, scrub: Scrub<'_>) -> String {
    let text = format!(
        "Still open: {}\n\n{}",
        one_line(&need.reason),
        evidence_block(&need.evidence)
    );
    scrub(&text)
}

/// The note written before an issue is closed: "Cleared: <reason>. Closed by bongos.", scrubbed.
pub fn render_closing(reason: &str, scrub: Scrub<'_>) -> String {
    let reason = one_line(reason);
    let reason = reason.trim_end_matches('.');
    scrub(&format!("Cleared: {reason}. Closed by bongos."))
}

/// The note on a duplicate issue of a need, closed in favor of issue `number`.
pub fn render_duplicate(number: u64) -> String {
    format!("Duplicate of #{number}.")
}

/// The full hex SHA-256 of evidence lines that are already scrubbed. Each line is preceded by
/// its length in bytes, so lines that join to the same text still hash apart.
pub fn evidence_hash(scrubbed_evidence: &[String]) -> String {
    let mut hasher = Sha256::new();
    for line in scrubbed_evidence {
        hasher.update((line.len() as u64).to_le_bytes());
        hasher.update(line.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether an open need's issue gets a comment this pass: when the evidence hash differs from
/// the recorded one, or when at least `every_hours` passed since the last comment, by `now`.
pub fn comment_due(
    last_comment_at: u64,
    recorded_hash: &str,
    hash: &str,
    now: u64,
    every_hours: u64,
) -> bool {
    recorded_hash != hash || now.saturating_sub(last_comment_at) >= every_hours.saturating_mul(3600)
}

/// How the last sync with the alert repository went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOutcome {
    #[default]
    Ok,
    Unreachable,
    Refused,
}

/// The last sync.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncFacts {
    /// The pass's `now`.
    pub at: u64,
    pub outcome: SyncOutcome,
    /// Scrubbed; empty when the sync went well.
    pub reason: String,
    /// How many passes in a row, this one included, the sync did not go well; 0 after one that
    /// did.
    pub failed_passes: u64,
}

/// After this many passes in a row whose sync did not go well, the pass fails visibly.
pub const ALERT_FAIL_AFTER: u64 = 3;

/// Why the pass fails for its alert sync: `Some` when the sync did not go well on
/// [`ALERT_FAIL_AFTER`] passes in a row or more.
pub fn failing_reason(record: &AlertsRecord) -> Option<String> {
    let sync = &record.sync;
    if sync.outcome == SyncOutcome::Ok || sync.failed_passes < ALERT_FAIL_AFTER {
        return None;
    }
    let word = match sync.outcome {
        SyncOutcome::Ok => "ok",
        SyncOutcome::Unreachable => "unreachable",
        SyncOutcome::Refused => "refused",
    };
    let reason = if sync.reason.is_empty() {
        "no reason was recorded"
    } else {
        sync.reason.as_str()
    };
    Some(format!(
        "the alert sync failed {} passes in a row ({word}): {reason}",
        sync.failed_passes
    ))
}

/// Who can read the alert repository and the project repository, as last checked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visibility {
    pub checked_at: u64,
    /// Read by the sync with the alert token.
    pub alert_public: bool,
    /// Read by the caller with the pass's own call options.
    pub project_private: bool,
}

/// The last check of the alert token's reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenCheck {
    pub checked_at: u64,
    pub ok: bool,
    /// Scrubbed; empty when the token is fine.
    pub reason: String,
    /// A hash of the set of repositories the check probed (never their names); a verdict about
    /// another set does not hold.
    pub probed: String,
}

/// An open alert issue and its counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenIssue {
    /// The need's key.
    pub key: String,
    pub number: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub clear: String,
    #[serde(default)]
    pub opened_at: u64,
    /// The passes that saw the need.
    #[serde(default)]
    pub seen: u64,
    #[serde(default)]
    pub last_comment_at: u64,
    /// The [`evidence_hash`] of the evidence last told.
    #[serde(default)]
    pub evidence_hash: String,
}

/// The body of `hosted/alerts`: a cache of the alert repository's state. The host's open issues
/// are the truth. Every table may be missing; a missing one reads as its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsRecord {
    /// The alert repository the record is about (`owner/name`).
    pub repository: String,
    pub sync: SyncFacts,
    pub visibility: Visibility,
    pub token: TokenCheck,
    pub open: Vec<OpenIssue>,
}

impl AlertsRecord {
    /// The record of a body.
    pub fn parse(body: &str) -> Result<AlertsRecord, String> {
        toml::from_str(body).map_err(|error| format!("the alert record does not parse: {error}"))
    }

    /// The record's body.
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self)
            .map_err(|error| format!("the alert record does not serialize: {error}"))
    }

    /// The open issue recorded for `key`.
    pub fn open_issue(&self, key: &str) -> Option<&OpenIssue> {
        self.open.iter().find(|issue| issue.key == key)
    }
}
