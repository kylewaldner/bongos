//! Self-healing retries: the record an item keeps of the ends its environment caused and of the
//! retry rounds of an exhausted item, release versions and their order, the delay between
//! scheduled rounds, and the words `queue list` and the queue view show for the record.
//! Pure functions; the caller passes the zone and the number of rounds, so nothing here reads a
//! clock or a setting.

use std::cmp::Ordering;
use std::fmt;

use chrono::TimeZone;
use serde::{Deserialize, Serialize};

use crate::queue::{Healing, ItemState};

/// The words in an environment end's `why` that say its job lost its runner. The match ignores
/// case and reads `_` and `-` as spaces, so `lost_runner` and `Lost runner: ...` both count.
pub const LOST_RUNNER: &str = "lost runner";

/// How many characters of a tree or commit id the text shows.
const SHORT_ID: usize = 7;

/// An attempt of the item's job that ended because of its environment (the runner, the host),
/// not because of the change: it does not count as a failure of the fix.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnvironmentEnd {
    pub attempt: u32,
    pub run: String,
    pub why: String,
    pub at: String,
}

impl EnvironmentEnd {
    /// Whether its `why` says the job lost its runner (see [`LOST_RUNNER`]), in those words or in
    /// the words [`crate::attempt::classify`] gives a lost runner.
    pub fn lost_runner(&self) -> bool {
        let why = self.why.to_lowercase().replace(['_', '-'], " ");
        [LOST_RUNNER, "lost its runner", "runner was lost"]
            .iter()
            .any(|words| why.contains(words))
    }
}

/// What a diagnosis blamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The engine: a new release may cure it.
    #[default]
    Engine,
    /// The project's definitions: a change to them may cure it.
    Definitions,
}

/// Why an item exhausted its attempts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExhaustReason {
    /// The fix itself failed every attempt.
    #[default]
    Fix,
    /// Its environment ended the attempts.
    Environment,
    /// A diagnosis blamed `target`; `filed` names what it filed, when it filed something.
    Diagnosis {
        target: Target,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filed: Option<String>,
    },
}

impl ExhaustReason {
    fn word(&self) -> &'static str {
        match self {
            ExhaustReason::Fix => "fix",
            ExhaustReason::Environment => "environment",
            ExhaustReason::Diagnosis { .. } => "diagnosis",
        }
    }
}

/// What an item ran under: the engine release and the definitions' commit and tree.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Under {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

impl Under {
    /// The short id of its definitions: the first characters of the tree, else of the commit.
    pub fn definitions(&self) -> Option<String> {
        self.tree
            .as_deref()
            .or(self.commit.as_deref())
            .filter(|id| !id.is_empty())
            .map(short_id)
    }
}

/// What started the latest retry round, and when. One enum of struct variants, each with its
/// own `at`, so a record cannot hold a cause without its time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retried {
    /// A new engine release.
    Release { release: String, at: String },
    /// A change to the definitions, by its tree (or commit) id.
    Definitions { tree: String, at: String },
    /// The schedule, in round `round`.
    Schedule { round: u32, at: String },
}

impl Retried {
    /// When the round started.
    pub fn at(&self) -> &str {
        match self {
            Retried::Release { at, .. }
            | Retried::Definitions { at, .. }
            | Retried::Schedule { at, .. } => at,
        }
    }
}

/// The retry state of an item that exhausted its attempts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Retry {
    pub reason: ExhaustReason,
    /// What it exhausted under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub under: Option<Under>,
    /// Scheduled rounds run so far.
    pub rounds: u32,
    /// Rounds started by a new release or definitions change so far.
    pub change_rounds: u32,
    /// Unix seconds of the next scheduled round.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retried: Option<Retried>,
    /// The release the current round must run on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round_release: Option<String>,
    /// What earlier rounds ran under.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tried: Vec<Under>,
    /// No scheduled round and no change round is left.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub spent: bool,
}

pub(crate) fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// The minutes before scheduled round `n` (from 0): `first * factor^n`, saturating at
/// `u64::MAX` instead of overflowing. A `factor` of 0 gives `first` for round 0 and 0 after.
pub fn delay(first: u64, factor: u64, n: u32) -> u64 {
    first.saturating_mul(factor.saturating_pow(n))
}

/// One dot-separated identifier of a pre-release. Numeric ones order below alphanumeric ones.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Prerelease {
    Numeric(u64),
    Alpha(String),
}

