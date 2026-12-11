//! The id of this machine's engine: a UUID v7 made once and kept in the state folder, unless
//! the environment names one.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use bongos_project_repo_model::authority::EngineId;
use uuid::Uuid;

/// The environment variable whose value, when set, is the engine id (and is never written).
pub const ENGINE_ID_VARIABLE: &str = "BONGOS_ENGINE_ID";
/// The folder of the state folder that holds the authority's files.
pub const AUTHORITY_DIR: &str = "authority";
/// The file that holds the engine id.
pub const ENGINE_ID_FILE: &str = "engine-id";

/// Where the engine id of `state_dir` is kept.
pub fn engine_id_path(state_dir: &Path) -> PathBuf {
    state_dir.join(AUTHORITY_DIR).join(ENGINE_ID_FILE)
}

/// The engine id: `BONGOS_ENGINE_ID` from `env` when it is set (never written), otherwise the
/// one kept in `<state_dir>/authority/engine-id`, made (a UUID v7) and kept the first time.
/// The file is written under a temporary name and then put in place, so a reader never sees a
/// partial id, and of two engines racing to make it both end with the one that landed first.
pub fn load_or_create(state_dir: &Path, env: impl Fn(&str) -> Option<String>) -> Result<EngineId> {
    if let Some(value) = env(ENGINE_ID_VARIABLE) {
        let value = value.trim();
        if !value.is_empty() {
            return EngineId::new(value).map_err(|error| {
                anyhow!("{ENGINE_ID_VARIABLE} is not a valid engine id: {error}")
            });
        }
    }
    let path = engine_id_path(state_dir);
    if let Some(id) = read(&path)? {
        return Ok(id);
    }
    let folder = state_dir.join(AUTHORITY_DIR);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let temporary = folder.join(format!("{ENGINE_ID_FILE}.{}.tmp", Uuid::new_v4()));
    std::fs::write(&temporary, format!("{}\n", Uuid::now_v7()))
        .with_context(|| format!("writing {}", temporary.display()))?;
    // A hard link never replaces an id another engine put in place first; a file system
    // without hard links falls back to a rename.
    let placed = match std::fs::hard_link(&temporary, &path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(_) => std::fs::rename(&temporary, &path),
    };
    std::fs::remove_file(&temporary).ok();
    placed.with_context(|| format!("writing {}", path.display()))?;
    read(&path)?.ok_or_else(|| anyhow!("{} vanished after it was written", path.display()))
}

fn read(path: &Path) -> Result<Option<EngineId>> {
    match std::fs::read_to_string(path) {
        Ok(text) => EngineId::new(text.trim())
            .map(Some)
            .map_err(|error| anyhow!("{} holds no valid engine id: {error}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}
