//! The files of `definitions/` at a commit, read from git into the [`DefinitionFiles`] the
//! definitions check reads: one `git ls-tree -r` and one `git cat-file --batch`, with no
//! checkout.
//!
//! This is the git twin of the disk loader of `bongos_definitions_check` and keeps its meaning:
//! every regular file under `definitions/` is read (workflows and unknown files included, unlike
//! the tree facts), keyed by its repository-relative `/` path such as `definitions/project.toml`.
//! What the disk loader reports as a problem and leaves out is left out here too: a symbolic link,
//! a submodule, a file over the size limit of its kind, a text file that is not UTF-8 and a path
//! that is not UTF-8.

use std::path::Path;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_project_repo_model::checks::{IMAGE_EXTENSIONS, SizeLimits};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;

use crate::git::{Git, GitError};

/// The mode git gives a regular file that is not executable, and one that is.
const REGULAR_MODES: [&str; 2] = ["100644", "100755"];

/// The files of `definitions/` in the tree `treeish` of the repository at `repository`.
pub async fn definition_files_at(
    git: &Git,
    repository: &Path,
    treeish: &str,
    limits: &SizeLimits,
) -> Result<DefinitionFiles, GitError> {
    let entries = git.ls_tree_r(repository, treeish).await?;
    let prefix = format!("{DEFINITIONS_DIR}/");
    let mut paths = Vec::new();
    let mut objects = Vec::new();
    for entry in entries {
        if entry.kind != "blob"
            || !REGULAR_MODES.contains(&entry.mode.as_str())
            || !entry.path.starts_with(&prefix)
            // The listing is lossy: a path that is not UTF-8 shows a replacement character.
            || entry.path.contains('\u{fffd}')
        {
            continue;
        }
        objects.push(entry.object);
        paths.push(entry.path);
    }
    let blobs = git.cat_file_batch(repository, &objects).await?;
    let mut files = DefinitionFiles::new();
    for (path, blob) in paths.into_iter().zip(blobs) {
        let Some(bytes) = blob else {
            continue;
        };
        let image = is_image(&path);
        let limit = if image {
            limits.image_limit_bytes
        } else {
            limits.text_file_limit_bytes
        };
        if bytes.len() as u64 > limit || (!image && std::str::from_utf8(&bytes).is_err()) {
            continue;
        }
        files.insert(path, bytes);
    }
    Ok(files)
}

/// An image by extension, the way check 7 (`size-and-kind`) decides it.
fn is_image(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        IMAGE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    })
}
