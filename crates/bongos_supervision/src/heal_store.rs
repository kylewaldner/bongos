//! The heal coordinator's access to the project state: its rows in the `kv` namespace `heal`,
//! and the router's alert rows, which a heal mutes and unmutes.
//!
//! Every row is a table `{ json = "<the row as JSON>" }`, like the router's rows.

use std::sync::Arc;

use bongos_project_repo::StateWriter;

use crate::router_store::SUPERVISION_NAMESPACE;

pub use crate::heal_rows::HEAL_NAMESPACE;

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

    /// Writes the alert row `json` under `key` in the router's namespace.
    pub fn put_alert(key: String, json: String) -> Self {
        Self::Put {
            namespace: SUPERVISION_NAMESPACE,
            key,
            value: json_value(json),
        }
    }
}

pub fn json_value(json: String) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("json".into(), toml::Value::String(json));
    toml::Value::Table(table)
}

/// The JSON a row holds.
pub fn json_of(value: &toml::Value) -> Option<&str> {
    value.get("json")?.as_str()
}

/// The project's state store as the coordinator uses it.
pub trait HealStore: Send + Sync {
    /// The rows of `namespace` whose key starts with `prefix`.
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, String>;
    /// Writes every op in one transaction: all of it or none.
    fn commit(&self, ops: &[HealOp]) -> Result<(), String>;
}

/// The store over a project's state writer.
pub struct StateWriterHealStore(pub Arc<StateWriter>);

impl HealStore for StateWriterHealStore {
    fn scan(&self, namespace: &str, prefix: &str) -> Result<Vec<(String, toml::Value)>, String> {
        self.0
            .read(|read| read.kv(namespace).scan(prefix))
            .map_err(|error| format!("{error:#}"))
    }

    fn commit(&self, ops: &[HealOp]) -> Result<(), String> {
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
                    }
                }
                Ok(())
            })
            .map_err(|error| format!("{error:#}"))
    }
}
