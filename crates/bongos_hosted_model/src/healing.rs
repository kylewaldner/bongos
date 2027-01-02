//! The contracts of self-healing: the facts of a stop, how a stop is told from another, which
//! stops only a person can answer, how a stop ended, where a stop is filed, and the bound on the
//! heals of a stop kept with its fix-queue item.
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
const SECRET_REASONS: &[&str] = &["missing secret", "forge access refused"];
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
    "landing contended",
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
    /// A trigger fired the stop; the text names the trigger.
    Trigger { trigger: String },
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
    /// More that is known of the stop; hashed only through its `subject`.
    #[serde(default, skip_serializing_if = "StopExtra::is_empty")]
    pub extra: StopExtra,
}

/// What else is known of a stop. Old stored facts have none of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopExtra {
    /// What the stop is about, in place of the workflow and task, for the signature (for
    /// example `hosted-run:<id>`).
    #[serde(default)]
    pub subject: Option<String>,
    /// The name of the run.
    #[serde(default)]
    pub run_name: Option<String>,
    /// The failing test lines (see [`cap_tests`]).
    #[serde(default)]
    pub tests: Vec<String>,
    /// How many failing test lines were left out of `tests`.
    #[serde(default)]
    pub tests_more: u32,
    /// The task branch the run left behind, when it left one; never part of the signature.
    #[serde(default)]
    pub branch: Option<bongos_pools_model::queue::TaskBranch>,
    /// The output of the failing checks node, scrubbed; never part of the signature.
    #[serde(default)]
    pub failing_output: Option<String>,
}

impl StopExtra {
    /// Whether nothing is set.
    pub fn is_empty(&self) -> bool {
        *self == StopExtra::default()
    }
}

/// The reason of a run that hit the job time limit.
pub const TIME_LIMIT_REASON: &str = "job time limit reached";
/// The failure class of a run that hit the job time limit.
pub const TIME_LIMIT_CLASS: &str = "job_time_limit";
/// The most failing test lines an item keeps.
pub const ITEM_TESTS_CAP: usize = 50;
/// The most characters of one failing test line an item keeps (before the `...`).
pub const TEST_LINE_CHARS: usize = 200;

/// Whether `reason` is the job time limit (`job time limit`, `job time limit reached`, in any
/// case, with any spacing).
pub fn is_time_limit(reason: &str) -> bool {
    matches!(
        normalize(reason).as_str(),
        "job time limit" | "job time limit reached"
    )
}

/// The first [`ITEM_TESTS_CAP`] lines, in order, each cut at [`TEST_LINE_CHARS`] characters with
/// `...` after the cut, and how many lines were left out.
pub fn cap_tests<S: AsRef<str>>(lines: impl IntoIterator<Item = S>) -> (Vec<String>, u32) {
    let mut kept = Vec::new();
    let mut more = 0u32;
    for line in lines {
        if kept.len() < ITEM_TESTS_CAP {
            let line = line.as_ref();
            let mut chars = line.chars();
            let head: String = chars.by_ref().take(TEST_LINE_CHARS).collect();
            kept.push(if chars.next().is_some() {
                format!("{head}...")
            } else {
                head
            });
        } else {
            more = more.saturating_add(1);
        }
    }
    (kept, more)
}

impl StopFacts {
    /// The stop of a run that hit the job time limit, the same whichever source saw it: the
    /// signature is that of the run (`hosted-run:<id>` when `hosted`, else `run:<id>`) alone.
    pub fn time_limit(
        run_id: &str,
        hosted: bool,
        run_name: Option<&str>,
        task: Option<&str>,
        source: StopSource,
    ) -> StopFacts {
        let subject = if hosted {
            format!("hosted-run:{run_id}")
        } else {
            format!("run:{run_id}")
        };
        StopFacts {
            run: Some(run_id.to_string()),
            workflow: None,
            task: task.map(str::to_string),
            reason: TIME_LIMIT_REASON.to_string(),
            class: TIME_LIMIT_CLASS.to_string(),
            source,
            evidence: None,
            extra: StopExtra {
                subject: Some(subject),
                run_name: run_name.map(str::to_string),
                ..StopExtra::default()
            },
        }
    }

