//! Who is the authority of a project: the `[authority]` table of `project.toml`, the layout of
//! the shared state refs, the retry rules for talking to the remote, how fresh a shown value is,
//! lock expiry, and the rule that decides whether a change to the authority is allowed. Pure
//! data and functions; no I/O and no clock (callers pass the time in).

use std::fmt;
use std::time::Duration;

use bongos_work_model::AuthorKind;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

/// A point in time as whole seconds since the Unix epoch.
pub type UnixSeconds = u64;

/// How long before `now` `then` was, as "5m ago".
pub fn age_ago(now: UnixSeconds, then: UnixSeconds) -> String {
    bongos_core::time::format_age(
        bongos_core::time::Timestamp::from_unix_seconds(i64::try_from(then).unwrap_or(i64::MAX)),
        bongos_core::time::Timestamp::from_unix_seconds(i64::try_from(now).unwrap_or(i64::MAX)),
        bongos_core::time::AgeStyle::Short,
    )
}

/// The authority system of a project that has no remote authority.
pub const LOCAL: &str = "local";
/// The authority system that keeps shared state in a GitHub repository.
pub const GITHUB: &str = "github";
/// The schema version of the shared state this bongos reads and writes.
pub const STATE_SCHEMA: u32 = 1;
/// The commit trailer key that names the handoff number of an authority change.
pub const HANDOFF_TRAILER: &str = "Bongos-Handoff";

const AUTHORITY_TABLE: &str = "authority";

/// How a finished change reaches the shared branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LandingPath {
    /// Land directly while holding the project lock.
    #[default]
    Lock,
    /// Land through a pull request.
    PullRequest,
}

impl LandingPath {
    /// The word written in `project.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            LandingPath::Lock => "lock",
            LandingPath::PullRequest => "pull-request",
        }
    }

    /// Reads the word written in `project.toml`; `None` for any other word.
    pub fn parse(word: &str) -> Option<LandingPath> {
        match word {
            "lock" => Some(LandingPath::Lock),
            "pull-request" => Some(LandingPath::PullRequest),
            _ => None,
        }
    }
}

/// Why the `[authority]` table could not be read. Every variant names the key at fault.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthorityParseError {
    /// The project file is not valid TOML.
    NotToml(String),
    /// A key has a value of the wrong type.
    WrongType { key: String, expected: &'static str },
    /// The `landing` key holds a word that is not a landing path.
    UnknownLanding(String),
}

impl fmt::Display for AuthorityParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthorityParseError::NotToml(message) => {
                write!(f, "the project file is not valid TOML: {message}")
            }
            AuthorityParseError::WrongType { key, expected } => {
                write!(f, "the authority key `{key}` must be {expected}")
            }
            AuthorityParseError::UnknownLanding(word) => write!(
                f,
                "the authority key `landing` must be `lock` or `pull-request`, not `{word}`"
            ),
        }
    }
}

impl std::error::Error for AuthorityParseError {}

/// The `[authority]` table of a project: which system owns the project's shared state.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorityRecord {
    /// The authority system, `local` or `github` or a name a newer bongos knows.
    pub system: String,
    /// How many times the authority has been handed over.
    pub handoff: u64,
    /// The remote of the authority, when it has one.
    pub remote: Option<String>,
    /// How changes reach the shared branch.
    pub landing: LandingPath,
    /// Keys this bongos does not know, kept so a file written by another version round-trips.
    pub extra: Table,
}

impl Default for AuthorityRecord {
    /// The authority of a project with no `[authority]` table: local, handoff 0.
    fn default() -> Self {
        AuthorityRecord {
            system: LOCAL.to_string(),
            handoff: 0,
            remote: None,
            landing: LandingPath::Lock,
            extra: Table::new(),
        }
    }
}

