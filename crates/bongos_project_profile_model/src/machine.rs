//! The machine a profile's commands run on, built without a store or a disk: the token scope
//! of a profile, the environment of its commands, and the plan machine of a runner that has no
//! lane directories. Pure; shared by the app and the hosted runner.

use std::collections::{BTreeMap, BTreeSet};

use bongos_lanes_model::LaneId;

use crate::Profile;
use crate::plan::PlanMachine;
use crate::tokens::{TokenScope, expand};

/// The text of a `[values]` entry: a string as it is, anything else as its TOML text.
pub fn value_text(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The tokens of `profile` for `project`; `lane` is set inside a lane binding only.
pub fn profile_scope(
    profile: &Profile,
    slug: &str,
    project: &str,
    home: &str,
    host: &str,
    lane: Option<&LaneId>,
) -> TokenScope {
    let mut scope = TokenScope {
        home: home.to_string(),
        project: project
            .chars()
            .filter(char::is_ascii_hexdigit)
            .take(12)
            .collect(),
        profile: slug.to_string(),
        host: host.to_string(),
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

/// The environment a command of the profile gets beside the user's.
pub fn command_env(
    project: &str,
    slug: &str,
    profile_dir: &str,
    values: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("BONGOS_PROJECT_ID".to_string(), project.to_string()),
        ("BONGOS_PROFILE".to_string(), slug.to_string()),
        ("BONGOS_PROFILE_DIR".to_string(), profile_dir.to_string()),
    ];
    for (name, value) in values {
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        env.push((format!("BONGOS_VALUE_{name}"), value.clone()));
    }
    env
}

/// The plan machine of a runner: no lane directories, no host name, no path looked at, and the
/// environment files under `home`.
pub fn runner_machine(
    profile: &Profile,
    slug: &str,
    project: &str,
    home: &str,
    os: &str,
    engine_only: BTreeSet<String>,
) -> PlanMachine {
    PlanMachine {
        scope: profile_scope(profile, slug, project, home, "", None),
        os: os.to_string(),
        lane_dirs: BTreeMap::new(),
        env_dir: format!("{}/.bongos/profiles/{slug}/env", home.trim_end_matches('/')),
        paths: BTreeMap::new(),
        engine_only,
    }
}
