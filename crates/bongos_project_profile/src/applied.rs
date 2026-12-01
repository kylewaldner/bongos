//! Stop-first values: what a lane's locations and the project-wide places (drive mounts, the
//! repository location, the active profile) were when they last applied, kept in run state so a
//! running lane is never given a new tree.
//!
//! The rows live in the `kv` namespace [`KV_NAMESPACE`]: `applied/<lane id>` holds an
//! [`AppliedLane`] and `applied/project` an [`AppliedProject`]. Only the writer changes them, in
//! one transaction ([`rewrite`]) that reads every `LaneRecord.state` from the same transaction:
//!
//! - the row of a lane that is `Stopped`, or that has no record, is rewritten from master;
//! - `applied/project` is rewritten only when no lane is `Running`, `Waiting` or `Paused` and
//!   the dispatcher record names no live host.
//!
//! The lane rows and the project row change together or not at all. The rows are not part of a
//! snapshot: the exporter writes only names.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result};
use bongos_lanes::{dispatcher_record, read_state_in};
use bongos_lanes_model::{LaneId, LaneState};
use bongos_project_repo::{StateRead, StateTx};
use gpui::App;
use serde::{Deserialize, Serialize};

use crate::exporter::KV_NAMESPACE;
use crate::lane_values::{MachineTokens, ProfileAt};
use bongos_project_profile_model::tokens::expand;

/// The key prefix of every applied row.
pub const APPLIED_PREFIX: &str = "applied/";
/// The key of the project-wide applied row.
pub const APPLIED_PROJECT_KEY: &str = "applied/project";
/// The named location of `[locations]` that says where the project's repository is expected.
pub const REPOSITORY_LOCATION: &str = "repository";

/// The registration happens with the lane source (see [`crate::lane_source::register`]).
pub fn init(_cx: &mut App) {}

/// The locations a lane uses, as they were when they last applied: by 48's location name
/// (`<dir>`, `tree:<repo>`), each path with its tokens expanded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedLane {
    /// The commit of master the row was written from.
    pub commit: String,
    #[serde(default)]
    pub locations: BTreeMap<String, String>,
}

/// The project-wide stop-first values as they were when they last applied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedProject {
    /// The commit of master the row was written from.
    pub commit: String,
    /// The active profile.
    pub slug: String,
    /// The mount path of each drive, by drive name.
    #[serde(default)]
    pub drives: BTreeMap<String, String>,
    /// Where the profile expects the project's repository, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

/// Every applied row of one project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppliedRows {
    pub lanes: BTreeMap<LaneId, AppliedLane>,
    pub project: Option<AppliedProject>,
}

/// The key of the applied row of `lane`.
pub fn lane_key(lane: &LaneId) -> String {
    format!("{APPLIED_PREFIX}{lane}")
}

/// The applied rows among `entries` (the `kv` entries under [`APPLIED_PREFIX`]). A row that does
/// not read is left out, as if it were missing: it is written again once its lane stops.
fn rows_from(entries: Vec<(String, toml::Value)>) -> AppliedRows {
    let mut rows = AppliedRows::default();
    for (key, value) in entries {
        if key == APPLIED_PROJECT_KEY {
            match value.try_into::<AppliedProject>() {
                Ok(project) => rows.project = Some(project),
                Err(error) => log::warn!("project profile: {key} cannot be read: {error}"),
            }
            continue;
        }
        let Some(lane) = key.strip_prefix(APPLIED_PREFIX).and_then(LaneId::parse) else {
            continue;
        };
        match value.try_into::<AppliedLane>() {
            Ok(row) => {
                rows.lanes.insert(lane, row);
            }
            Err(error) => log::warn!("project profile: {key} cannot be read: {error}"),
        }
    }
    rows
}

/// The applied rows of the project in a read of its state.
pub fn read_rows(read: &StateRead) -> Result<AppliedRows> {
    Ok(rows_from(read.kv(KV_NAMESPACE).scan(APPLIED_PREFIX)?))
}

/// The applied rows as the transaction `tx` sees them.
pub fn read_rows_in(tx: &mut StateTx) -> Result<AppliedRows> {
    Ok(rows_from(tx.kv(KV_NAMESPACE).scan(APPLIED_PREFIX)?))
}

/// The active profile of master, with what its stop-first values are now.
pub struct Master<'a> {
    pub project: &'a str,
    /// The commit `at` was read at.
    pub commit: &'a str,
    pub at: ProfileAt<'a>,
    pub machine: &'a MachineTokens,
}