impl AuthorityRecord {
    /// Reads the `[authority]` table out of the text of a `project.toml`. A file without the
    /// table gives the default (local, handoff 0).
    pub fn parse_project_toml(text: &str) -> Result<AuthorityRecord, AuthorityParseError> {
        let root: Table = text
            .parse()
            .map_err(|error: toml::de::Error| AuthorityParseError::NotToml(error.to_string()))?;
        match root.get(AUTHORITY_TABLE) {
            None => Ok(AuthorityRecord::default()),
            Some(Value::Table(table)) => AuthorityRecord::from_table(table),
            Some(_) => Err(AuthorityParseError::WrongType {
                key: AUTHORITY_TABLE.to_string(),
                expected: "a table",
            }),
        }
    }

    /// Reads the contents of an `[authority]` table; missing keys take their defaults and
    /// unknown keys go to `extra`.
    pub fn from_table(table: &Table) -> Result<AuthorityRecord, AuthorityParseError> {
        let mut record = AuthorityRecord::default();
        for (key, value) in table {
            match (key.as_str(), value) {
                ("system", Value::String(system)) => record.system = system.clone(),
                ("system", _) => return Err(wrong_type("system", "a string")),
                ("handoff", Value::Integer(n)) => {
                    record.handoff =
                        u64::try_from(*n).map_err(|_| wrong_type("handoff", "a whole number"))?;
                }
                ("handoff", _) => return Err(wrong_type("handoff", "a whole number")),
                ("remote", Value::String(remote)) => record.remote = Some(remote.clone()),
                ("remote", _) => return Err(wrong_type("remote", "a string")),
                ("landing", Value::String(word)) => {
                    record.landing = LandingPath::parse(word)
                        .ok_or_else(|| AuthorityParseError::UnknownLanding(word.clone()))?;
                }
                ("landing", _) => return Err(wrong_type("landing", "a string")),
                _ => {
                    record.extra.insert(key.clone(), value.clone());
                }
            }
        }
        Ok(record)
    }

    /// The contents of the `[authority]` table: the known keys, then the unknown ones.
    pub fn to_table(&self) -> Table {
        let mut table = self.extra.clone();
        table.insert("system".into(), Value::String(self.system.clone()));
        table.insert(
            "handoff".into(),
            Value::Integer(i64::try_from(self.handoff).unwrap_or(i64::MAX)),
        );
        if let Some(remote) = &self.remote {
            table.insert("remote".into(), Value::String(remote.clone()));
        }
        table.insert(
            "landing".into(),
            Value::String(self.landing.as_str().into()),
        );
        table
    }

    /// The `[authority]` table as TOML text, ready to put back in a project file.
    pub fn to_toml_string(&self) -> String {
        let mut root = Table::new();
        root.insert(AUTHORITY_TABLE.into(), Value::Table(self.to_table()));
        // A table of plain values always serializes.
        toml::to_string(&root).unwrap_or_default()
    }
}

fn wrong_type(key: &str, expected: &'static str) -> AuthorityParseError {
    AuthorityParseError::WrongType {
        key: key.to_string(),
        expected,
    }
}

/// The remote state was written by a newer schema than this bongos reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchemaTooNew {
    /// The schema found on the remote.
    pub found: u32,
    /// The newest schema this bongos knows.
    pub known: u32,
}

impl fmt::Display for SchemaTooNew {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the project's state was written by a newer bongos (schema {}; this bongos knows schema {}); install a newer release",
            self.found, self.known
        )
    }
}

impl std::error::Error for SchemaTooNew {}

/// Accepts a schema this bongos can read (its own or older) and refuses a newer one.
pub fn check_schema(found: u32) -> Result<(), SchemaTooNew> {
    if found > STATE_SCHEMA {
        Err(SchemaTooNew {
            found,
            known: STATE_SCHEMA,
        })
    } else {
        Ok(())
    }
}

