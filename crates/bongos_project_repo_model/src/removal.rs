//! The folder a project removal leaves while it runs, and the refusal of anything that would
//! make the project's folders again before that removal is finished.

use std::path::{Path, PathBuf};

/// The folder a remove renames the state folder `state` to before deleting it; one left behind
/// by a remove that stopped is deleted by the next.
pub fn tombstone_of(state: &Path) -> PathBuf {
    let mut name = state.as_os_str().to_owned();
    name.push(".removing");
    PathBuf::from(name)
}

/// What a refusal because of an unfinished removal says.
pub const UNFINISHED_REMOVAL: &str =
    "A removal of this project is unfinished; run remove again to finish it.";

/// A removal of the project whose state folder is beside `tombstone` stopped before it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalInProgress {
    pub tombstone: PathBuf,
}

impl std::fmt::Display for RemovalInProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UNFINISHED_REMOVAL)
    }
}

impl std::error::Error for RemovalInProgress {}

/// Refuses when a removal of the project with the state folder `state` is unfinished: its
/// tombstone (anything at that path, a link too) is there.
pub fn refuse_unfinished_removal(state: &Path) -> Result<(), RemovalInProgress> {
    let tombstone = tombstone_of(state);
    if tombstone.symlink_metadata().is_ok() {
        return Err(RemovalInProgress { tombstone });
    }
    Ok(())
}
