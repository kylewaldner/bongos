//! The `repos` state exporter: the work a start made in a task's further repositories (the
//! `repos` rows, by `<task id>/<repository>`), written into a snapshot as `repos.toml` and read
//! back on restore. An import reads every row before it replaces anything, so a malformed
//! snapshot leaves the state alone.

use anyhow::{Context as _, Result, bail};
use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork};
use bongos_project_repo::{StateExporter, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

/// The one file of the snapshot the exporter owns.
pub const REPOS_FILE: &str = "repos.toml";

/// Writes the `repos` rows into a snapshot and reads them back.
pub struct ReposExporter;

impl StateExporter for ReposExporter {
    fn namespace(&self) -> &str {
        REPOS_FILE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let rows = read.kv(REPOS_NAMESPACE).scan("")?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let table: toml::Table = rows.into_iter().collect();
        let text = toml::to_string(&table).context("serializing the repos state")?;
        Ok(vec![(RelPath::unix(REPOS_FILE)?.to_rel_path_buf(), text)])
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut rows = Vec::new();
        for (path, text) in files {
            let shown = path.as_unix_str();
            if shown != REPOS_FILE {
                bail!("{shown} is not a file of the repos state");
            }
            let table: toml::Table =
                toml::from_str(text).with_context(|| format!("reading {shown}"))?;
            for (key, value) in table {
                if !key.contains('/') {
                    bail!("{shown}: {key} is not <task id>/<repository>");
                }
                let row: RepoWork = value
                    .clone()
                    .try_into()
                    .with_context(|| format!("{shown}: reading {key}"))?;
                rows.push((key, toml::Value::try_from(&row)?));
            }
        }
        let mut kv = tx.kv(REPOS_NAMESPACE);
        kv.clear()?;
        for (key, value) in rows {
            kv.put(&key, value)?;
        }
        Ok(())
    }
}
