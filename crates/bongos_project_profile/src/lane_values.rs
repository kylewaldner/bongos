//! The values a profile gives one lane, read from one parsed profile: the count of a kind, the
//! environment edits of a lane and the disk floor of a lane location. Pure: which commit the
//! profile was read at is the caller's business (see [`crate::lane_source`]).
//!
//! A stale entry, one naming a lane kind the lane table of the same commit no longer declares,
//! is ignored here: it gives no count, and no kind, binding or lane values.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::format::{LaneBinding, Location, Variable};
use bongos_project_profile_model::tokens::{TokenError, TokenScope, expand};

use crate::engine_only::EngineOnlySecrets;

/// Bytes in one `_gb`: profile sizes are gigabytes of 10^9 bytes.
pub const GB: u64 = 1_000_000_000;

/// What the tokens `{home}` and `{host}` stand for on this machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineTokens {
    pub home: String,
    pub host: String,
}

/// One profile as read at one commit, with the lane kinds the lane table of that same commit
/// declares (`None` when the table does not parse: nothing is then taken as stale).
#[derive(Clone, Copy)]
pub struct ProfileAt<'a> {
    pub profile: &'a Profile,
    pub slug: &'a str,
    pub kinds: Option<&'a BTreeSet<String>>,
}

impl ProfileAt<'_> {
    /// Whether `kind` is declared, so the profile's entries for it count.
    fn declared(&self, kind: &str) -> bool {
        self.kinds.is_none_or(|kinds| kinds.contains(kind))
    }

    /// The count of `kind`'s lanes; `None` when the profile sets none or the kind is stale.
    pub fn count(&self, kind: &str) -> Option<u32> {
        if !self.declared(kind) {
            return None;
        }
        self.profile.lanes.get(kind)?.count
    }

    /// The binding of `lane`: the entry of its kind whose `match` is the lane's name, else the
    /// first whose pattern matches it.
    pub fn binding(&self, lane: &LaneId) -> Option<&LaneBinding> {
        if !self.declared(&lane.kind) {
            return None;
        }
        let bindings = &self.profile.lanes.get(&lane.kind)?.lane;
        let name = lane.to_string();
        bindings
            .iter()
            .find(|binding| binding.pattern == name)
            .or_else(|| {
                bindings
                    .iter()
                    .find(|binding| pattern_matches(&binding.pattern, lane))
            })
    }

    /// The environment edits of `lane` in project `project`: the variables of scope `all`, then
    /// `kind:<kind>`, then the lane's binding `env`, then `lane:<pattern>`, then `lane:<name>`;
    /// a later one replaces an earlier one of the same name. Every token is expanded.
    ///
    /// A variable backed by a secret sets no value here (and hides a value an earlier scope
    /// gave the same name); see [`Self::env_with`].
    pub fn env(&self, project: &str, lane: &LaneId, machine: &MachineTokens) -> Vec<EnvEdit> {
        self.env_with(project, lane, machine, &|_| None)
    }

    /// [`Self::env`] with a variable backed by a secret set from `secrets` (by secret name);
    /// one `secrets` does not answer sets no value.
    pub fn env_with(
        &self,
        project: &str,
        lane: &LaneId,
        machine: &MachineTokens,
        secrets: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<EnvEdit> {
        self.env_guarded(
            project,
            lane,
            machine,
            secrets,
            &EngineOnlySecrets::default(),
        )
    }

    /// [`Self::env_with`] where a variable backed by a secret of `engine_only` is refused: it
    /// gives an [`EnvEdit::Refused`] (no value, whatever `secrets` answers), which fails any node
    /// the edit reaches.
    pub fn env_guarded(
        &self,
        project: &str,
        lane: &LaneId,
        machine: &MachineTokens,
        secrets: &dyn Fn(&str) -> Option<String>,
        engine_only: &EngineOnlySecrets,
    ) -> Vec<EnvEdit> {
        let plain = self.scope(project, machine, None);
        let in_lane = self.scope(project, machine, Some(lane));
        let mut merged = Merged {
            edits: Vec::new(),
            secrets,
            engine_only,
        };
        let variables = &self.profile.variable;

        for variable in variables.iter().filter(|variable| variable.scope == "all") {
            merged.variable(variable, &plain);
        }
        if self.declared(&lane.kind) {
            let kind = format!("kind:{}", lane.kind);
            for variable in variables.iter().filter(|variable| variable.scope == kind) {
                merged.variable(variable, &plain);
            }
            if let Some(binding) = self.binding(lane) {
                for (name, text) in &binding.env {
                    match expand(text, &in_lane) {
                        Ok(value) => merged.put(
                            name,
                            Some(EnvEdit::Set {
                                name: name.clone(),
                                value,
                            }),
                        ),
                        Err(error) => skipped(name, &error),
                    }
                }
            }
            let name = lane.to_string();
            for variable in variables.iter().filter(|variable| {
                lane_scope(variable)
                    .is_some_and(|pattern| pattern != name && pattern_matches(pattern, lane))
            }) {
                merged.variable(variable, &in_lane);
            }
            for variable in variables
                .iter()
                .filter(|variable| lane_scope(variable) == Some(name.as_str()))
            {
                merged.variable(variable, &in_lane);
            }
        }
        merged.edits()
    }

    /// The least free space, in bytes, the disk of `location` of `lane` must keep: the larger of
    /// the binding's `floors_gb` for the location and the `floor_gb` of the drive the location
    /// is on. Location names are 48's: `<dir>`, `<dir>-base`, `tree:<repo>`, `tree:<repo>:base`;
    /// `floors_gb` names the profile's dir or repository, as `dirs` and `trees` do.
    pub fn floor(&self, lane: &LaneId, location: &str) -> Option<u64> {
        let binding = self.binding(lane)?;
        let own = by_location(&binding.floors_gb, location).map(|gb| gb.saturating_mul(GB));
        let drive = binding_location(binding, location)
            .map(|place| place.drive.as_ref().or(binding.drive.as_ref()))
            .and_then(|drive| self.profile.drives.get(drive?))
            .and_then(|drive| drive.floor_gb)
            .map(|gb| gb.saturating_mul(GB));
        own.max(drive)
    }

    /// The tokens of the profile for `project`; `lane` is set inside a lane binding only.
    pub fn scope(
        &self,
        project: &str,
        machine: &MachineTokens,
        lane: Option<&LaneId>,
    ) -> TokenScope {
        let profile = self.profile;
        let mut scope = TokenScope {
            home: machine.home.clone(),
            project: project
                .chars()
                .filter(char::is_ascii_hexdigit)
                .take(12)
                .collect(),
            profile: self.slug.to_string(),
            host: machine.host.clone(),
            lane: lane.map(ToString::to_string),
            lane_index: lane.map(|lane| lane.index),
            drives: Default::default(),
            locations: profile
                .locations
                .named
                .iter()
                .map(|(name, location)| (name.clone(), location.path.clone()))
                .collect(),
            values: profile
                .values
                .iter()
                .map(|(name, value)| (name.clone(), value_text(value)))
                .collect(),
        };
        // A mount path may use the plain tokens (`{home}`), never another drive.
        scope.drives = profile
            .drives
            .iter()
            .map(|(name, drive)| {
                let mount = expand(&drive.mount, &scope).unwrap_or_else(|_| drive.mount.clone());
                (name.clone(), mount)
            })
            .collect();
        scope
    }
}

