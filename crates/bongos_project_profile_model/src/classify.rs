//! Which changes to a profile take effect where. A landed profile change never touches the
//! machine; each changed value takes effect by its class:
//!
//! - `Live`: read again at each lane's next job boundary, the next pool grant or the next
//!   schedule computation, with no restart (lane counts, variables, floors, pool sizes and
//!   guards, timer schedules, setting overrides, named values, secrets by name, the worktree
//!   roots, the profile's name and expectations).
//! - `StopFirst`: applies to a lane once it is stopped, and to the project once no lane runs (a
//!   lane's drive, directories and trees, drive mount paths and labels, every named location but
//!   the worktree roots).
//! - `Installed`: changes what an install put on the machine, so it shows as drift until the
//!   profile is installed again (install actions, links, a timer's `logged_out`, the scheduler,
//!   variables of a scope an install action writes).
//! - `Script`: a script or command run from the confirmed copy, which keeps running until a new
//!   copy is confirmed (hooks, extra requirements, the tools' version commands).
//!
//! Every key is a dotted path. Named lists use their names: `lanes.<kind>.lane.<match>`,
//! `variable.<scope>.<name>`, `requirement.<probe>` and `install.<id>`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::format::{LaneBinding, Profile};

/// When a changed value takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeClass {
    Live,
    StopFirst,
    Installed,
    Script,
}

/// One value that differs between two profiles, with its class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileChange {
    pub key: String,
    pub class: ChangeClass,
}

/// Every value that differs between `old` and `new` (added, removed or changed), ordered by key.
/// When the two profiles class a key differently (a variable whose scope an install action
/// writes in one of them only), the stronger class wins: `Installed` over `Live`.
pub fn changes(old: &Profile, new: &Profile) -> Vec<ProfileChange> {
    let old = units(old);
    let new = units(new);
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter_map(|key| {
            let before = old.get(key);
            let after = new.get(key);
            if before.map(|unit| &unit.0) == after.map(|unit| &unit.0) {
                return None;
            }
            let class = before
                .into_iter()
                .chain(after)
                .map(|unit| unit.1)
                .max()
                .unwrap_or(ChangeClass::Live);
            Some(ProfileChange {
                key: key.clone(),
                class,
            })
        })
        .collect()
}

type Units = BTreeMap<String, (toml::Value, ChangeClass)>;

fn value<T: Serialize + ?Sized>(item: &T) -> toml::Value {
    toml::Value::try_from(item).unwrap_or_else(|error| toml::Value::String(error.to_string()))
}

fn put<T: Serialize + ?Sized>(units: &mut Units, key: String, item: &T, class: ChangeClass) {
    units.insert(key, (value(item), class));
}

fn put_some<T: Serialize>(units: &mut Units, key: String, item: &Option<T>, class: ChangeClass) {
    if let Some(item) = item {
        put(units, key, item, class);
    }
}

