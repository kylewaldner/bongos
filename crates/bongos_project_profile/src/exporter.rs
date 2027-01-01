//! The snapshot exporter of project profiles. A snapshot may travel to another machine, so it
//! carries only names: which profile is active, which is installed and the ids of the install
//! actions. No path, variable name, schedule or command is exported, and restoring installs
//! nothing: the import leaves a note that says what the snapshot's machine had.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo::{ProjectHooks, StateExporter, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

use crate::store::is_slug;

/// The namespace of the exporter: the one file of the snapshot it owns.
pub const EXPORT_NAMESPACE: &str = "project-profile.toml";
/// The file of the snapshot.
pub const EXPORT_FILE: &str = "project-profile.toml";
/// The `kv` namespace of the feature's state.
pub const KV_NAMESPACE: &str = "project-profile";
/// The `kv` keys the exporter reads: written by the install and the switch.
pub const ACTIVE_KEY: &str = "active";
pub const INSTALLED_KEY: &str = "installed";
pub const ACTIONS_KEY: &str = "actions";
/// The `kv` key an import writes its note to.
pub const RESTORED_NOTE_KEY: &str = "restored-note";

const NONE: &str = "none";

/// Writes `project-profile.toml` and reads its note back.
pub struct ProfileExporter;

impl ProfileExporter {
    pub fn register(hooks: &ProjectHooks) {
        hooks.state_exporters.push(Arc::new(ProfileExporter));
    }
}

/// The exported facts: names and ids only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exported {
    pub active: Option<String>,
    pub installed: Option<String>,
    pub actions: Vec<String>,
}

impl Exported {
    /// The file's text; `None` when there is nothing to say.
    pub fn to_text(&self) -> Option<String> {
        if self.active.is_none() && self.installed.is_none() && self.actions.is_empty() {
            return None;
        }
        let mut table = toml::Table::new();
        if let Some(active) = &self.active {
            table.insert(ACTIVE_KEY.to_string(), active.clone().into());
        }
        table.insert(
            INSTALLED_KEY.to_string(),
            self.installed
                .clone()
                .unwrap_or_else(|| NONE.to_string())
                .into(),
        );
        table.insert(
            ACTIONS_KEY.to_string(),
            toml::Value::Array(self.actions.iter().cloned().map(Into::into).collect()),
        );
        toml::to_string(&table).ok()
    }

    /// Reads the file's text, refusing anything but the three keys.
    pub fn parse(text: &str) -> Result<Self> {
        let mut table: toml::Table = toml::from_str(text).context("reading the file")?;
        let mut exported = Exported::default();
        if let Some(value) = table.remove(ACTIVE_KEY) {
            exported.active = Some(slug(value, ACTIVE_KEY)?);
        }
        if let Some(value) = table.remove(INSTALLED_KEY) {
            let name = name(value, INSTALLED_KEY)?;
            exported.installed = (name != NONE).then_some(name);
        }
        if let Some(value) = table.remove(ACTIONS_KEY) {
            let toml::Value::Array(items) = value else {
                bail!("`{ACTIONS_KEY}` is not a list");
            };
            for item in items {
                exported.actions.push(action_id(item)?);
            }
        }
        if let Some(unknown) = table.keys().next() {
            bail!("the file has the unknown key `{unknown}`");
        }
        Ok(exported)
    }

    /// The note an import records.
    pub fn note(&self) -> String {
        let installed = match &self.installed {
            Some(slug) => format!("profile '{slug}' was installed there"),
            None => "no profile was installed there".to_string(),
        };
        format!("restored from a snapshot made on another machine: {installed}")
    }
}

fn name(value: toml::Value, key: &str) -> Result<String> {
    match value {
        toml::Value::String(text) if text == NONE || is_slug(&text) => Ok(text),
        _ => bail!("`{key}` is not a profile name"),
    }
}

fn slug(value: toml::Value, key: &str) -> Result<String> {
    match value {
        toml::Value::String(text) if is_slug(&text) => Ok(text),
        _ => bail!("`{key}` is not a profile name"),
    }
}

/// An action id is a plain name: letters, digits, `-`, `_` and `.`.
fn action_id(value: toml::Value) -> Result<String> {
    match value {
        toml::Value::String(text)
            if !text.is_empty()
                && text.len() <= 128
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) =>
        {
            Ok(text)
        }
        _ => bail!("`{ACTIONS_KEY}` holds something that is not an action id"),
    }
}

/// A string of `kv` that is a name; anything else (a path, a sentence) is not exported.
fn read_name(read: &StateRead, key: &str, check: impl Fn(&str) -> bool) -> Result<Option<String>> {
    Ok(match read.kv(KV_NAMESPACE).get(key)? {
        Some(toml::Value::String(text)) if check(&text) => Some(text),
        _ => None,
    })
}

impl StateExporter for ProfileExporter {
    fn namespace(&self) -> &str {
        EXPORT_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let actions = match read.kv(KV_NAMESPACE).get(ACTIONS_KEY)? {
            Some(toml::Value::Array(items)) => items
                .into_iter()
                .filter_map(|item| action_id(item).ok())
                .collect(),
            _ => Vec::new(),
        };
        let exported = Exported {
            active: read_name(read, ACTIVE_KEY, is_slug)?,
            installed: read_name(read, INSTALLED_KEY, is_slug)?,
            actions,
        };
        Ok(match exported.to_text() {
            Some(text) => vec![(RelPath::unix(EXPORT_FILE)?.to_rel_path_buf(), text)],
            None => Vec::new(),
        })
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut note = None;
        for (path, text) in files {
            let shown = path.as_unix_str();
            if shown != EXPORT_FILE {
                bail!("{shown} is not a file of the project profile state");
            }
            note = Some(
                Exported::parse(text)
                    .with_context(|| format!("reading {shown}"))?
                    .note(),
            );
        }
        // Nothing is installed or activated by a restore: only the note is written, or removed
        // when the snapshot says nothing.
        let mut kv = tx.kv(KV_NAMESPACE);
        match note {
            Some(note) => kv.put(RESTORED_NOTE_KEY, toml::Value::String(note)),
            None => kv.delete(RESTORED_NOTE_KEY),
        }
    }
}
