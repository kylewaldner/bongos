//! The heal coordinator's access to the project state: its rows in the `kv` namespace `heal`,
//! and the router's alert rows, which a heal mutes and unmutes.
//!
//! Every row is a table `{ json = "<the row as JSON>" }`, like the router's rows.

use std::sync::Arc;

use bongos_lanes_model::LaneId;
use bongos_project_repo::StateWriter;
use bongos_supervision_model::roll::ROLL_NAMESPACE;

use crate::core::heal_error::HealError;
use crate::router::router_store::SUPERVISION_NAMESPACE;

/// The `kv` namespace of the heal coordinator's rows.
pub(crate) const HEAL_NAMESPACE: &str = "heal";

/// One write of a [`HealStore::commit`].
#[derive(Debug, Clone, PartialEq)]
pub enum HealOp {
    Put {
        namespace: &'static str,
        key: String,
        value: toml::Value,
    },
    Delete {
        namespace: &'static str,
        key: String,
    },
    /// Records `commit` as the definition commit of the job of lane `lane` in the lanes' own
    /// record (`LaneRecord.job.definition_commit`). Refused, and the whole commit with it, when
    /// the lane's job is not the run `run`.
    SetJobCommit {
        lane: String,
        run: String,
        commit: String,
    },
}

impl HealOp {
    /// Writes the row `json` under `key` in the namespace `heal`.
    pub fn put_heal(key: String, json: String) -> Self {
        Self::Put {
            namespace: HEAL_NAMESPACE,
            key,
            value: json_value(json),
        }
    }

    pub fn delete_heal(key: String) -> Self {
        Self::Delete {
            namespace: HEAL_NAMESPACE,
            key,
        }
    }

    /// Writes the row `json` under `key` in the roll coordinator's namespace.
    pub fn put_roll(key: String, json: String) -> Self {
        Self::Put {
            namespace: ROLL_NAMESPACE,
            key,
            value: json_value(json),
        }
    }

    pub fn delete_roll(key: String) -> Self {
        Self::Delete {
            namespace: ROLL_NAMESPACE,
            key,
        }
    }

    /// Writes the alert row `json` under `key` in the router's namespace.
    pub fn put_alert(key: String, json: String) -> Self {
        Self::Put {
            namespace: SUPERVISION_NAMESPACE,
            key,
            value: json_value(json),
        }
    }
}

pub(crate) fn json_value(json: String) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("json".into(), toml::Value::String(json));
    toml::Value::Table(table)
}

/// The JSON a row holds.
pub(crate) fn json_of(value: &toml::Value) -> Option<&str> {
    value.get("json")?.as_str()
}

/// The project's state store as the coordinator uses it.
pub trait HealStore: Send + Sync {
    /// The rows of `namespace` whose key starts with `prefix`.
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, HealError>;
    /// Writes every op in one transaction: all of it or none.
    fn commit(&self, ops: &[HealOp]) -> Result<(), HealError>;
}

/// The store over a project's state writer.
pub(crate) struct StateWriterHealStore(pub Arc<StateWriter>);

impl HealStore for StateWriterHealStore {
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, HealError> {
        self.0
            .read(|read| read.kv(namespace).scan(prefix))
            .map_err(HealError::Failed)
    }

    fn commit(&self, ops: &[HealOp]) -> Result<(), HealError> {
        self.0
            .transact(|tx| {
                for op in ops {
                    match op {
                        HealOp::Put {
                            namespace,
                            key,
                            value,
                        } => tx.kv(namespace).put(key, value.clone())?,
                        HealOp::Delete { namespace, key } => {
                            tx.kv(namespace).delete(key)?;
                        }
                        HealOp::SetJobCommit { lane, run, commit } => {
                            let Some(id) = LaneId::parse(lane) else {
                                anyhow::bail!("{lane} is not a lane id");
                            };
                            bongos_lanes::set_job_commit(tx, &id, run, commit)?;
                        }
                    }
                }
                Ok(())
            })
            .map_err(HealError::Failed)
    }
}
