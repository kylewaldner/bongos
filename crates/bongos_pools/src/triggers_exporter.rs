//! The `triggers` state exporter: the record of every trigger of a project, written into a
//! snapshot as `triggers.toml` (a `trigger` table by trigger name) and read back on restore, so a
//! restore does not refire a slot, an event or a condition the records hold (its `last_slot`,
//! `last_fired`, history keys and stored condition). A record's `firing` marker is not exported
//! and an imported one is dropped: a marker is a start in flight of one writer, and a restored
//! one would block the trigger as "a firing is in progress" with no writer start to settle it;
//! the claim's `last_slot` and history entry still keep its slot from firing again. Rows under a
//! trigger's record (a pending condition) are not exported either, and a restore removes them. A
//! restore with no `triggers.toml` leaves every trigger unrecorded. An import reads every record
//! before it replaces anything, so a malformed snapshot leaves the state alone. A merge
//! ([`StateExporter::import_missing`]) only adds the records of the triggers the state lacks and
//! touches nothing else: no record it has, no marker and no pending condition.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo::{StateExporter, StateExporters, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

use crate::triggers::{
    TRIGGERS_NAMESPACE, TriggerRecord, is_record_key, put_record, read_all_records,
};

/// The namespace of the exporter: the one file of the snapshot it owns.
pub const TRIGGERS_EXPORT_NAMESPACE: &str = "triggers.toml";
/// The file of the snapshot that holds the records.
pub const TRIGGERS_STATE_FILE: &str = "triggers.toml";

const TRIGGER_TABLE: &str = "trigger";

/// Writes the records of the triggers into a snapshot and reads them back.
pub struct TriggersExporter;

impl TriggersExporter {
    /// Registers the exporter in the app's registry.
    pub fn register() {
        StateExporters::global().register(Arc::new(TriggersExporter));
    }
}

impl StateExporter for TriggersExporter {
    fn namespace(&self) -> &str {
        TRIGGERS_EXPORT_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let mut triggers = toml::Table::new();
        for (name, mut record) in read_all_records(read)? {
            record.firing = None;
            let value = toml::Value::try_from(&record)
                .with_context(|| format!("serializing the record of trigger {name}"))?;
            triggers.insert(name, value);
        }
        if triggers.is_empty() {
            return Ok(Vec::new());
        }
        let mut file = toml::Table::new();
        file.insert(TRIGGER_TABLE.to_string(), toml::Value::Table(triggers));
        let text = toml::to_string(&file).context("serializing the triggers state")?;
        Ok(vec![(
            RelPath::unix(TRIGGERS_STATE_FILE)?.to_rel_path_buf(),
            text,
        )])
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let records = read_files(files)?;
        // The restored state is exactly the snapshot's: no record, marker or pending condition of
        // the replaced state.
        tx.kv(TRIGGERS_NAMESPACE).clear()?;
        for (name, record) in records {
            put_record(tx, &name, &record)?;
        }
        Ok(())
    }

    fn import_missing(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let records = read_files(files)?;
        // Only the triggers the state lacks: every record it has, with its marker, and every
        // pending condition stay as they are.
        for (name, record) in records {
            if tx.kv(TRIGGERS_NAMESPACE).get(&name)?.is_none() {
                put_record(tx, &name, &record)?;
            }
        }
        Ok(())
    }
}

/// The records of the snapshot files `files`, by trigger name, each without its `firing`
/// marker; refused when a file is not `triggers.toml` or does not read.
fn read_files(files: &[(RelPathBuf, String)]) -> Result<Vec<(String, TriggerRecord)>> {
    let mut records: Vec<(String, TriggerRecord)> = Vec::new();
    for (path, text) in files {
        let shown = path.as_unix_str();
        if shown != TRIGGERS_STATE_FILE {
            bail!("{shown} is not a file of the triggers state");
        }
        let mut table: toml::Table =
            toml::from_str(text).with_context(|| format!("reading {shown}"))?;
        match table.remove(TRIGGER_TABLE) {
            None => {}
            Some(toml::Value::Table(found)) => {
                for (name, value) in found {
                    if !is_record_key(&name) {
                        bail!("{shown}: `{name}` is not a trigger name");
                    }
                    let mut record: TriggerRecord = value.try_into().with_context(|| {
                        format!("{shown}: the record of trigger {name} cannot be read")
                    })?;
                    record.firing = None;
                    records.push((name, record));
                }
            }
            Some(_) => bail!("{shown}: `{TRIGGER_TABLE}` is not a table"),
        }
        if let Some(unknown) = table.keys().next() {
            bail!("{shown} has the unknown key `{unknown}`");
        }
    }
    Ok(records)
}
