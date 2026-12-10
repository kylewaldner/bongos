//! The waiting list of a project: one row for everything that waits on a person, on the
//! environment or on other work, rebuilt from run state and the project's other rows.
//!
//! The rows live under `waiting/<owner>/<key>` in the `kv` namespace `unattended`. The owner is
//! a run id, or `trigger:<name>`, `lane:<id>`, `dispatcher`, `change:<id>` or `decisions` for an
//! item no run owns. An item is one row, listed once; a row that also needs a person lists
//! "Waiting on you" among its groups (a prerequisite that cannot arrive is in "Waiting on work"
//! and "Waiting on you"). The age of a wait is not stored: [`WaitingRow::age_minutes`] reads it
//! from `since`, so a row changes only when what it says changes.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use bongos_workflow_model::record::{Attention, RunState, WaitAction, WaitKey};

use crate::prereq::PrereqWaitInfo;

/// The key prefix of a waiting row.
pub const WAITING_PREFIX: &str = "waiting/";
/// The group of what only a person can move.
pub const GROUP_YOU: &str = "Waiting on you";
/// The group of what the machine's state will fix.
pub const GROUP_ENVIRONMENT: &str = "Waiting on environment";
/// The group of what another task's output will fix.
pub const GROUP_WORK: &str = "Waiting on work";

/// What a waiting row is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    /// A run's question, stop, held check or other attention that needs a person.
    Attention,
    /// A run its judge halted.
    JudgeHalt,
    /// A run's environment wait.
    Environment,
    /// A step parked on a prerequisite.
    Prerequisite,
    /// A trigger that did not fire.
    Trigger,
    /// A lane waiting on its environment.
    Lane,
    /// Lanes that did not start.
    Dispatcher,
    /// A change of a run waiting for a person to approve it.
    Change,
    /// Decisions nobody reviewed yet.
    Decisions,
}

/// One item on the waiting list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingRow {
    /// A run id, or the owner of an item no run owns (see the module documentation).
    pub run: String,
    /// The node key the wait is at, or what tells the item from the owner's others.
    pub key: String,
    pub kind: WaitingKind,
    /// The groups it is listed in: one, or two when it also needs a person.
    pub groups: Vec<String>,
    /// What a person reads.
    pub text: String,
    /// When the wait started (RFC 3339); empty when not known.
    #[serde(default)]
    pub since: String,
    /// When it is checked next (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    /// A prerequisite's target, as a person reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The point of the target the step waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<String>,
    /// What the step needs of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// How its arrival stands: "will wait", "needs you: ..." or "cannot arrive: ...".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrival: Option<String>,
    /// With the wait graph on, the chain of waits the target is in, as one sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    /// How many items it stands for (the pending decisions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

/// The key of the waiting row of `owner` at `key`.
pub fn waiting_key(owner: &str, key: &str) -> String {
    format!("{WAITING_PREFIX}{owner}/{key}")
}

/// The wait key as a row key names it: the node key, or `run` for a wait of the whole run.
fn key_text(key: &WaitKey) -> String {
    key.as_ref()
        .map_or_else(|| "run".to_string(), ToString::to_string)
}

impl WaitingRow {
    fn new(owner: &str, key: &str, kind: WaitingKind, group: &str, text: String) -> Self {
        Self {
            run: owner.to_string(),
            key: key.to_string(),
            kind,
            groups: vec![group.to_string()],
            text,
            since: String::new(),
            next_check: None,
            target: None,
            point: None,
            needs: None,
            arrival: None,
            chain: None,
            count: None,
        }
    }

    /// An item of `owner` that only a person can move.
    pub fn for_you(owner: &str, key: &str, kind: WaitingKind, text: String, since: &str) -> Self {
        Self {
            since: since.to_string(),
            ..Self::new(owner, key, kind, GROUP_YOU, text)
        }
    }

    /// An environment wait of `owner`, handed to a person when `asked`.
    pub fn environment(
        owner: &str,
        key: &str,
        kind: WaitingKind,
        text: String,
        since: &str,
        next_check: Option<String>,
        asked: bool,
    ) -> Self {
        let mut row = Self::new(owner, key, kind, GROUP_ENVIRONMENT, text);
        row.since = since.to_string();
        row.next_check = next_check;
        if asked {
            row.groups.push(GROUP_YOU.to_string());
        }
        row
    }

    pub fn key(&self) -> String {
        waiting_key(&self.run, &self.key)
    }