/// Edits by variable name, in the order each name first came; a later edit of a name replaces
/// the earlier one, and `None` (an unresolved secret) removes it from the result.
struct Merged<'a> {
    edits: Vec<(String, Option<EnvEdit>)>,
    /// A secret's value by its name.
    secrets: &'a dyn Fn(&str) -> Option<String>,
    /// The secrets no variable may be bound to.
    engine_only: &'a EngineOnlySecrets,
}

impl Merged<'_> {
    fn put(&mut self, name: &str, edit: Option<EnvEdit>) {
        match self.edits.iter_mut().find(|(known, _)| known == name) {
            Some(slot) => slot.1 = edit,
            None => self.edits.push((name.to_string(), edit)),
        }
    }

    fn variable(&mut self, variable: &Variable, scope: &TokenScope) {
        if let Some(edit) = variable_edit(variable, scope, self.secrets, self.engine_only) {
            self.put(&variable.name, edit);
        }
    }

    fn edits(self) -> Vec<EnvEdit> {
        self.edits
            .into_iter()
            .filter_map(|(_, edit)| edit)
            .collect()
    }
}

/// The edit `variable` makes: `None` when it is invalid (validation refuses such a file, so
/// only a broken landed file gets here), `Some(None)` for a secret `secrets` does not answer,
/// which sets nothing.
fn variable_edit(
    variable: &Variable,
    scope: &TokenScope,
    secrets: &dyn Fn(&str) -> Option<String>,
    engine_only: &EngineOnlySecrets,
) -> Option<Option<EnvEdit>> {
    let name = variable.name.clone();
    if let Some(secret) = &variable.secret {
        if engine_only.contains(secret) {
            return Some(Some(EnvEdit::Refused {
                name,
                secret: secret.clone(),
            }));
        }
        return Some(secrets(secret).map(|value| EnvEdit::secret(name, secret.clone(), value)));
    }
    if variable.unset == Some(true) {
        return Some(Some(EnvEdit::Unset { name }));
    }
    if let Some(dirs) = &variable.path_add {
        if name != "PATH" {
            log::warn!("project profile: path_add on {name} is ignored; it is for PATH only");
            return None;
        }
        let mut expanded = Vec::with_capacity(dirs.len());
        for dir in dirs {
            match expand(dir, scope) {
                Ok(dir) => expanded.push(PathBuf::from(dir)),
                Err(error) => {
                    skipped(&name, &error);
                    return None;
                }
            }
        }
        return Some(Some(EnvEdit::PrependPath { dirs: expanded }));
    }
    let value = variable.value.as_ref()?;
    match expand(value, scope) {
        Ok(value) => Some(Some(EnvEdit::Set { name, value })),
        Err(error) => {
            skipped(&name, &error);
            None
        }
    }
}

