//! How values combine (the layers): the profile is the top layer over the project's defaults,
//! then the user's settings, then the app default. Tables merge key by key and named lists by
//! name; a profile cannot delete an inherited entry, and a count of 0 turns a kind off.

use std::collections::BTreeMap;

/// Which layer a value came from, for the label ("from project profile Example desktop").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layer {
    Profile { name: String },
    ProjectDefault,
    UserSetting,
    AppDefault,
}

/// One key's value in each layer; `None` is "this layer says nothing".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources<T> {
    pub profile: Option<T>,
    pub project_default: Option<T>,
    pub user_setting: Option<T>,
    pub app_default: Option<T>,
}

impl<T> Default for Sources<T> {
    fn default() -> Self {
        Self {
            profile: None,
            project_default: None,
            user_setting: None,
            app_default: None,
        }
    }
}

/// The first layer that has a value, top first. `profile_name` is the active profile's display
/// name; a profile value with no active profile name cannot occur, so it is ignored then. A
/// profile's `Some(0)` is a value like any other: it wins over the project's count.
pub fn effective<T: Clone>(profile_name: Option<&str>, sources: &Sources<T>) -> Option<(T, Layer)> {
    if let (Some(name), Some(value)) = (profile_name, &sources.profile) {
        return Some((
            value.clone(),
            Layer::Profile {
                name: name.to_string(),
            },
        ));
    }
    if let Some(value) = &sources.project_default {
        return Some((value.clone(), Layer::ProjectDefault));
    }
    if let Some(value) = &sources.user_setting {
        return Some((value.clone(), Layer::UserSetting));
    }
    sources
        .app_default
        .as_ref()
        .map(|value| (value.clone(), Layer::AppDefault))
}

/// Merges `top` over `base` key by key, recursing into tables. A key only `base` has is kept:
/// there is no way to delete an inherited entry.
pub fn merge_tables(base: &toml::Table, top: &toml::Table) -> toml::Table {
    let mut merged = base.clone();
    for (key, value) in top {
        let value = match (merged.get(key), value) {
            (Some(toml::Value::Table(inherited)), toml::Value::Table(over)) => {
                toml::Value::Table(merge_tables(inherited, over))
            }
            _ => value.clone(),
        };
        merged.insert(key.clone(), value);
    }
    merged
}

/// Merges two lists of named entries by name: the inherited entries in their order, each
/// replaced by `top`'s entry of the same name, then the entries only `top` has. An inherited
/// entry `top` lacks stays.
pub fn merge_named<T: Clone>(base: &[T], top: &[T], name: impl Fn(&T) -> &str) -> Vec<T> {
    let over: BTreeMap<&str, &T> = top.iter().map(|entry| (name(entry), entry)).collect();
    let mut merged: Vec<T> = base
        .iter()
        .map(|entry| (*over.get(name(entry)).unwrap_or(&entry)).clone())
        .collect();
    for entry in top {
        if !base.iter().any(|inherited| name(inherited) == name(entry)) {
            merged.push(entry.clone());
        }
    }
    merged
}
