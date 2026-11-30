//! Writes the [`DefinitionOp`]s of an applied batch into a working copy, in the order `apply`
//! returns them: the moves first (each folder renamed under `definitions/`, against the tree the
//! earlier moves left), then the deletes, then the writes, which name the paths after the moves.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use bongos_project_repo_model::DefinitionOp;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;

/// Makes `ops` in the working copy checked out at `root`. Nothing is committed: the landing
/// commits what the working copy holds.
pub fn write_ops(root: &Path, ops: &[DefinitionOp]) -> Result<()> {
    let definitions = root.join(DEFINITIONS_DIR);
    for op in ops {
        match op {
            DefinitionOp::Move { from, to } => {
                let from = definitions.join(from);
                let to = definitions.join(to);
                if to.exists() {
                    bail!("{} is already there", to.display());
                }
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                std::fs::rename(&from, &to).with_context(|| {
                    format!("moving {} to {}", from.display(), to.display())
                })?;
            }
            DefinitionOp::Delete { path } => {
                let path = definitions.join(path.as_str());
                std::fs::remove_file(&path)
                    .with_context(|| format!("removing {}", path.display()))?;
                // A folder left with nothing in it is gone from git anyway; remove it so the
                // working copy matches what lands.
                let mut folder = path.parent();
                while let Some(dir) = folder {
                    if dir == definitions || std::fs::remove_dir(dir).is_err() {
                        break;
                    }
                    folder = dir.parent();
                }
            }
            DefinitionOp::Write { path, bytes } => {
                let path = definitions.join(path.as_str());
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }
                std::fs::write(&path, bytes)
                    .with_context(|| format!("writing {}", path.display()))?;
            }
        }
    }
    Ok(())
}