/// An engine release version: `major.minor.patch` with an optional `-pre-release`, ordered by
/// semantic versioning precedence. A leading `v` is allowed and build metadata (`+...`) is
/// dropped, so `v1.2.3+linux` equals `1.2.3`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReleaseVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<Prerelease>,
}

fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let leading_zero = text.len() > 1 && text.starts_with('0');
    if digits && !leading_zero {
        text.parse().ok()
    } else {
        None
    }
}

impl ReleaseVersion {
    /// The version `text` names, or `None` when it is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = match text.split_once('+') {
            Some((version, build)) if !build.is_empty() => version,
            Some(_) => return None,
            None => text,
        };
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => pre
                .split('.')
                .map(|id| {
                    if id.is_empty()
                        || !id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    {
                        None
                    } else if id.bytes().all(|byte| byte.is_ascii_digit()) {
                        number(id).map(Prerelease::Numeric)
                    } else {
                        Some(Prerelease::Alpha(id.to_string()))
                    }
                })
                .collect::<Option<Vec<_>>>()?,
        };
        Some(ReleaseVersion {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// Whether it is a pre-release (`1.2.3-rc.1`).
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl Ord for ReleaseVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for ReleaseVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (index, id) in self.pre.iter().enumerate() {
            f.write_str(if index == 0 { "-" } else { "." })?;
            match id {
                Prerelease::Numeric(value) => write!(f, "{value}")?,
                Prerelease::Alpha(text) => f.write_str(text)?,
            }
        }
        Ok(())
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(SHORT_ID).collect()
}

/// The time of `unix` seconds in `zone`, as `2027-01-01 14:20 UTC` (the zone's abbreviation).
fn moment<Tz: TimeZone>(zone: &Tz, unix: u64) -> String
where
    Tz::Offset: fmt::Display,
{
    i64::try_from(unix)
        .ok()
        .and_then(|seconds| zone.timestamp_opt(seconds, 0).single())
        .map(|time| time.format("%Y-%m-%d %H:%M %Z").to_string())
        .unwrap_or_else(|| format!("unix {unix}"))
}

/// The words for an item's retry state (see [`crate::Item::retry_text`]): the latest attempt that
/// lost its runner, then, for an exhausted item, why and under what it exhausted and what it waits
/// for; for any other item, what started its latest round and, while open, the release that round
/// must run on. `None` when the record says none of these. `retry_rounds` is the number of
/// scheduled rounds the settings allow.
pub fn text<Tz: TimeZone>(
    healing: &Healing,
    state: ItemState,
    zone: &Tz,
    retry_rounds: u32,
) -> Option<String>
where
    Tz::Offset: fmt::Display,
{
    let mut parts: Vec<String> = Vec::new();
    if let Some(end) = healing
        .environment
        .iter()
        .rev()
        .find(|end| end.lost_runner())
    {
        parts.push(format!("attempt {} lost its runner", end.attempt));
    }
    if let Some(retry) = &healing.retry {
        if state == ItemState::Exhausted {
            parts.push(format!("exhausted ({})", retry.reason.word()));
            if let Some(under) = &retry.under {
                let mut what: Vec<String> = Vec::new();
                if let Some(release) = under.release.as_deref().filter(|text| !text.is_empty()) {
                    what.push(format!("release {release}"));
                }
                if let Some(definitions) = under.definitions() {
                    what.push(format!("definitions {definitions}"));
                }
                if !what.is_empty() {
                    parts.push(format!("exhausted under {}", what.join(", ")));
                }
            }
            if retry.spent {
                parts.push("retries spent, waits for a person".to_string());
            } else if let Some(next_at) = retry.next_at {
                parts.push(format!(
                    "next retry at {}, round {} of {retry_rounds}, or at the next release or \
                     definitions change",
                    moment(zone, next_at),
                    retry.rounds.saturating_add(1),
                ));
            } else {
                parts.push("waits for a new release or definitions".to_string());
            }
        } else {
            match &retry.retried {
                Some(Retried::Release { release, .. }) => {
                    parts.push(format!("retried after release {release}"));
                }
                Some(Retried::Definitions { tree, .. }) => {
                    parts.push(format!("retried after definitions {}", short_id(tree)));
                }
                Some(Retried::Schedule { .. }) | None => {}
            }
            if matches!(state, ItemState::Open | ItemState::Claimed)
                && let Some(release) = &retry.round_release
            {
                parts.push(format!("runs on release {release} or newer"));
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}
