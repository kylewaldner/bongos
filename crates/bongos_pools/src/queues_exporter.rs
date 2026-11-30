//! The `queues` state exporter: every item of every queue of a project, written into a snapshot
//! as `queues/<queue>.toml` (the queue's last sequence number `seq` and its `item` array in push
//! order) and read back on restore. The items pass through as they are stored. An import reads
//! every file before it replaces anything, so a malformed snapshot leaves the state alone. A
//! restored claimed item is not trusted as it is: the import marks the store, and the writer's
//! queue watch then settles the claims against the run records (`QueuePulls::reconcile_claims`).
//! Items hold no secret (a push refuses one), so nothing is withheld.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_pools_model::{Item, QUEUES_NAMESPACE, seq_key};
use bongos_project_repo::{StateExporter, StateExporters, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

use crate::queues::{RECONCILE_KEY, read_all_items};

/// The namespace of the exporter, and the folder of the snapshot it owns.
pub const QUEUES_EXPORT_NAMESPACE: &str = "queues";

const SEQ_FIELD: &str = "seq";
const ITEMS_FIELD: &str = "item";

/// Writes the items of the queues into a snapshot and reads them back.
pub struct QueuesExporter;

impl QueuesExporter {
    /// Registers the exporter in the app's registry.
    pub fn register() {
        StateExporters::global().register(Arc::new(QueuesExporter));
    }
}

fn file_path(queue: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{QUEUES_EXPORT_NAMESPACE}/{queue}.toml"))?.to_rel_path_buf())
}

impl StateExporter for QueuesExporter {
    fn namespace(&self) -> &str {
        QUEUES_EXPORT_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let kv = read.kv(QUEUES_NAMESPACE);
        let mut queues: BTreeMap<String, Vec<toml::Value>> = BTreeMap::new();
        for item in read_all_items(&kv)? {
            let value = toml::Value::try_from(&item).context("serializing a queue item")?;
            queues.entry(item.queue.clone()).or_default().push(value);
        }
        let mut files = Vec::new();
        for (queue, items) in queues {
            let mut table = toml::Table::new();
            if let Some(seq) = kv.get(&seq_key(&queue))? {
                table.insert(SEQ_FIELD.to_string(), seq);
            }
            table.insert(ITEMS_FIELD.to_string(), toml::Value::Array(items));
            let text = toml::to_string(&table)
                .with_context(|| format!("serializing the items of queue {queue}"))?;
            files.push((file_path(&queue)?, text));
        }
        Ok(files)
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut queues: Vec<(String, i64, Vec<Item>)> = Vec::new();
        for (path, text) in files {
            let shown = path.as_unix_str();
            let queue = shown
                .strip_prefix("queues/")
                .and_then(|rest| rest.strip_suffix(".toml"))
                .filter(|name| !name.is_empty() && !name.contains('/'))
                .with_context(|| format!("{shown} is not a file of the queues state"))?;
            let mut table: toml::Table =
                toml::from_str(text).with_context(|| format!("reading {shown}"))?;
            let items = match table.remove(ITEMS_FIELD) {
                None => Vec::new(),
                Some(toml::Value::Array(items)) => items
                    .into_iter()
                    .map(|value| {
                        let item: Item = value
                            .try_into()
                            .with_context(|| format!("{shown}: an item cannot be read"))?;
                        if item.queue != queue {
                            bail!("{shown}: item {} is of queue `{}`", item.seq, item.queue);
                        }
                        Ok(item)
                    })
                    .collect::<Result<Vec<_>>>()?,
                Some(_) => bail!("{shown}: `{ITEMS_FIELD}` is not an array"),
            };
            let last = items.iter().map(|item| item.seq).max().unwrap_or(0);
            let seq = match table.remove(SEQ_FIELD) {
                None => i64::try_from(last).context("the sequence of the queue ran out")?,
                Some(toml::Value::Integer(seq))
                    if u64::try_from(seq).is_ok_and(|seq| seq >= last) =>
                {
                    seq
                }
                Some(_) => bail!("{shown}: `{SEQ_FIELD}` is not a sequence number of its items"),
            };
            if let Some(unknown) = table.keys().next() {
                bail!("{shown} has the unknown key `{unknown}`");
            }
            queues.push((queue.to_string(), seq, items));
        }
        // The restored state is exactly the snapshot's: no notice owed by the replaced state.
        tx.kv(QUEUES_NAMESPACE).clear()?;
        let mut claimed = false;
        for (queue, seq, items) in queues {
            tx.kv(QUEUES_NAMESPACE)
                .put(&seq_key(&queue), toml::Value::Integer(seq))?;
            for item in items {
                claimed |= item.is_claimed();
                let value = toml::Value::try_from(&item).context("serializing a queue item")?;
                tx.kv(QUEUES_NAMESPACE).put(&item.key(), value)?;
            }
        }
        if claimed {
            tx.kv(QUEUES_NAMESPACE)
                .put(RECONCILE_KEY, toml::Value::Boolean(true))?;
        }
        Ok(())
    }
}