/// The lane name or pattern of a `lane:` scope.
fn lane_scope(variable: &Variable) -> Option<&str> {
    variable.scope.strip_prefix("lane:")
}

fn skipped(name: &str, error: &TokenError) {
    log::warn!("project profile: variable {name} is ignored: {error}");
}

/// Whether the instance name or pattern `pattern` (with `{lane_index}`) names `lane`.
pub fn pattern_matches(pattern: &str, lane: &LaneId) -> bool {
    let name = lane.to_string();
    pattern == name || pattern.replace("{lane_index}", &lane.index.to_string()) == name
}

/// The place of the binding a 48 location name stands for.
fn binding_location<'a>(binding: &'a LaneBinding, location: &str) -> Option<&'a Location> {
    if location.starts_with("tree:") {
        by_location(&binding.trees, location)
    } else {
        by_location(&binding.dirs, location)
    }
}

/// The entry of `map`, keyed by a profile's dir or repository name, that a 48 location name
/// stands for: `tree:<repo>` and `tree:<repo>:base` map to `<repo>`, `<dir>-base` to `<dir>`
/// (a dir literally named `<dir>-base` wins).
fn by_location<'a, T>(map: &'a BTreeMap<String, T>, location: &str) -> Option<&'a T> {
    match location.strip_prefix("tree:") {
        Some(tree) => map
            .get(tree)
            .or_else(|| tree.strip_suffix(":base").and_then(|repo| map.get(repo))),
        None => map
            .get(location)
            .or_else(|| location.strip_suffix("-base").and_then(|dir| map.get(dir))),
    }
}

fn value_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
