//! The `heal` state exporter: the heal log rows as `heal/log-<YYYY-MM>.tsv` and the healer lines
//! as `heal/lines.tsv` in a snapshot, and back on restore (the text is in
//! `bongos_supervision_model::heal_export`).
//!
//! While `supervision.enabled` is off the exporter writes nothing, like the rest of supervision;
//! an import still restores what a snapshot holds. An import reads every file before it replaces
//! a row, so a malformed snapshot leaves the state alone.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo::{ProjectHooks, StateExporter, StateRead, StateTx};
use bongos_supervision_model::heal::{HealLine, HealLogRow, LINE_PREFIX, LOG_PREFIX, line_key};
use bongos_supervision_model::heal_export::{
    EXPORT_FOLDER, LINES_FILE, is_log_file, lines_file_name, lines_text, log_files, parse_lines,
    parse_log,
};
use util::rel_path::{RelPath, RelPathBuf};

use crate::core::heal_store::{HEAL_NAMESPACE, json_of, json_value};
use crate::heal::heal_approval::Switch;

/// Writes the heal log and the healer lines into a snapshot and reads them back.
pub(crate) struct HealExporter {
    switch: Switch,
}

impl HealExporter {
    pub fn new(switch: Switch) -> Self {
        Self { switch }
    }

    /// Registers the exporter in `hooks`, writing while `switch` is on.
    pub fn register(hooks: &ProjectHooks, switch: &Switch) {
        hooks
            .state_exporters
            .push(Arc::new(Self::new(switch.clone())));
    }
}

fn path(name: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(name)?.to_rel_path_buf())
}

impl StateExporter for HealExporter {
    fn namespace(&self) -> &str {
        EXPORT_FOLDER
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        if !self.switch.on() {
            return Ok(Vec::new());
        }
        let kv = read.kv(HEAL_NAMESPACE);
        let mut logs = Vec::new();
        for (key, value) in kv.scan(LOG_PREFIX)? {
            let json = json_of(&value).with_context(|| format!("{key} holds no json"))?;
            logs.push((
                key.clone(),
                HealLogRow::from_json(json).map_err(|error| anyhow::anyhow!("{key}: {error}"))?,
            ));
        }
        let mut lines = Vec::new();
        for (key, value) in kv.scan(LINE_PREFIX)? {
            let json = json_of(&value).with_context(|| format!("{key} holds no json"))?;
            let line: HealLine =
                serde_json::from_str(json).with_context(|| format!("reading {key}"))?;
            lines.push((key[LINE_PREFIX.len()..].to_string(), line));
        }
        let mut files = Vec::new();
        for (name, text) in log_files(&logs) {
            files.push((path(&name)?, text));
        }
        if let Some(text) = lines_text(&lines) {
            files.push((path(&lines_file_name())?, text));
        }
        Ok(files)
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut logs = Vec::new();
        let mut lines = Vec::new();
        for (file, text) in files {
            let shown = file.as_unix_str();
            if is_log_file(shown) {
                logs.extend(parse_log(text).map_err(|error| anyhow::anyhow!("{shown}: {error}"))?);
            } else if shown == format!("{EXPORT_FOLDER}/{LINES_FILE}") {
                lines.extend(
                    parse_lines(text).map_err(|error| anyhow::anyhow!("{shown}: {error}"))?,
                );
            } else {
                bail!("{shown} is not a file of the heal state");
            }
        }
        let mut kv = tx.kv(HEAL_NAMESPACE);
        for prefix in [LOG_PREFIX, LINE_PREFIX] {
            for (key, _) in kv.scan(prefix)? {
                kv.delete(&key)?;
            }
        }
        for (key, row) in logs {
            kv.put(&key, json_value(row.to_json()))?;
        }
        for (workflow, line) in lines {
            kv.put(
                &line_key(&workflow),
                json_value(serde_json::to_string(&line)?),
            )?;
        }
        Ok(())
    }
}
