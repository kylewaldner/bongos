//! The contracts of self-healing: the facts of a stop, how a stop is told from another, which
//! stops only a person can answer, how a stop ended, and where a stop is filed.
//!
//! Everything here is pure. Failure reasons and stop items are matched by their words; the
//! reason in [`StopFacts`] may be written as the wire word (`missing_secret`, `job-time-limit`)
//! or as the label a person reads (`missing secret`, `job time limit reached`): both compare
//! equal once case is dropped and `_`, `-` and runs of spaces are read as one space.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The stop-list item for a secret or a purchase.
const ITEM_SECRET: &str = "secret";
/// The stop-list item for a question with neither a recommended option nor any option.
const ITEM_QUESTION_WITH_NO_DEFAULT: &str = "question-with-no-default";

/// Reasons (normalized) that only a person can answer.
const SECRET_REASONS: &[&str] = &["missing secret"];
const PROTECTED_REASONS: &[&str] = &["protected path", "protected path touched"];
const GATE_REASONS: &[&str] = &["gate cancelled", "gate wait"];
/// Reasons (normalized) of ends that heal by themselves; never filed as a stop.
const AUTOMATIC_REASONS: &[&str] = &[
    "runner lost",
    "job time limit",
    "job time limit reached",
    "cancelled",
    "usage limit",
    "usage limit reached",
    "stalled",
    "stall",
    "overrun",
    "lost swap",
    "swap lost",
];

fn normalize(word: &str) -> String {
    word.to_lowercase()
        .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where a stop came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSource {
    /// The run halted.
    Halt,
    /// A step was deferred; `stop_item` is the stop-list item it met, if any.
    Deferred { stop_item: Option<String> },
    /// A watcher saw the stop; the text says what it saw.
    Watcher(String),
    /// The health check found the stop.
    Health(HealthStop),
}

/// What the health check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStop {
    NoRun,
    UnknownRun,
    LaneRefGone,
    LaneRefOther,
    AttemptsReached,
}

/// What is known of a stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopFacts {
    pub run: Option<String>,
    pub workflow: Option<String>,
    pub task: Option<String>,
    /// The failure reason, as a word (see the module text).
    pub reason: String,
    /// The failure class, as a word.
    pub class: String,
    pub source: StopSource,
    /// `hosted/evidence-<run id>`, once evidence was gathered.
    pub evidence: Option<String>,
}

impl StopFacts {
    /// The first 16 hex digits of the SHA-256 of `workflow \0 task \0 reason \0 class` (a
    /// missing part is empty). The same four facts always give the same signature; the run,
    /// the evidence and the source do not count.
    pub fn signature(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.workflow.as_deref().unwrap_or("").as_bytes());
        hasher.update([0u8]);
        hasher.update(self.task.as_deref().unwrap_or("").as_bytes());
        hasher.update([0u8]);
        hasher.update(self.reason.as_bytes());
        hasher.update([0u8]);
        hasher.update(self.class.as_bytes());
        hasher
            .finalize()
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Why only a person can act on this stop, or `None` for a plain task failure.
    pub fn person_must_act(&self) -> Option<&'static str> {
        let stop_item = match &self.source {
            StopSource::Deferred { stop_item } => stop_item.as_deref(),
            _ => None,
        };
        let reason = normalize(&self.reason);
        let is = |words: &[&str]| words.contains(&reason.as_str());
        if is(SECRET_REASONS) || stop_item == Some(ITEM_SECRET) {
            Some("a secret or a purchase")
        } else if is(PROTECTED_REASONS) {
            Some("the protected section or a hosted declaration")
        } else if stop_item == Some(ITEM_QUESTION_WITH_NO_DEFAULT) || is(GATE_REASONS) {
            Some("an approval, a gate or a question with no default")
        } else {
            None
        }
    }

    /// Whether `reason` is an end that heals by itself (a lost runner, the job time limit, a
    /// cancel, a usage limit, a stall, an overrun, a lost swap). Such ends are never stops;
    /// callers check this first.
    pub fn is_automatic(reason: &str) -> bool {
        is_automatic(reason)
    }
}

/// See [`StopFacts::is_automatic`].
pub fn is_automatic(reason: &str) -> bool {
    AUTOMATIC_REASONS.contains(&normalize(reason).as_str())
}

/// How a stop ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ending {
    /// The task was run again as attempt `attempt`.
    Retried { attempt: u32 },
    /// A heal is working on it.
    Healing,
    /// A fix was queued as `item` (`queue#seq`).
    FixQueued { item: String },
}

impl std::fmt::Display for Ending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ending::Retried { .. } => f.write_str("retried"),
            Ending::Healing => f.write_str("healing"),
            Ending::FixQueued { item } => write!(f, "fix queued: {item}"),
        }
    }
}

/// What filing a stop gave back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    /// The id of the stop.
    pub id: String,
    /// The queue item it was filed as (`queue#seq`).
    pub item: String,
    /// Whether this call made the item (false when the stop was already filed).
    pub new: bool,
    /// Whether a person must act.
    pub person: bool,
    /// How many stops this item holds now.
    pub stops: u32,
}

/// Where stops are filed.
pub trait StopSink {
    fn file(&mut self, stop: &StopFacts) -> Result<Filed, String>;
}
