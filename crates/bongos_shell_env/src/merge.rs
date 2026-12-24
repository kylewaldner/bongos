//! The pure merge of the environment bongos was started with and the one the login shell prints.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// A set of environment variables. It is the type `util::shell_env::capture` returns.
pub type EnvMap = collections::HashMap<String, String>;

/// The variables a login shell sets for itself; they say nothing about the user's environment, so
/// the merge never takes them from the capture.
pub const PER_SHELL: [&str; 4] = ["SHLVL", "_", "PWD", "OLDPWD"];

/// The environment bongos was started with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartEnv(pub EnvMap);

impl StartEnv {
    /// The variables of this process now. Variables that are not valid UTF-8 are left out.
    pub fn capture() -> Self {
        Self(
            std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        )
    }

    /// A start environment of the given variables.
    pub fn from_map(vars: EnvMap) -> Self {
        Self(vars)
    }
}

/// The folders of a PATH value, in order, without the empty entries.
fn path_folders(value: Option<&String>) -> Vec<PathBuf> {
    value
        .map(|value| {
            std::env::split_paths(value)
                .filter(|folder| !folder.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The environment bongos runs with once the login shell has answered: the start environment
/// overlaid with the captured variables (except [`PER_SHELL`]), and a PATH of
///
/// 1. the extra folders that exist, in order (a folder that cannot stand on a PATH is skipped),
/// 2. the folders of the captured PATH,
/// 3. every folder of the start PATH not yet listed,
///
/// each folder once, at its first place. No folder of the start PATH is ever dropped. With no
/// capture (`None`, as when inheriting is off or the shell failed) the result is the start
/// environment with the extra folders ahead of its PATH.
pub fn merge(
    start: &StartEnv,
    captured: Option<&EnvMap>,
    extra: &[PathBuf],
    exists: &dyn Fn(&Path) -> bool,
) -> EnvMap {
    let mut merged = start.0.clone();
    if let Some(captured) = captured {
        for (key, value) in captured {
            if !PER_SHELL.contains(&key.as_str()) {
                merged.insert(key.clone(), value.clone());
            }
        }
    }

    let mut folders: Vec<PathBuf> = Vec::new();
    let candidates = extra
        .iter()
        .filter(|folder| std::env::join_paths([folder]).is_ok() && exists(folder))
        .cloned()
        .chain(path_folders(captured.and_then(|vars| vars.get("PATH"))))
        .chain(path_folders(start.0.get("PATH")));
    for folder in candidates {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    if let Some(path) = std::env::join_paths(&folders)
        .ok()
        .and_then(|path| path.into_string().ok())
        .filter(|path| !path.is_empty())
    {
        merged.insert("PATH".to_string(), path);
    }
    merged
}

/// One step that turns the process environment into another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvChange {
    Set { key: String, value: String },
    Remove { key: String },
}

/// The changes that turn `current` into `target`, sorted by key: a set for each variable that is
/// missing or differs, a removal for each variable that `target` lacks. A variable of `start` is
/// never removed.
pub fn diff(current: &EnvMap, target: &EnvMap, start: &StartEnv) -> Vec<EnvChange> {
    let keys: BTreeSet<&String> = current.keys().chain(target.keys()).collect();
    let mut changes = Vec::new();
    for key in keys {
        match (current.get(key), target.get(key)) {
            (current, Some(wanted)) if current != Some(wanted) => {
                changes.push(EnvChange::Set {
                    key: key.clone(),
                    value: wanted.clone(),
                });
            }
            (Some(_), None) if !start.0.contains_key(key) => {
                changes.push(EnvChange::Remove { key: key.clone() });
            }
            _ => {}
        }
    }
    changes
}