    /// The first 16 hex digits of the SHA-256 of `workflow \0 task \0 reason \0 class` (a
    /// missing part is empty), then `\0 subject` when the stop has a subject, in which case the
    /// workflow and task are left out. The same facts always give the same signature; the run,
    /// the evidence and the source do not count.
    pub fn signature(&self) -> String {
        let mut hasher = Sha256::new();
        let subject = self.extra.subject.as_deref();
        // With a subject the workflow and task are left out of the hash.
        let (workflow, task) = match subject {
            Some(_) => ("", ""),
            None => (
                self.workflow.as_deref().unwrap_or(""),
                self.task.as_deref().unwrap_or(""),
            ),
        };
        hasher.update(workflow.as_bytes());
        hasher.update([0u8]);
        hasher.update(task.as_bytes());
        hasher.update([0u8]);
        hasher.update(self.reason.as_bytes());
        hasher.update([0u8]);
        hasher.update(self.class.as_bytes());
        if let Some(subject) = subject {
            hasher.update([0u8]);
            hasher.update(subject.as_bytes());
        }
        hasher
            .finalize()
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Why only a person can act on this stop, or `None` for a plain task failure.
    ///
    /// `unattended_approvals` is the hosted setting `approvals.unattended`. While it is on, every
    /// gate closes by policy, so a question with no default (stop item
    /// `question-with-no-default`) no longer needs a person and answers `None`. The only gate
    /// waits still open are explicit `ask` rules or unreadable rules, which fail closed, so gate
    /// waits stay person-only, as do secrets, purchases, the protected section and hosted
    /// declarations. With it off every answer is the same as before. A third fix round
    /// (`fix-rounds`) is never person-only, on or off.
    pub fn person_must_act(&self, unattended_approvals: bool) -> Option<&'static str> {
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
        } else if (!unattended_approvals && stop_item == Some(ITEM_QUESTION_WITH_NO_DEFAULT))
            || is(GATE_REASONS)
        {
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

/// One item a halt or alert trigger pushed for a stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopFired {
    /// The trigger's name.
    pub trigger: String,
    /// The item pushed (`queue#seq`).
    pub item: String,
    /// Whether the push folded into the live item of the same signature.
    pub folded: bool,
}

/// Fires the project's own halt and alert triggers for a stop. Callers check
/// [`StopFacts::is_automatic`] first (an automatic end is never a stop), and fire it whether or
/// not self-healing is on.
pub trait StopTriggers {
    /// Fires every halt or alert trigger that matches `stop`; what each pushed. Blocks until the
    /// pushes are written, so it is never called on the UI thread.
    fn fire(&mut self, stop: &StopFacts) -> Result<Vec<StopFired>, String>;
}

/// The stop triggers of a project that declares none (or while the queues are not ready): fires
/// nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStopTriggers;

impl StopTriggers for NoStopTriggers {
    fn fire(&mut self, _stop: &StopFacts) -> Result<Vec<StopFired>, String> {
        Ok(Vec::new())
    }
}

/// What beginning a heal of a stop answered. `item` is the fix-queue item (`queue#seq`) the
/// stop is filed as, and `heals` the heals counted on it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HealBegin {
    /// The heal is counted (`heals` includes it) and the item is claimed for a heal on `engine`
    /// under the claim's own `run` id: the heal may start, and its end settles or releases the
    /// item through that engine, only while the item still holds that claim.
    Allowed {
        item: String,
        heals: u32,
        engine: String,
        run: String,
    },
    /// The item's heals are spent: no heal starts, and the fix workflow takes the item.
    Spent { item: String, heals: u32 },
    /// Another heal or the fix workflow holds the item (or it ended, or waits on a person):
    /// nothing was counted, and no heal starts here.
    Held { item: String, heals: u32 },
}

impl HealBegin {
    /// The item the stop is filed as.
    pub fn item(&self) -> &str {
        match self {
            HealBegin::Allowed { item, .. }
            | HealBegin::Spent { item, .. }
            | HealBegin::Held { item, .. } => item,
        }
    }
}

/// A claim a heal holds on a fix-queue item: the item (`queue#seq`), the engine the heal claimed
/// it for, and the claim's run id (`heal-<id>`, new for each begin), which tells this claim from
/// a later one of the same engine on the same item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HealClaim {
    pub item: String,
    pub engine: String,
    pub run: String,
}

/// The bound on the heals of one stop, kept with its fix-queue item so every engine counts the
/// same heals.
///
/// [`HealBudget::begin_heal`] files the stop the way a [`StopSink`] does and, in the same write,
/// counts the heal on the item and claims the item for this engine: [`HealBegin::Allowed`] while
/// the count stays within `max_heals`, [`HealBegin::Spent`] once it would pass it. Because the
/// count and the claim are one write, two engines never both get the last heal, and a heal that
/// crashes after it began has cost one heal and never adds one. An `Err` filed nothing.
///
/// A heal that began ends with [`HealBudget::end_heal`], given the claim as it began (its item
/// names its queue, and the engine is the one [`HealBegin::Allowed`] named, whatever the settings
/// say now): done when it healed, otherwise open again, unclaimed, for the fix workflow. An item
/// that no longer holds that claim (no heal on that engine claims it under the claim's run id) is
/// left as it is.
///
/// [`HealBudget::heal_claims`] lists the claims heals on this engine hold now in the queue the
/// settings name, so a restart can release those no heal it knows of holds (a crash between the
/// begin and the heal's own record).
pub trait HealBudget {
    fn begin_heal(&mut self, stop: &StopFacts) -> Result<HealBegin, String>;
    fn end_heal(&mut self, claim: &HealClaim, healed: bool) -> Result<(), String>;
    fn heal_claims(&mut self) -> Result<Vec<HealClaim>, String>;
}
