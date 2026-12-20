//! `github generate-files <owner/name> <directory>`: writes the workflow files that set up would
//! put on the host, for a private project repository, into a directory. The files come from the
//! real set-up proposal (`propose`), so a check can search them.

use std::path::{Path, PathBuf};

use bongos_forge::{CallOptions, RepoRef};
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::fixtures::private_with_host;

use crate::set_up::{SetUpInput, propose};

/// Writes the proposed files for `project` under `directory` and returns the written paths.
pub fn generate_files(project: &str, directory: &Path) -> Result<Vec<PathBuf>, String> {
    let input = SetUpInput {
        local_authority: false,
        plan: private_with_host().build(),
        options: GenerateOptions {
            definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        },
        call: CallOptions::default(),
        project_repository: Some(
            RepoRef::parse(project).ok_or_else(|| format!("{project} is not owner/name"))?,
        ),
    };
    let proposal = propose(&input).map_err(|refusal| refusal.to_string())?;
    if proposal.files.is_empty() {
        return Err("set up proposed no files".to_string());
    }
    let mut written = Vec::new();
    for file in &proposal.files {
        let path = directory.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, &file.content).map_err(|error| error.to_string())?;
        written.push(path);
    }
    Ok(written)
}
