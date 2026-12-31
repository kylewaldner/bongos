//! Installing pinned language servers: the pinned manifest, its signed remote updates, the cache of
//! fetched manifests, the install locks, the installer itself and which build a start resolves to.

mod delegate_download;
pub mod install;
pub mod installed;
pub mod locks;
pub mod manifest;
pub mod manifest_cache;
pub mod pinned;
pub mod remote_manifest;
pub mod versions;

use std::{fs, path::Path};

use anyhow::{Context as _, Result};

/// Replaces `path` with `contents` through a uniquely named synced temp file in the same
/// directory, so a reader sees the old file or the new one, never a mix. The directory must exist.
/// A leftover `<name>.json.tmp` of an older build is removed first. When the error comes after the
/// rename (the directory sync) and the file already holds `contents`, it is logged and the write
/// succeeds, as a failed directory sync only weakens durability.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    fs::remove_file(path.with_extension("json.tmp")).ok();
    let result = bongos_core::fs::write_atomic_with_options(
        path,
        contents,
        bongos_core::fs::WriteOptions {
            mode: bongos_core::fs::FileMode::KeepOrUmask,
        },
    );
    settle_write(path, contents, result)
}

fn settle_write(path: &Path, contents: &[u8], result: std::io::Result<()>) -> Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if fs::read(path).is_ok_and(|on_disk| on_disk == contents) => {
            log::warn!("syncing {}: {error}", path.display());
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("replacing {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_failed_sync_after_the_rename_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        fs::write(&path, b"new").unwrap();
        assert!(settle_write(&path, b"new", Err(std::io::Error::other("sync"))).is_ok());
        assert!(settle_write(&path, b"newer", Err(std::io::Error::other("rename"))).is_err());
        assert!(settle_write(&path, b"x", Ok(())).is_ok());
    }
}