    /// The row's value in the store.
    pub fn to_value(&self) -> anyhow::Result<toml::Value> {
        toml::Value::try_from(self)
            .map_err(|error| anyhow::anyhow!("serializing the waiting row {}: {error}", self.key()))
    }

    /// Whether the row is listed in `group`.
    pub fn in_group(&self, group: &str) -> bool {
        self.groups.iter().any(|name| name == group)
    }

    /// Whether a person has to act on it.
    pub fn needs_you(&self) -> bool {
        self.in_group(GROUP_YOU)
    }

    /// How long the wait has lasted at `now`, in minutes; none when `since` is not known.
    pub fn age_minutes(&self, now: DateTime<Utc>) -> Option<i64> {
        let since = DateTime::parse_from_rfc3339(&self.since).ok()?;
        Some((now - since.with_timezone(&Utc)).num_minutes().max(0))
    }
}

/// The rows of one run: each environment wait, each prerequisite wait with how it stands, and,
/// when the run's attention needs a person that no row of those carries, one row for it (the
/// judge's halt, a question, a stop, a held check).
///
/// `prereqs` are the run's open prerequisite waits as the writer classified them; `attention`
/// is the run's attention with them taken into account.
pub fn run_rows(
    run: &str,
    state: &RunState,
    prereqs: &[PrereqWaitInfo],
    attention: Option<&Attention>,
) -> Vec<WaitingRow> {
    let mut rows = Vec::new();
    let mut carried = false;
    for (key, wait) in &state.env_waits {
        let asked = wait.action == WaitAction::Ask;
        carried |= asked;
        rows.push(WaitingRow::environment(
            run,
            &key_text(key),
            WaitingKind::Environment,
            wait.text(key.as_ref()),
            &wait.since,
            wait.next_check.clone(),
            asked,
        ));
    }
    for info in prereqs {
        let Some(wait) = state.prereq_waits.get(&info.key) else {
            continue;
        };
        let mut row = WaitingRow::new(
            run,
            &info.key.to_string(),
            WaitingKind::Prerequisite,
            GROUP_WORK,
            info.arrival.attention(wait).text().to_string(),
        );
        row.since = info.since.clone();
        row.target = Some(if info.goal.is_empty() {
            info.target.clone()
        } else {
            info.goal.clone()
        });
        row.point = Some(info.point.label().to_string());
        row.needs = Some(info.needs.clone());
        row.arrival = Some(match &info.arrival {
            crate::prereq::Arrival::WillWait => "will wait".to_string(),
            crate::prereq::Arrival::NeedsYou(why) => format!("needs you: {why}"),
            crate::prereq::Arrival::CannotArrive(_) => {
                format!("cannot arrive: {}", info.arrival.attention(wait).text())
            }
        });
        if info.arrival.needs_a_person() {
            row.groups.push(GROUP_YOU.to_string());
            carried = true;
        }
        rows.push(row);
    }
    if let Some(Attention::WaitingOnYou(text)) = attention
        && !carried
    {
        let (key, kind) = if state.judge_halt().is_some() {
            ("judge-halt", WaitingKind::JudgeHalt)
        } else {
            ("attention", WaitingKind::Attention)
        };
        rows.push(WaitingRow::for_you(run, key, kind, text.clone(), ""));
    }
    rows
}

/// The keys of `rows`.
pub fn keys(rows: &[WaitingRow]) -> BTreeSet<String> {
    rows.iter().map(WaitingRow::key).collect()
}

/// The waiting list as text, grouped, one line per item; an item in two groups is listed in
/// each. `now` gives the ages.
pub fn render(rows: &[WaitingRow], now: DateTime<Utc>) -> String {
    let mut out = String::new();
    for group in [GROUP_YOU, GROUP_ENVIRONMENT, GROUP_WORK] {
        let mut members = rows.iter().filter(|row| row.in_group(group)).peekable();
        if members.peek().is_none() {
            continue;
        }
        out.push_str(group);
        out.push('\n');
        for row in members {
            out.push_str("  ");
            out.push_str(&row.text);
            if let Some(age) = row.age_minutes(now) {
                out.push_str(&format!(" (waiting {age} min)"));
            }
            if let Some(next) = &row.next_check {
                out.push_str(&format!(" (next check {next})"));
            }
            out.push('\n');
        }
    }
    if out.is_empty() {
        out.push_str("nothing waits\n");
    }
    out
}
