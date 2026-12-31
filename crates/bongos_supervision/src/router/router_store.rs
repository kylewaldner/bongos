//! The router's rows in the project state store: the `kv` namespace `supervision`.
//!
//! Every row is a table; a row that holds a structure is `{ json = "<the row as JSON>" }`, so the
//! rows read and write with the JSON the model crate already defines. The offset row is
//! `{ offset = <bytes routed>, seq = <seq of the last routed line> }`: the `seq` lets the router
//! tell that `alerts.jsonl` was cut below the offset since (see [`crate::router::alert_router`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_project_repo::StateWriter;
#[cfg(test)]
use bongos_supervision_model::router::MuteRow;
use bongos_supervision_model::router::{
    AlertRow, WakeMode, parse_alert_key, parse_mute_key, router_offset_key, wake_key,
};

use crate::core::heal_error::HealError;

/// The `kv` namespace of the router's rows.
pub(crate) const SUPERVISION_NAMESPACE: &str = "supervision";

const ROW_PREFIX: &str = "supervision/";

/// `supervision/router/offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StoredOffset {
    /// Bytes of `alerts.jsonl` already routed.
    pub offset: u64,
    /// The `seq` of the last line routed from the file; 0 before any.
    pub seq: u64,
}

impl StoredOffset {
    pub fn to_value(self) -> toml::Value {
        let mut table = toml::Table::new();
        table.insert("offset".into(), toml::Value::Integer(self.offset as i64));
        table.insert("seq".into(), toml::Value::Integer(self.seq as i64));
        toml::Value::Table(table)
    }

    pub fn from_value(value: &toml::Value) -> Option<Self> {
        Some(Self {
            offset: u64::try_from(value.get("offset")?.as_integer()?).ok()?,
            seq: u64::try_from(value.get("seq")?.as_integer()?).ok()?,
        })
    }
}

/// What the router reads of the store at the start of a pass.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RouterRows {
    pub offset: Option<StoredOffset>,
    /// Every `supervision/alert/...` row with its key.
    pub alerts: Vec<(String, AlertRow)>,
    /// The run ids with a mute row.
    pub mutes: BTreeSet<String>,
    pub wake: Option<WakeMode>,
}

/// Everything one pass writes, committed in one transaction.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RouterCommit {
    pub offset: Option<StoredOffset>,
    pub puts: Vec<(String, AlertRow)>,
    pub wake: Option<WakeMode>,
    pub deletes: Vec<String>,
}

impl RouterCommit {
    pub fn is_empty(&self) -> bool {
        self.offset.is_none()
            && self.puts.is_empty()
            && self.wake.is_none()
            && self.deletes.is_empty()
    }
}

/// The project's state store as the router uses it.
pub(crate) trait RouterStore: Send + Sync {
    fn load(&self) -> Result<RouterRows, HealError>;
    /// Writes every part of `commit` in one transaction: all of it or none.
    fn commit(&self, commit: &RouterCommit) -> Result<(), HealError>;
}

fn json_value(json: String) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("json".into(), toml::Value::String(json));
    toml::Value::Table(table)
}

pub(crate) fn alert_value(row: &AlertRow) -> toml::Value {
    json_value(row.to_json())
}

#[cfg(test)]
pub(crate) fn mute_value(row: &MuteRow) -> toml::Value {
    json_value(row.to_json())
}

fn json_of(value: &toml::Value) -> Option<&str> {
    value.get("json")?.as_str()
}

/// Reads the rows of `entries` (the `supervision/` rows of the namespace). A row that does not
/// parse is logged and left out.
pub(crate) fn decode_rows(entries: Vec<(String, toml::Value)>) -> RouterRows {
    let mut rows = RouterRows::default();
    for (key, value) in entries {
        if key == router_offset_key() {
            rows.offset = StoredOffset::from_value(&value);
        } else if key == wake_key() {
            rows.wake = json_of(&value).and_then(|text| WakeMode::from_json(text).ok());
        } else if parse_alert_key(&key).is_some() {
            match json_of(&value).map(AlertRow::from_json) {
                Some(Ok(row)) => rows.alerts.push((key, row)),
                _ => log::warn!("supervision: unreadable alert row {key}"),
            }
        } else if let Some(run) = parse_mute_key(&key) {
            rows.mutes.insert(run.to_string());
        }
    }
    rows
}

/// The router's store over a project's state writer.
pub(crate) struct StateWriterStore(pub Arc<StateWriter>);

impl RouterStore for StateWriterStore {
    fn load(&self) -> Result<RouterRows, HealError> {
        self.0
            .read(|read| read.kv(SUPERVISION_NAMESPACE).scan(ROW_PREFIX))
            .map(decode_rows)
            .map_err(HealError::Failed)
    }

    fn commit(&self, commit: &RouterCommit) -> Result<(), HealError> {
        self.0
            .transact(|tx| {
                let mut kv = tx.kv(SUPERVISION_NAMESPACE);
                for key in &commit.deletes {
                    kv.delete(key)?;
                }
                for (key, row) in &commit.puts {
                    kv.put(key, alert_value(row))?;
                }
                if let Some(wake) = commit.wake {
                    kv.put(wake_key(), json_value(wake.to_json()))?;
                }
                if let Some(offset) = commit.offset {
                    kv.put(router_offset_key(), offset.to_value())?;
                }
                Ok(())
            })
            .map_err(HealError::Failed)
    }
}