impl Master<'_> {
    /// The locations master gives `lane`: each dir of its binding by its name, each tree as
    /// `tree:<repo>`. A path whose tokens do not expand is left out (48's location is used).
    /// The profile has no places for a lane's second tree, so `tree:<repo>:base` and
    /// `<dir>-base` are never in a row and keep 48's locations.
    pub fn lane(&self, lane: &LaneId) -> AppliedLane {
        let mut locations = BTreeMap::new();
        if let Some(binding) = self.at.binding(lane) {
            let scope = self.at.scope(self.project, self.machine, Some(lane));
            let named = binding
                .dirs
                .iter()
                .map(|(name, place)| (name.clone(), place))
                .chain(
                    binding
                        .trees
                        .iter()
                        .map(|(repo, place)| (format!("tree:{repo}"), place)),
                );
            for (name, place) in named {
                match expand(&place.path, &scope) {
                    Ok(path) => {
                        locations.insert(name, path);
                    }
                    Err(error) => {
                        log::warn!("project profile: location {name} of {lane} is ignored: {error}")
                    }
                }
            }
        }
        AppliedLane {
            commit: self.commit.to_string(),
            locations,
        }
    }

    /// The project-wide values master gives: the drive mounts and the repository location.
    pub fn project(&self) -> AppliedProject {
        let scope = self.at.scope(self.project, self.machine, None);
        let repository = self
            .at
            .profile
            .locations
            .named
            .get(REPOSITORY_LOCATION)
            .and_then(|place| match expand(&place.path, &scope) {
                Ok(path) => Some(path),
                Err(error) => {
                    log::warn!("project profile: the repository location is ignored: {error}");
                    None
                }
            });
        AppliedProject {
            commit: self.commit.to_string(),
            slug: self.at.slug.to_string(),
            drives: scope.drives.into_iter().collect(),
            repository,
        }
    }

    /// The lanes master names: `1..=count` of every kind with a count, and every binding that
    /// names one lane.
    pub fn lanes(&self) -> BTreeSet<LaneId> {
        let mut lanes = BTreeSet::new();
        for (kind, section) in &self.at.profile.lanes {
            if let Some(count) = self.at.count(kind) {
                lanes.extend((1..=count).map(|index| LaneId::new(kind.clone(), index)));
            }
            lanes.extend(
                section
                    .lane
                    .iter()
                    .filter_map(|binding| LaneId::parse(&binding.pattern))
                    .filter(|lane| &lane.kind == kind && self.at.binding(lane).is_some()),
            );
        }
        lanes
    }
}

/// Rewrites the applied rows in `tx` from `master`, by the stop-first rule, and answers every
/// applied row as the transaction leaves it. With no `master` nothing is written. `host_live`
/// says whether the host a dispatcher record names is alive.
pub fn rewrite(
    tx: &mut StateTx,
    master: Option<&Master>,
    host_live: &dyn Fn(&str) -> bool,
) -> Result<AppliedRows> {
    let mut rows = read_rows_in(tx)?;
    let Some(master) = master else {
        return Ok(rows);
    };
    let lanes = read_state_in(tx).context("reading the lanes' state")?;
    let dispatcher = dispatcher_record(tx)?;

    let mut candidates = master.lanes();
    candidates.extend(lanes.lanes.keys().cloned());
    let mut kv = tx.kv(KV_NAMESPACE);
    for lane in candidates {
        let stopped = lanes
            .lanes
            .get(&lane)
            .is_none_or(|record| record.state == LaneState::Stopped);
        if !stopped {
            continue;
        }
        let row = master.lane(&lane);
        if rows.lanes.get(&lane) != Some(&row) {
            let value = toml::Value::try_from(&row).context("serializing an applied row")?;
            kv.put(&lane_key(&lane), value)?;
            rows.lanes.insert(lane, row);
        }
    }

    let busy = lanes.lanes.values().any(|record| {
        matches!(
            record.state,
            LaneState::Running | LaneState::Waiting | LaneState::Paused
        )
    });
    let live = dispatcher.is_some_and(|record| record.ended.is_none() && host_live(&record.host));
    if !busy && !live {
        let row = master.project();
        if rows.project.as_ref() != Some(&row) {
            let value = toml::Value::try_from(&row).context("serializing an applied row")?;
            kv.put(APPLIED_PROJECT_KEY, value)?;
            rows.project = Some(row);
        }
    }
    Ok(rows)
}

/// The "waiting for stop" lines of a lane whose applied locations differ from master's: one for
/// each location that moves when the lane stops.
pub fn lane_lines(applied: Option<&AppliedLane>, master: &AppliedLane) -> Vec<String> {
    let empty = BTreeMap::new();
    let applied = applied.map_or(&empty, |row| &row.locations);
    let mut lines: Vec<String> = master
        .locations
        .iter()
        .filter(|(name, path)| applied.get(*name) != Some(*path))
        .map(|(name, path)| format!("waiting for stop: {name} moves to {path}"))
        .collect();
    lines.extend(
        applied
            .keys()
            .filter(|name| !master.locations.contains_key(*name))
            .map(|name| format!("waiting for stop: {name} moves to the lane table's location")),
    );
    lines
}

/// The "waiting for stop" lines of the project-wide values that move once no lane runs.
pub fn project_lines(applied: Option<&AppliedProject>, master: &AppliedProject) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(applied) = applied
        && applied.slug != master.slug
    {
        lines.push(format!(
            "waiting for stop: the active profile moves to {}",
            master.slug
        ));
    }
    let empty = BTreeMap::new();
    let drives = applied.map_or(&empty, |row| &row.drives);
    for (name, mount) in &master.drives {
        if drives.get(name) != Some(mount) {
            lines.push(format!("waiting for stop: drive {name} moves to {mount}"));
        }
    }
    if let Some(path) = &master.repository
        && applied.and_then(|row| row.repository.as_ref()) != Some(path)
    {
        lines.push(format!(
            "waiting for stop: the repository location moves to {path}"
        ));
    }
    lines
}
