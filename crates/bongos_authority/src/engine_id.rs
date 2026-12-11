//! The id of this machine's engine: a UUID v7 made once and kept in the state folder, unless
//! the environment names one.

use std::fs::OpenOptions;
use std::io::{self, ErrorKind, Write as _};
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
/// The file is written and flushed under a temporary name and then linked in place, so a reader
/// never sees a partial id, and of two engines racing to make it both end with the one that
/// landed first. An empty file (a crash before the id reached the disk) is made again.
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
    let existing = read(&path)?;
    if let Kept::Id(id) = existing {
        return Ok(id);
    }
    let folder = state_dir.join(AUTHORITY_DIR);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let contents = format!("{}\n", Uuid::now_v7());
    let temporary = folder.join(format!("{ENGINE_ID_FILE}.{}.tmp", Uuid::new_v4()));
    let placed = write_synced(&temporary, &contents, false).and_then(|()| {
        place(
            &temporary,
            &path,
            &contents,
            matches!(existing, Kept::Empty),
        )
    });
    std::fs::remove_file(&temporary).ok();
    placed.with_context(|| format!("writing {}", path.display()))?;
    match read(&path)? {
        Kept::Id(id) => Ok(id),
        Kept::Absent | Kept::Empty => {
            Err(anyhow!("{} vanished after it was written", path.display()))
        }
    }
}

/// What the engine id file holds.
enum Kept {
    Absent,
    /// An empty file, left by a crash before its id reached the disk; it is made again.
    Empty,
    Id(EngineId),
}

/// Puts the written `temporary` in place at `path`, never replacing an id another engine put
/// there first. An empty `path` (`replace_empty`) is replaced only while it is still empty.
fn place(temporary: &Path, path: &Path, contents: &str, replace_empty: bool) -> io::Result<()> {
    if replace_empty {
        return match std::fs::read_to_string(path) {
            Ok(text) if text.trim().is_empty() => std::fs::rename(temporary, path),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                place(temporary, path, contents, false)
            }
            Err(error) => Err(error),
        };
    }
    match std::fs::hard_link(temporary, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        // A file system without hard links: create the file only if it does not exist yet.
        Err(_) => match write_synced(path, contents, true) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            result => result,
        },
    }
}

/// Writes `contents` to a new file at `path` and flushes it to the disk; with `create_new`, a
/// file already at `path` is `AlreadyExists` and left untouched.
fn write_synced(path: &Path, contents: &str, create_new: bool) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true);
    if create_new {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// The engine id kept at `path`. An empty file counts as none; any other content that is not
/// an engine id is an error.
fn read(path: &Path) -> Result<Kept> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Kept::Empty),
        Ok(text) => EngineId::new(text.trim())
            .map(Kept::Id)
            .map_err(|error| anyhow!("{} holds no valid engine id: {error}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Kept::Absent),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}
