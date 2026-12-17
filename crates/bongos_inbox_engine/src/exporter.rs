//! The `inbox` state exporter: the remote inbox records a refresh of the project's cache fetched,
//! kept in the project's state as `inbox/<name>.toml` bodies. The cache imports a namespace only
//! where an exporter of it is registered, and reports the records that changed to the delivery
//! hook ([`crate::remote`]) only for a namespace it imports. The import replaces what was kept,
//! so the state mirrors the remote.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_project_repo::{StateExporter, StateExporters, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

/// The namespace of the exporter, and the folder of the snapshot it owns.
pub const EXPORT_NAMESPACE: &str = "inbox";
/// The `kv` namespace the records are kept in.
pub const KV_NAMESPACE: &str = "inbox-remote";

/// Writes the fetched remote inbox records into a snapshot and reads them back.
pub struct InboxExporter;

impl InboxExporter {
    /// Registers the exporter in the app's registry.
    pub fn register() {
        StateExporters::global().register(Arc::new(InboxExporter));
    }
}

fn file_path(name: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{EXPORT_NAMESPACE}/{name}.toml"))?.to_rel_path_buf())
}

impl StateExporter for InboxExporter {
    fn namespace(&self) -> &str {
        EXPORT_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let mut files = Vec::new();
        for (name, value) in read.kv(KV_NAMESPACE).scan("")? {
            if let toml::Value::String(body) = value {
                files.push((file_path(&name)?, body));
            }
        }
        Ok(files)
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut records = Vec::new();
        for (path, body) in files {
            let shown = path.as_unix_str();
            let name = shown
                .strip_prefix("inbox/")
                .and_then(|rest| rest.strip_suffix(".toml"))
                .filter(|name| !name.is_empty() && !name.contains('/'))
                .with_context(|| format!("{shown} is not a file of the inbox state"))?;
            records.push((name.to_string(), body.clone()));
        }
        tx.kv(KV_NAMESPACE).clear()?;
        for (name, body) in records {
            tx.kv(KV_NAMESPACE).put(&name, toml::Value::String(body))?;
        }
        Ok(())
    }
}
