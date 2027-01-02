//! The scope rule for a fix item: which areas and paths its change touches, where they came from,
//! and how a pull ranks items that are placed against items that are not.
//!
//! Everything here is pure. The time a rank is judged at is passed in; nothing reads a clock.

use std::collections::BTreeSet;
use std::fmt;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::queue::Item;

/// The most areas a scope keeps; the rest are dropped and counted.
pub const MAX_AREAS: usize = 64;
/// The most paths a scope keeps; the rest are dropped and counted.
pub const MAX_PATHS: usize = 256;
/// How many minutes an unplaced item waits behind placed ones before it ranks by age alone.
pub const UNPLACED_GRACE_MINUTES: u64 = 60;

/// The task a fix is about, as far as the filer knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskScope {
    pub id: String,
    pub name: String,
    /// The area tags of the task.
    pub areas: Vec<String>,
}

/// The check a fix is about, as far as the filer knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckScope {
    pub name: String,
    /// The paths of the check's inputs.
    pub paths: Vec<String>,
}

/// What the filer knows about where a fix lands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeHint {
    /// Areas the filer named.
    pub given_areas: Vec<String>,
    /// Paths the filer named.
    pub given_paths: Vec<String>,
    /// The subject task, when there is one.
    pub task: Option<TaskScope>,
    /// The failing check, when there is one.
    pub check: Option<CheckScope>,
    /// Why nothing is known, when the filer says so.
    pub unknown: Option<String>,
}

/// Where a scope's lists came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScopeSource {
    /// The filer named the lists.
    Given,
    /// The lists were worked out from a task and a check.
    Derived {
        /// The id of the task the areas came from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        /// The name of the task the areas came from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        areas_from: Option<String>,
        /// The name of the check the paths came from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paths_from: Option<String>,
    },
    /// Nothing was known.
    Unknown { why: String },
}

impl fmt::Display for ScopeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScopeSource::Given => write!(f, "areas given"),
            ScopeSource::Derived {
                areas_from,
                paths_from,
                ..
            } => match (areas_from, paths_from) {
                (Some(task), Some(check)) => write!(
                    f,
                    "areas derived from task {task}; paths from the inputs of check {check}"
                ),
                (Some(task), None) => write!(f, "areas derived from task {task}"),
                (None, Some(check)) => write!(f, "paths from the inputs of check {check}"),
                (None, None) => write!(f, "areas derived"),
            },
            ScopeSource::Unknown { why } => write!(f, "no areas: {why}"),
        }
    }
}

/// The scope of a fix item after the caps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub areas: Vec<String>,
    pub paths: Vec<String>,
    pub source: ScopeSource,
    /// How many areas the cap dropped.
    #[serde(default)]
    pub dropped_areas: usize,
    /// How many paths the cap dropped.
    #[serde(default)]
    pub dropped_paths: usize,
}

impl Scope {
    /// The source text, with the number of entries the caps dropped when any were.
    pub fn note(&self) -> String {
        let mut note = self.source.to_string();
        let mut dropped = Vec::new();
        if self.dropped_areas > 0 {
            dropped.push(format!("{} areas", self.dropped_areas));
        }
        if self.dropped_paths > 0 {
            dropped.push(format!("{} paths", self.dropped_paths));
        }
        if !dropped.is_empty() {
            note.push_str(&format!(" (dropped {} over the cap)", dropped.join(", ")));
        }
        note
    }
}

fn dedupe_in_order(list: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    list.iter()
        .filter(|entry| seen.insert(entry.as_str()))
        .cloned()
        .collect()
}

fn capped(mut list: Vec<String>, max: usize) -> (Vec<String>, usize) {
    let dropped = list.len().saturating_sub(max);
    list.truncate(max);
    (list, dropped)
}

/// Decides the scope of a fix item. Given lists win whole; otherwise the areas come from the
/// task and the paths from the check; otherwise the scope is unknown. The caps apply last.
pub fn scope(hint: &ScopeHint) -> Scope {
    let (areas, paths, source) = if !hint.given_areas.is_empty() || !hint.given_paths.is_empty() {
        (
            hint.given_areas.clone(),
            hint.given_paths.clone(),
            ScopeSource::Given,
        )
    } else {
        let task = hint.task.as_ref().filter(|task| !task.areas.is_empty());
        let check = hint.check.as_ref().filter(|check| !check.paths.is_empty());
        let areas: Vec<String> = task
            .map(|task| {
                task.areas
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<String>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let paths = check
            .map(|check| dedupe_in_order(&check.paths))
            .unwrap_or_default();
        if task.is_some() || check.is_some() {
            let source = ScopeSource::Derived {
                task: task.map(|task| task.id.clone()),
                areas_from: task.map(|task| task.name.clone()),
                paths_from: check.map(|check| check.name.clone()),
            };
            (areas, paths, source)
        } else {
            let why = hint
                .unknown
                .clone()
                .unwrap_or_else(|| "the filer did not know them".to_string());
            (areas, paths, ScopeSource::Unknown { why })
        }
    };
    let (areas, dropped_areas) = capped(areas, MAX_AREAS);
    let (paths, dropped_paths) = capped(paths, MAX_PATHS);
    Scope {
        areas,
        paths,
        source,
        dropped_areas,
        dropped_paths,
    }
}

/// Whether the lists place a change: at least one area or path.
pub fn placed_lists(areas: &[String], paths: &[String]) -> bool {
    !areas.is_empty() || !paths.is_empty()
}

/// Whether the item says where its change lands.
pub fn placed(item: &Item) -> bool {
    placed_lists(&item.areas, &item.paths)
}

/// Whether a trigger filed the item (its pusher is `trigger <name>`).
pub fn trigger_filed(item: &Item) -> bool {
    item.pushed.by.starts_with("trigger ")
}

/// The key a pull sorts items by, smallest first. Tier -1 is a trigger-filed item, first whatever
/// its age; tier 0 is a placed item or an unplaced one pushed at least `grace` minutes before
/// `now`; tier 1 is any other unplaced item. Within a
/// tier items go by push time, then sequence number. A push time that does not parse as RFC 3339
/// counts as not past the grace. `now` is passed in; no clock is read.
pub fn pull_rank(item: &Item, now: DateTime<Utc>, grace: u64) -> (i8, &str, u64) {
    let past_grace = i64::try_from(grace)
        .ok()
        .and_then(Duration::try_minutes)
        .and_then(|grace| {
            let pushed = DateTime::parse_from_rfc3339(&item.pushed.at).ok()?;
            Some(now.signed_duration_since(pushed) >= grace)
        })
        .unwrap_or(false);
    let tier = if trigger_filed(item) {
        -1
    } else if placed(item) || past_grace {
        0
    } else {
        1
    };
    (tier, item.pushed.at.as_str(), item.seq)
}