/// Why a name cannot be used as one segment of a ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentError {
    /// The rejected text.
    pub segment: String,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl fmt::Display for SegmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}` cannot be used in a ref: {}",
            self.segment, self.reason
        )
    }
}

impl std::error::Error for SegmentError {}

/// Checks that `segment` stays inside its namespace: not empty, no `/`, no `..`, no whitespace
/// or control characters, and not starting with `-` or `.`.
pub fn validate_segment(segment: &str) -> Result<(), SegmentError> {
    let reason = if segment.is_empty() {
        Some("it is empty")
    } else if segment.contains('/') {
        Some("it contains a slash")
    } else if segment.contains("..") {
        Some("it contains `..`")
    } else if segment.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Some("it contains whitespace or a control character")
    } else if segment.starts_with('-') || segment.starts_with('.') {
        Some("it starts with `-` or `.`")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(SegmentError {
            segment: segment.to_string(),
            reason,
        }),
        None => Ok(()),
    }
}

/// The name of one bongos engine (one machine's bongos). Never empty, never contains a slash
/// or whitespace.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EngineId(String);

impl EngineId {
    /// Builds an engine id, refusing a name that could not be a ref segment.
    pub fn new(id: impl Into<String>) -> Result<EngineId, SegmentError> {
        let id = id.into();
        validate_segment(&id)?;
        Ok(EngineId(id))
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is a GitHub-hosted runner's engine (its id starts with
    /// [`HOSTED_ENGINE_PREFIX`]) rather than a person's machine.
    pub fn is_hosted(&self) -> bool {
        self.0.starts_with(HOSTED_ENGINE_PREFIX)
    }
}

/// The start of every GitHub-hosted runner's engine id.
pub const HOSTED_ENGINE_PREFIX: &str = "hosted-";

impl TryFrom<String> for EngineId {
    type Error = SegmentError;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        EngineId::new(id)
    }
}

impl From<EngineId> for String {
    fn from(id: EngineId) -> String {
        id.0
    }
}

impl fmt::Display for EngineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One record of the shared state; each lives at its own ref.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RecordKey {
    Meta,
    Task(String),
    Lane {
        engine: EngineId,
        lane: String,
    },
    Queue(String),
    Pool(String),
    Trigger(String),
    Ledger(EngineId),
    Inbox(String),
    Handoff(u64),
    Lock(String),
    /// A record of the GitHub-hosted lanes (such as `pass`, `verify`, `pause`,
    /// `cancel-<run id>` or `firing-<id>`).
    Hosted(String),
    /// The run record of a branch-owning task group, keyed by the group's task id. Kept apart
    /// from the group's task record so a write of one never touches the other.
    Group(String),
    /// The work-ahead record of a leaf worked ahead of its parent, keyed by the leaf's task id.
    /// Taken in place of the leaf's task record: the top-level task's own record is untouched.
    WorkAhead(String),
}

/// A kind of record, for listing the records of one kind that exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecordKind {
    /// The records of [`RecordKey::Hosted`].
    Hosted,
    /// The records of [`RecordKey::WorkAhead`].
    WorkAhead,
}

impl RecordKind {
    /// Whether `key` is a record of this kind.
    pub fn includes(self, key: &RecordKey) -> bool {
        match self {
            RecordKind::Hosted => matches!(key, RecordKey::Hosted(_)),
            RecordKind::WorkAhead => matches!(key, RecordKey::WorkAhead(_)),
        }
    }

    /// The prefix every ref of a record of this kind starts with.
    pub fn ref_prefix(self) -> String {
        refs::kind_prefix(self)
    }
}

/// The only place the ref strings appear.
pub mod refs {
    use super::{EngineId, RecordKey, RecordKind, STATE_SCHEMA, validate_segment};

    /// Everything bongos keeps on the remote lives under this prefix.
    pub const PREFIX: &str = "refs/bongos/";
    /// The refspec that fetches the remote's bongos refs into the local mirror.
    pub const FETCH_REFSPEC: &str = "+refs/bongos/*:refs/bongos-remote/*";
    /// Where the fetched refs are mirrored locally.
    pub const MIRROR_PREFIX: &str = "refs/bongos-remote/";

    fn state_prefix() -> String {
        format!("{PREFIX}state/v{STATE_SCHEMA}/")
    }

    pub(super) fn name(key: &RecordKey) -> String {
        let state = state_prefix();
        match key {
            RecordKey::Meta => format!("{state}meta"),
            RecordKey::Task(id) => format!("{state}task/{id}"),
            RecordKey::Lane { engine, lane } => format!("{state}lane/{engine}/{lane}"),
            RecordKey::Queue(name) => format!("{state}queue/{name}"),
            RecordKey::Pool(name) => format!("{state}pool/{name}"),
            RecordKey::Trigger(name) => format!("{state}trigger/{name}"),
            RecordKey::Ledger(engine) => format!("{state}ledger/{engine}"),
            RecordKey::Inbox(id) => format!("{state}inbox/{id}"),
            RecordKey::Handoff(n) => format!("{state}handoff/{n}"),
            RecordKey::Lock(name) => format!("{PREFIX}locks/{name}"),
            RecordKey::Hosted(name) => format!("{state}hosted/{name}"),
            RecordKey::Group(id) => format!("{state}group/{id}"),
            RecordKey::WorkAhead(child) => format!("{state}workahead/{child}"),
        }
    }

    pub(super) fn kind_prefix(kind: RecordKind) -> String {
        let state = state_prefix();
        match kind {
            RecordKind::Hosted => format!("{state}hosted/"),
            RecordKind::WorkAhead => format!("{state}workahead/"),
        }
    }

    pub(super) fn parse(text: &str) -> Option<RecordKey> {
        if let Some(name) = text.strip_prefix(&format!("{PREFIX}locks/")) {
            return segment(name).map(|name| RecordKey::Lock(name.to_string()));
        }
        let rest = text.strip_prefix(&state_prefix())?;
        if rest == "meta" {
            return Some(RecordKey::Meta);
        }
        let (kind, tail) = rest.split_once('/')?;
        let key = match kind {
            "task" => RecordKey::Task(segment(tail)?.to_string()),
            "queue" => RecordKey::Queue(segment(tail)?.to_string()),
            "pool" => RecordKey::Pool(segment(tail)?.to_string()),
            "trigger" => RecordKey::Trigger(segment(tail)?.to_string()),
            "inbox" => RecordKey::Inbox(segment(tail)?.to_string()),
            "hosted" => RecordKey::Hosted(segment(tail)?.to_string()),
            "group" => RecordKey::Group(segment(tail)?.to_string()),
            "workahead" => RecordKey::WorkAhead(segment(tail)?.to_string()),
            "ledger" => RecordKey::Ledger(EngineId::new(tail).ok()?),
            "handoff" => {
                let n: u64 = segment(tail)?.parse().ok()?;
                RecordKey::Handoff(n)
            }
            "lane" => {
                let (engine, lane) = tail.split_once('/')?;
                RecordKey::Lane {
                    engine: EngineId::new(engine).ok()?,
                    lane: segment(lane)?.to_string(),
                }
            }
            _ => return None,
        };
        // Only the canonical spelling is accepted (no leading zeros in a handoff number).
        (name(&key) == text).then_some(key)
    }

    fn segment(text: &str) -> Option<&str> {
        validate_segment(text).ok().map(|()| text)
    }
}

impl RecordKey {
    /// Checks every name inside the key; a key that passes can never leave its namespace.
    pub fn validated(self) -> Result<RecordKey, SegmentError> {
        match &self {
            RecordKey::Meta | RecordKey::Handoff(_) | RecordKey::Ledger(_) => {}
            RecordKey::Lane { lane, .. } => validate_segment(lane)?,
            RecordKey::Task(name)
            | RecordKey::Queue(name)
            | RecordKey::Pool(name)
            | RecordKey::Trigger(name)
            | RecordKey::Inbox(name)
            | RecordKey::Lock(name)
            | RecordKey::Hosted(name)
            | RecordKey::Group(name)
            | RecordKey::WorkAhead(name) => validate_segment(name)?,
        }
        Ok(self)
    }

    /// The full ref name of the record. Call [`RecordKey::validated`] first on a key built
    /// from outside input.
    pub fn ref_name(&self) -> String {
        refs::name(self)
    }

    /// The key a ref name stands for; the inverse of [`RecordKey::ref_name`]. `None` for any
    /// ref that is not a record of this schema.
    pub fn parse_ref(name: &str) -> Option<RecordKey> {
        refs::parse(name)
    }
}

/// How long to wait between tries when the remote refuses a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many retries are allowed.
    pub max: u32,
    /// The ceiling of the first wait; it doubles for each further retry.
    pub base_delay: Duration,
    /// The ceiling no wait exceeds.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max: 12,
            base_delay: Duration::from_millis(200),
            max_delay: Duration::from_secs(20),
        }
    }
}

impl RetryPolicy {
    /// The most a swap waits in all: the sum of every retry's ceiling.
    pub fn total_delay(&self) -> Duration {
        (0..self.max).map(|attempt| self.delay(attempt, 1.0)).sum()
    }

    /// The policy for a release (a give-back): twice the retries, since losing one leaves a
    /// claim behind. The delays are the same.
    pub fn for_release(&self) -> RetryPolicy {
        RetryPolicy {
            max: self.max.saturating_mul(2),
            ..*self
        }
    }

    /// The wait before retry number `attempt` (0 is the first retry), with full jitter: the
    /// ceiling is `base_delay * 2^attempt` capped at `max_delay`, and the result is that
    /// ceiling times `jitter`. `jitter` is supplied by the caller (0.0 to 1.0; anything else is
    /// clamped, and not-a-number counts as 0.0).
    pub fn delay(&self, attempt: u32, jitter: f64) -> Duration {
        let factor = 1u128 << attempt.min(64);
        let ceiling = self
            .base_delay
            .as_nanos()
            .saturating_mul(factor)
            .min(self.max_delay.as_nanos());
        let jitter = if jitter.is_nan() {
            0.0
        } else {
            jitter.clamp(0.0, 1.0)
        };
        const SCALE: u128 = 1_000_000;
        let scaled = ceiling.saturating_mul((jitter * SCALE as f64) as u128) / SCALE;
        let nanos = scaled.min(u64::MAX as u128) as u64;
        Duration::from_nanos(nanos)
    }

    /// Whether `attempts` retries have used up the allowance.
    pub fn exhausted(&self, attempts: u32) -> bool {
        attempts >= self.max
    }
}

/// Where a shown value came from, so a stale one is never presented as live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// Read from the system of record just now.
    Live,
    /// Read from the remote at this time.
    Remote { at: UnixSeconds },
    /// Read from the local cache; `at` is when the cache last fetched, if it ever did.
    Cache { at: Option<UnixSeconds> },
}

impl Provenance {
    /// The words shown next to the value: empty for live, otherwise where it came from and its
    /// age ("remote, 4 s ago", "cache, 4 min ago", "cache, never fetched").
    pub fn label(&self, now: UnixSeconds) -> String {
        match self {
            Provenance::Live => String::new(),
            Provenance::Remote { at } => format!("remote, {} ago", age(*at, now)),
            Provenance::Cache { at: Some(at) } => format!("cache, {} ago", age(*at, now)),
            Provenance::Cache { at: None } => "cache, never fetched".to_string(),
        }
    }
}

/// The words on a row that exists on this machine only, shown under a remote authority.
pub const THIS_MACHINE_ONLY: &str = "this machine only";

/// The one place "this machine only" is worded: `Some` for a row of this machine alone (a
/// machine-scope pool, a `machine_only` inbox item) under a remote authority, `None` otherwise
/// and always under local authority (`remote` false), where nothing is added to a row.
pub fn machine_only_note(machine_only: bool, remote: bool) -> Option<&'static str> {
    (machine_only && remote).then_some(THIS_MACHINE_ONLY)
}

/// The line a run-state view shows about where its values come from, as of `now`; `None` under
/// local authority (`Provenance::Live`), so nothing is added there. `unreachable` is `Some` while
/// the connection to the remote is down, holding when the last fetch succeeded: the line then
/// says the remote is unreachable and the cache is shown.
pub fn source_note(
    provenance: &Provenance,
    unreachable: Option<Option<UnixSeconds>>,
    now: UnixSeconds,
) -> Option<String> {
    if matches!(provenance, Provenance::Live) {
        return None;
    }
    match unreachable {
        Some(Some(last_good)) => Some(format!(
            "remote unreachable, showing cache from {}",
            age_ago(now, last_good)
        )),
        Some(None) => Some("remote unreachable, no fetch succeeded yet".to_string()),
        None => Some(provenance.label(now)),
    }
}

fn age(at: UnixSeconds, now: UnixSeconds) -> String {
    let seconds = now.saturating_sub(at);
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86399 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86400),
    }
}

/// A lock held on the remote. Expiry is judged by the reader, from when the reader first saw
/// the lock commit, never from the holder's clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockRecord {
    /// The engine that holds the lock.
    pub holder: EngineId,
    /// Why the lock is held, in words.
    pub purpose: String,
    /// When the holder says it took the lock; informational only.
    pub taken_at: UnixSeconds,
    /// How many seconds the lock lasts without a renewal.
    pub expiry_seconds: u64,
}

impl LockRecord {
    /// Whether the lock has run out, counting from `first_seen`, the time this reader first saw
    /// the lock commit. A `now` before `first_seen` is not expired.
    pub fn expired(&self, first_seen: UnixSeconds, now: UnixSeconds) -> bool {
        now >= first_seen && now - first_seen >= self.expiry_seconds
    }

    /// Whether the holder should renew: more than half the expiry has passed since `first_seen`.
    pub fn renew_due(&self, first_seen: UnixSeconds, now: UnixSeconds) -> bool {
        now.saturating_sub(first_seen).saturating_mul(2) > self.expiry_seconds
    }

    /// Reads the small TOML form of a lock record.
    pub fn parse(text: &str) -> Result<LockRecord, toml::de::Error> {
        toml::from_str(text)
    }

    /// Writes the small TOML form of a lock record.
    pub fn to_toml_string(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

/// Why a change to the authority was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// Only a person at the keyboard may change the authority.
    NotAPerson,
    /// The handoff number must grow by exactly one.
    HandoffNotNext { old: u64, new: u64 },
    /// The change carries no `Bongos-Handoff` trailer.
    MissingTrailer,
    /// The trailer names a different handoff than the file does.
    TrailerMismatch { trailer: u64, new: u64 },
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RefusalReason::NotAPerson => {
                write!(f, "only a person can change the authority of a project")
            }
            RefusalReason::HandoffNotNext { old, new } => write!(
                f,
                "the handoff must go from {old} to {}, not to {new}",
                old.saturating_add(1)
            ),
            RefusalReason::MissingTrailer => write!(
                f,
                "the change has no {HANDOFF_TRAILER} trailer naming the new handoff"
            ),
            RefusalReason::TrailerMismatch { trailer, new } => write!(
                f,
                "the {HANDOFF_TRAILER} trailer says {trailer} but the project file says {new}"
            ),
        }
    }
}

/// The verdict on a change to the authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorityChange {
    Allowed,
    Refused(RefusalReason),
}

/// Decides whether a change from `old` to `new` may land. An unchanged record is always
/// allowed. A change is allowed only from a person, with the handoff going up by exactly one
/// and the `Bongos-Handoff` trailer (`trailer`) naming that number.
pub fn classify_authority_change(
    old: &AuthorityRecord,
    new: &AuthorityRecord,
    author_kind: AuthorKind,
    trailer: Option<u64>,
) -> AuthorityChange {
    if old == new {
        return AuthorityChange::Allowed;
    }
    if author_kind != AuthorKind::Person {
        return AuthorityChange::Refused(RefusalReason::NotAPerson);
    }
    if old.handoff.checked_add(1) != Some(new.handoff) {
        return AuthorityChange::Refused(RefusalReason::HandoffNotNext {
            old: old.handoff,
            new: new.handoff,
        });
    }
    match trailer {
        None => AuthorityChange::Refused(RefusalReason::MissingTrailer),
        Some(t) if t != new.handoff => AuthorityChange::Refused(RefusalReason::TrailerMismatch {
            trailer: t,
            new: new.handoff,
        }),
        Some(_) => AuthorityChange::Allowed,
    }
}

/// Reads the `Bongos-Handoff: N` trailer from the last paragraph of a commit message.
pub fn parse_handoff_trailer(message: &str) -> Option<u64> {
    let message = message.trim_end();
    let last = message.rsplit("\n\n").next()?;
    last.lines().find_map(|line| {
        let value = line.strip_prefix(HANDOFF_TRAILER)?.strip_prefix(':')?;
        value.trim().parse().ok()
    })
}