/// Every value of `profile` by key, with its class.
fn units(profile: &Profile) -> Units {
    use ChangeClass::{Installed, Live, Script, StopFirst};
    let mut units = Units::new();

    put(&mut units, "schema".into(), &profile.schema, Live);
    put(&mut units, "name".into(), &profile.name, Live);
    put_some(&mut units, "description".into(), &profile.description, Live);

    let expects = &profile.expects;
    put_some(&mut units, "expects.host".into(), &expects.host, Live);
    put_some(&mut units, "expects.os".into(), &expects.os, Live);
    if !expects.drive_labels.is_empty() {
        put(
            &mut units,
            "expects.drive_labels".into(),
            &expects.drive_labels,
            Live,
        );
    }
    put_some(
        &mut units,
        "expects.scheduler".into(),
        &expects.scheduler,
        Installed,
    );

    for (name, drive) in &profile.drives {
        let at = format!("drives.{name}");
        put(&mut units, format!("{at}.mount"), &drive.mount, StopFirst);
        put_some(&mut units, format!("{at}.label"), &drive.label, StopFirst);
        put_some(&mut units, format!("{at}.role"), &drive.role, Live);
        put_some(&mut units, format!("{at}.floor_gb"), &drive.floor_gb, Live);
        put_some(&mut units, format!("{at}.hint"), &drive.hint, Live);
    }

    for (name, link) in &profile.links {
        put(&mut units, format!("links.{name}"), link, Installed);
    }

    for (name, location) in &profile.locations.named {
        // A worktree root applies to trees made afterwards, as the user's own setting does.
        let root = name == "worktrees" || name.starts_with("worktrees.");
        let class = if root { Live } else { StopFirst };
        put(&mut units, format!("locations.{name}"), location, class);
    }
    if !profile.locations.separate.is_empty() {
        put(
            &mut units,
            "locations.separate".into(),
            &profile.locations.separate,
            Live,
        );
    }

    for (kind, section) in &profile.lanes {
        put_some(
            &mut units,
            format!("lanes.{kind}.count"),
            &section.count,
            Live,
        );
        for binding in &section.lane {
            binding_units(
                &mut units,
                &format!("lanes.{kind}.lane.{}", binding.pattern),
                binding,
            );
        }
    }

    for (name, pool) in &profile.pools {
        put_some(&mut units, format!("pools.{name}.size"), &pool.size, Live);
        if !pool.guard.is_empty() {
            put(&mut units, format!("pools.{name}.guard"), &pool.guard, Live);
        }
    }

    for (name, timer) in &profile.timers {
        let at = format!("timers.{name}");
        if !timer.at.is_empty() {
            put(&mut units, format!("{at}.at"), &timer.at, Live);
        }
        if !timer.days.is_empty() {
            put(&mut units, format!("{at}.days"), &timer.days, Live);
        }
        put_some(&mut units, format!("{at}.every"), &timer.every, Live);
        put_some(&mut units, format!("{at}.catch_up"), &timer.catch_up, Live);
        put_some(
            &mut units,
            format!("{at}.logged_out"),
            &timer.logged_out,
            Installed,
        );
    }

    let written_scopes: BTreeSet<&str> = profile
        .install
        .iter()
        .filter_map(|action| action.set_variable.as_deref())
        .collect();
    for variable in &profile.variable {
        let class = if written_scopes.contains(variable.scope.as_str()) {
            Installed
        } else {
            Live
        };
        put(
            &mut units,
            format!("variable.{}.{}", variable.scope, variable.name),
            variable,
            class,
        );
    }

    for (name, secret) in &profile.secrets {
        put(&mut units, format!("secrets.{name}"), secret, Live);
    }
    for (name, tool) in &profile.tools {
        put(&mut units, format!("tools.{name}"), tool, Script);
    }
    for (name, named) in &profile.values {
        put(&mut units, format!("values.{name}"), named, Live);
    }
    for (point, script) in &profile.hooks.all {
        put(&mut units, format!("hooks.{point}"), script, Script);
    }
    for (kind, points) in &profile.hooks.kinds {
        for (point, script) in points {
            put(
                &mut units,
                format!("hooks.kinds.{kind}.{point}"),
                script,
                Script,
            );
        }
    }
    for (key, setting) in &profile.settings {
        put(&mut units, format!("settings.{key}"), setting, Live);
    }
    for requirement in &profile.requirement {
        put(
            &mut units,
            format!("requirement.{}", requirement.probe),
            requirement,
            Script,
        );
    }
    for action in &profile.install {
        put(
            &mut units,
            format!("install.{}", action.id),
            action,
            Installed,
        );
    }
    units
}

fn binding_units(units: &mut Units, at: &str, binding: &LaneBinding) {
    use ChangeClass::{Live, StopFirst};
    put_some(units, format!("{at}.drive"), &binding.drive, StopFirst);
    for (name, location) in &binding.dirs {
        put(units, format!("{at}.dirs.{name}"), location, StopFirst);
    }
    for (repo, location) in &binding.trees {
        put(units, format!("{at}.trees.{repo}"), location, StopFirst);
    }
    for (location, floor) in &binding.floors_gb {
        put(units, format!("{at}.floors_gb.{location}"), floor, Live);
    }
    for (name, text) in &binding.env {
        put(units, format!("{at}.env.{name}"), text, Live);
    }
}
